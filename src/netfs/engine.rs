use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use super::backend::{Attr, Backend};
use super::link::{Fail, Wait};
use super::volume::error;
use crate::fiber::{self, Fiber, NEVER};
use crate::sync::SpinLock;
use crate::vfs::Error;
use crate::{console, net, println, process, smp, timer};

const RETRY_FIRST_US: u64 = 1_000_000;
const RETRY_MAX_US: u64 = 15_000_000;
const KEEP_DONE_US: u64 = 60_000_000;
const CLOSE_US: u64 = 1_500_000;
const FINISH_US: u64 = 2_000_000;
const SPARE_OFF_US: u64 = 30_000_000;

#[derive(Clone, PartialEq, Debug)]
pub enum Op {
    Stat(String),
    List(String),
    Read(String, u64, usize),
    Write(String, u64, Vec<u8>),
    Truncate(String, u64),
    Create(String, bool, u32),
    Remove(String, bool),
    Rename(String, String),
    SetMtime(String, u64),
    SetMode(String, u32),
    SetOwner(String, u32, u32),
    Symlink(String, String),
    Readlink(String),
    Link(String, String),
    Usage,
    Flush,
    Idle(bool),
    Reconnect,
}

#[derive(Clone, Debug)]
pub enum Reply {
    Attr(Attr),
    List(Vec<(String, Option<Attr>)>),
    Data(Vec<u8>),
    Size(usize),
    Made(Option<Attr>),
    Text(String),
    Usage(u64, u64),
    Done,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Link {
    Up,
    Down { next: u64, gap: u64 },
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Flip {
    Same,
    Down,
    Back,
}

struct Work {
    b: Box<dyn Backend>,
    link: Link,
    op: Op,
    spare: bool,
}

struct Output {
    b: Box<dyn Backend>,
    link: Link,
    answer: Result<Reply, Error>,
    flip: Flip,
}

#[derive(Default)]
struct Mailbox {
    inbox: Option<Work>,
    outbox: Option<Output>,
    cancel: bool,
    quit: bool,
}

struct Job {
    id: u64,
    op: Op,
}

struct Lane {
    b: Option<Box<dyn Backend>>,
    fiber: Option<Fiber>,
    mail: Arc<SpinLock<Mailbox>>,
    running: Option<(u64, Option<Op>)>,
    seen: u64,
}

impl Lane {
    fn new(b: Option<Box<dyn Backend>>) -> Self {
        Lane { b, fiber: None, mail: Arc::new(SpinLock::new(Mailbox::default())), running: None, seen: 0 }
    }
}

pub struct Engine {
    lanes: Vec<Lane>,
    link: Link,
    url: String,
    queue: VecDeque<Job>,
    done: Vec<(u64, Result<Reply, Error>, u64)>,
    next: u64,
    io: usize,
    spare_off: u64,
}

unsafe impl Send for Engine {}

fn wait_in_fiber(mail: &Arc<SpinLock<Mailbox>>) -> impl FnMut(u64) -> bool + '_ {
    move |until: u64| {
        fiber::wait(until);
        mail.lock().cancel
    }
}

fn worker(mail: Arc<SpinLock<Mailbox>>, url: String) {
    loop {
        let work = mail.lock().inbox.take();
        if let Some(Work { mut b, mut link, op, spare }) = work {
            process::set_current(0);
            let mut w = wait_in_fiber(&mail);
            let (answer, flip) = if spare && link == Link::Up && !b.linked() && !redial(&mut b, &mut w) {
                (Err(Error::Busy), Flip::Same)
            } else {
                run(&mut b, &mut link, &op, &url, &mut w)
            };
            mail.lock().outbox = Some(Output { b, link, answer, flip });
        } else if mail.lock().quit {
            return;
        }
        fiber::wait(NEVER);
    }
}

fn redial(b: &mut Box<dyn Backend>, w: Wait) -> bool {
    let (ip, port) = b.endpoint();
    let deadline = timer::deadline_us(super::CONNECT_US);
    let mut w = |until: u64| w(until.min(deadline)) || timer::now() >= deadline;
    match super::dial(ip, port, false, &mut w) {
        Ok(link) => b.reconnect(link, &mut w).is_ok(),
        Err(_) => false,
    }
}

fn exec(b: &mut dyn Backend, op: &Op, w: Wait) -> Result<Reply, Fail> {
    Ok(match op {
        Op::Stat(p) => Reply::Attr(b.stat(p, w)?),
        Op::List(p) => Reply::List(b.list(p, w)?),
        Op::Read(p, off, len) => Reply::Data(b.read_many(p, *off, *len, w)?),
        Op::Write(p, off, data) => {
            let mut done = 0;
            while done < data.len() {
                let n = b.write(p, off + done as u64, &data[done..], w)?;
                if n == 0 {
                    break;
                }
                done += n;
            }
            Reply::Size(done)
        }
        Op::Truncate(p, size) => {
            b.truncate(p, *size, w)?;
            Reply::Done
        }
        Op::Create(p, dir, mode) => Reply::Made(b.create(p, *dir, *mode, w)?),
        Op::Remove(p, dir) => {
            b.forget(p);
            b.remove(p, *dir, w)?;
            Reply::Done
        }
        Op::Rename(from, to) => {
            b.rename(from, to, w)?;
            b.moved(from, to);
            Reply::Done
        }
        Op::SetMtime(p, secs) => {
            b.set_mtime(p, *secs, w)?;
            Reply::Done
        }
        Op::SetMode(p, mode) => {
            b.set_mode(p, *mode, w)?;
            Reply::Done
        }
        Op::SetOwner(p, uid, gid) => {
            b.set_owner(p, *uid, *gid, w)?;
            Reply::Done
        }
        Op::Symlink(p, target) => {
            b.symlink(p, target, w)?;
            Reply::Done
        }
        Op::Readlink(p) => Reply::Text(b.readlink(p, w)?),
        Op::Link(p, to) => {
            b.link(p, to, w)?;
            Reply::Done
        }
        Op::Usage => {
            let (total, free) = b.usage(w)?;
            Reply::Usage(total, free)
        }
        Op::Flush => {
            b.flush(w)?;
            Reply::Done
        }
        Op::Idle(keep) => {
            b.idle(w)?;
            if *keep {
                b.keepalive(w)?;
            }
            Reply::Done
        }
        Op::Reconnect => Reply::Done,
    })
}

fn backoff(link: &mut Link) {
    if let Link::Down { next, gap } = link
        && timer::now() >= *next
    {
        *gap = (*gap * 2).min(RETRY_MAX_US);
        *next = timer::now() + timer::us_to_ticks(*gap);
    }
}

fn go_down(b: &mut Box<dyn Backend>, link: &mut Link, url: &str, why: &Fail) -> Flip {
    if *link != Link::Up {
        return Flip::Same;
    }
    println!("netfs: {url}: server connection interrupted ({}); retrying", why.text());
    b.drop_link();
    *link = Link::Down { next: timer::now() + timer::us_to_ticks(RETRY_FIRST_US), gap: RETRY_FIRST_US };
    Flip::Down
}

fn run(b: &mut Box<dyn Backend>, link: &mut Link, op: &Op, url: &str, w: Wait) -> (Result<Reply, Error>, Flip) {
    let mut flip = Flip::Same;
    if let Link::Down { next, .. } = *link {
        if timer::now() < next || !redial(b, w) {
            backoff(link);
            return (Err(Error::Io), flip);
        }
        *link = Link::Up;
        flip = Flip::Back;
    }
    if *op == Op::Reconnect {
        return (Ok(Reply::Done), flip);
    }
    match exec(&mut **b, op, w) {
        Ok(v) => (Ok(v), flip),
        Err(Fail::Interrupted) => {
            b.drop_link();
            *link = Link::Down { next: timer::now(), gap: RETRY_FIRST_US };
            (Err(Error::Io), Flip::Down)
        }
        Err(e) if e.dropped() => {
            b.drop_link();
            println!("netfs: {url}: {}; reconnecting", e.text());
            if redial(b, w) {
                match exec(&mut **b, op, w) {
                    Ok(v) => return (Ok(v), Flip::Back),
                    Err(e) if !e.dropped() && e != Fail::Interrupted => return (Err(error(&e)), Flip::Back),
                    Err(e) => go_down(b, link, url, &e),
                };
            } else {
                go_down(b, link, url, &e);
            }
            (Err(Error::Io), Flip::Down)
        }
        Err(e) => (Err(error(&e)), flip),
    }
}

fn spare_op(op: &Op) -> bool {
    matches!(op, Op::Stat(_) | Op::List(_) | Op::Readlink(_) | Op::Usage)
}

impl Engine {
    pub fn new(b: Box<dyn Backend>, url: &str) -> Self {
        let io = b.io_size();
        let twin = b.twin();
        let mut lanes = alloc::vec![Lane::new(Some(b))];
        if twin.is_some() {
            lanes.push(Lane::new(twin));
        }
        Engine { lanes, link: Link::Up, url: String::from(url), queue: VecDeque::new(), done: Vec::new(), next: 1, io, spare_off: 0 }
    }

    pub fn up(&self) -> bool {
        self.link == Link::Up
    }

    pub fn io_size(&self) -> usize {
        self.io
    }

    pub fn describe(&self) -> Option<String> {
        self.lanes[0].b.as_ref().map(|b| b.describe())
    }

    pub fn busy(&self) -> bool {
        self.lanes.iter().any(|l| l.running.is_some())
    }

    pub fn idle(&self) -> bool {
        !self.busy() && self.queue.is_empty()
    }

    pub fn waiting_on_link(&self) -> bool {
        matches!(self.link, Link::Down { next, .. } if timer::now() < next) && !self.busy()
    }

    pub fn submit(&mut self, op: Op, front: bool) -> u64 {
        let id = self.next;
        self.next += 1;
        let job = Job { id, op };
        if front {
            self.queue.push_front(job);
        } else {
            self.queue.push_back(job);
        }
        id
    }

    pub fn find(&self, op: &Op) -> Option<u64> {
        self.queue.iter().find(|j| j.op == *op).map(|j| j.id)
    }

    pub fn known(&self, id: u64) -> bool {
        self.lanes.iter().any(|l| l.running.as_ref().is_some_and(|r| r.0 == id)) || self.queue.iter().any(|j| j.id == id) || self.done.iter().any(|d| d.0 == id)
    }

    pub fn take(&mut self, id: u64) -> Option<Result<Reply, Error>> {
        let i = self.done.iter().position(|d| d.0 == id)?;
        Some(self.done.swap_remove(i).1)
    }

    pub fn forget(&mut self, ids: &[u64]) {
        self.queue.retain(|j| !ids.contains(&j.id));
        self.done.retain(|d| !ids.contains(&d.0));
    }

    pub fn wake(&self) -> u64 {
        let mut wake = NEVER;
        for (i, l) in self.lanes.iter().enumerate() {
            match (&l.fiber, &l.running) {
                (Some(f), Some(_)) => wake = wake.min(f.wake()).min(net::next_wake(timer::now())),
                (_, None) if l.b.is_some() && self.pick(i).is_some() => wake = 0,
                _ => {}
            }
        }
        wake
    }

    fn pick(&self, lane: usize) -> Option<usize> {
        if lane == 0 {
            return (!self.queue.is_empty()).then_some(0);
        }
        if self.link != Link::Up || timer::now() < self.spare_off || self.lanes[0].running.is_none() {
            return None;
        }
        self.queue.iter().position(|j| spare_op(&j.op))
    }

    fn start(&mut self) {
        if smp::core_id() != 0 {
            return;
        }
        for l in 0..self.lanes.len() {
            if self.lanes[l].running.is_some() || self.lanes[l].b.is_none() {
                continue;
            }
            let Some(i) = self.pick(l) else { continue };
            let Some(job) = self.queue.remove(i) else { continue };
            self.dispatch(l, job);
        }
    }

    fn dispatch(&mut self, l: usize, job: Job) {
        let link = self.link;
        let url = self.url.clone();
        let lane = &mut self.lanes[l];
        let Some(mut b) = lane.b.take() else {
            self.queue.push_front(job);
            return;
        };
        let Job { id, op } = job;
        let keep = (l > 0).then(|| op.clone());
        if lane.fiber.as_ref().is_none_or(Fiber::done) {
            let mail = lane.mail.clone();
            let url = url.clone();
            let sink = console::to_dmesg();
            lane.fiber = Fiber::new(Box::new(move || worker(mail, url)));
            console::restore_sink(sink);
        }
        if lane.fiber.is_none() {
            let mut link = link;
            let mut w = super::quiet;
            let (answer, flip) = run(&mut b, &mut link, &op, &url, &mut w);
            lane.mail.lock().outbox = Some(Output { b, link, answer, flip });
            lane.running = Some((id, keep));
            return;
        }
        {
            let mut m = lane.mail.lock();
            m.cancel = false;
            m.inbox = Some(Work { b, link, op, spare: l > 0 });
        }
        lane.running = Some((id, keep));
        lane.seen = net::events();
        if let Some(f) = lane.fiber.as_mut() {
            f.resume();
        }
    }

    pub fn step(&mut self) -> Option<(u64, Result<Reply, Error>, Flip)> {
        let now = timer::now();
        let purge = timer::us_to_ticks(KEEP_DONE_US);
        self.done.retain(|d| now.saturating_sub(d.2) < purge);
        self.start();
        let ev = net::events();
        for lane in self.lanes.iter_mut() {
            if lane.running.is_none() || lane.mail.lock().outbox.is_some() {
                continue;
            }
            if let Some(f) = lane.fiber.as_mut()
                && (f.ready(now) || ev != lane.seen)
            {
                lane.seen = ev;
                f.resume();
            }
        }
        for l in 0..self.lanes.len() {
            let Some(out) = self.lanes[l].mail.lock().outbox.take() else { continue };
            let Some((id, keep)) = self.lanes[l].running.take() else { continue };
            let Output { b, link, answer, flip } = out;
            if l > 0 && matches!(answer, Err(Error::Busy)) && !b.linked() {
                self.lanes[l].b = Some(b);
                self.spare_off = timer::now() + timer::us_to_ticks(SPARE_OFF_US);
                if let Some(op) = keep {
                    self.queue.push_front(Job { id, op });
                }
                continue;
            }
            if l == 0 {
                self.io = b.io_size();
            }
            self.lanes[l].b = Some(b);
            match flip {
                Flip::Same if l == 0 && self.link != Link::Up => self.link = link,
                Flip::Same => {}
                Flip::Down if self.link == Link::Up => {
                    self.link = link;
                    for lane in self.lanes.iter_mut() {
                        if let Some(b) = lane.b.as_mut() {
                            b.drop_link();
                        }
                    }
                }
                Flip::Down => {}
                Flip::Back => self.link = link,
            }
            return Some((id, answer, flip));
        }
        None
    }

    pub fn keep(&mut self, id: u64, answer: Result<Reply, Error>) {
        self.done.push((id, answer, timer::now()));
    }

    pub fn direct(&mut self, op: &Op) -> Option<(Result<Reply, Error>, Flip)> {
        let mut b = self.lanes[0].b.take()?;
        let mut link = self.link;
        let mut w = super::quiet;
        let r = run(&mut b, &mut link, op, &self.url, &mut w);
        self.lanes[0].b = Some(b);
        self.link = link;
        Some(r)
    }

    pub fn shut(&mut self) {
        self.queue.clear();
        let end = timer::deadline_us(FINISH_US);
        while self.busy() && smp::core_id() == 0 {
            while self.step().is_some() {}
            if !self.busy() {
                break;
            }
            if timer::now() >= end {
                for l in &self.lanes {
                    l.mail.lock().cancel = true;
                }
            }
            super::quiet(self.wake().min(timer::deadline_us(10_000)));
        }
        let up = self.link == Link::Up;
        let mut q = super::quiet_until(timer::deadline_us(CLOSE_US));
        for (l, lane) in self.lanes.iter_mut().enumerate() {
            if let Some(b) = lane.b.as_mut() {
                if l == 0 && up {
                    b.close(&mut q);
                } else {
                    b.drop_link();
                }
            }
            lane.mail.lock().quit = true;
            if let Some(f) = lane.fiber.as_mut() {
                f.resume();
            }
        }
    }
}
