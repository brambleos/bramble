use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use super::app as host;
use super::{Action, Poll, Session, Want, commands, files};
use crate::fiber::{self, Fiber, NEVER};
use crate::{console, smp, timer};

const SIGHUP: i32 = 1;
const IDLE_US: u64 = 1_000;
const INPUT_CHUNK: usize = 4096;
const OUTPUT_HELD: usize = 256 << 10;
const FLUSH_SPINS: usize = 1000;
const DRAIN_US: u64 = 1_000_000;
const FINISH_US: u64 = 2_000_000;

pub(super) enum Turn {
    Exit(i32),
    Action(Action),
}

struct Link {
    hangup: Cell<bool>,
    stop: Cell<bool>,
    stopped: Cell<bool>,
    end: RefCell<Option<Turn>>,
}

pub(super) struct Shell {
    fiber: Option<Fiber>,
    link: Rc<Link>,
    slot: usize,
    job: bool,
    cooked: Option<Rc<RefCell<files::Desc>>>,
    paused: bool,
    kept: bool,
}

struct State {
    session: Session,
    slot: usize,
    outer: usize,
    table: Rc<RefCell<files::Table>>,
    pid: u32,
    queue: VecDeque<u8>,
    held: Vec<u8>,
    once: Option<String>,
    job: bool,
    stdin: Vec<u8>,
}

impl Shell {
    pub(super) fn new(session: Session, slot: usize, table: Rc<RefCell<files::Table>>, pid: u32, once: Option<String>, job: bool, cooked: Option<Rc<RefCell<files::Desc>>>) -> Self {
        let link = Rc::new(Link { hangup: Cell::new(false), stop: Cell::new(false), stopped: Cell::new(false), end: RefCell::new(None) });
        let theirs = link.clone();
        let fiber = Fiber::new(Box::new(move || {
            let outer = console::to_terminal(slot);
            let st = State { session, slot, outer, table, pid, queue: VecDeque::new(), held: Vec::new(), once, job, stdin: Vec::new() };
            let end = run(st, &theirs);
            *theirs.end.borrow_mut() = Some(end);
        }));
        if fiber.is_none() {
            *link.end.borrow_mut() = Some(Turn::Exit(SIGHUP));
        }
        Self { fiber, link, slot, job, cooked, paused: false, kept: false }
    }

    pub(super) fn resume(&mut self) -> Option<Turn> {
        if self.paused {
            self.paused = false;
            self.mode(true);
        }
        if let Some(f) = self.fiber.as_mut() {
            f.resume();
        }
        self.link.end.borrow_mut().take()
    }

    pub(super) fn hangup(&self) {
        self.link.hangup.set(true);
    }

    pub(super) fn take_stop(&self) -> bool {
        self.link.stop.take()
    }

    pub(super) fn pause(&mut self) {
        self.link.stopped.set(true);
        self.paused = true;
        self.mode(false);
    }

    pub(super) fn ready(&self, now: u64) -> bool {
        self.fiber.as_ref().is_none_or(|f| f.ready(now))
    }

    pub(super) fn wake(&self) -> u64 {
        self.fiber.as_ref().map_or(0, Fiber::wake)
    }

    pub(super) fn reuse(mut self) -> (usize, bool, Option<Rc<RefCell<files::Desc>>>) {
        self.kept = true;
        (self.slot, self.job, self.cooked.take())
    }

    fn mode(&self, on: bool) {
        if let Some(d) = &self.cooked
            && let files::Desc::Pty(p) = &*d.borrow()
        {
            p.set_kernel(on);
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.hangup();
        let end = timer::deadline_us(FINISH_US);
        while let Some(f) = self.fiber.as_mut().filter(|f| !f.done()) {
            f.resume();
            if f.done() || timer::now() >= end {
                break;
            }
            smp::rest(f.wake().min(timer::deadline_us(IDLE_US)));
        }
        if !self.kept {
            console::release_terminal(self.slot);
            self.mode(false);
        }
    }
}

fn run(mut st: State, link: &Link) -> Turn {
    loop {
        let end = turn(&mut st, link);
        flush(&mut st);
        if let Some(end) = end {
            return end;
        }
        if !link.hangup.get() {
            fiber::wait(NEVER);
        }
        if link.hangup.get() {
            return Turn::Exit(SIGHUP);
        }
    }
}

fn flush(st: &mut State) {
    let Some(output) = st.table.borrow().desc(1) else { return };
    let (mut spins, end) = (0, timer::deadline_us(DRAIN_US));
    while (!st.held.is_empty() || console::output_len(st.slot) > 0) && (spins < FLUSH_SPINS || timer::now() < end) {
        if !relay(st.slot, st.outer, &output, &mut st.held) {
            break;
        }
        spins += 1;
        if !st.held.is_empty() {
            fiber::wait(timer::deadline_us(IDLE_US));
        }
    }
}

fn turn(st: &mut State, link: &Link) -> Option<Turn> {
    let (Some(input), Some(output)) = ({
        let t = st.table.borrow();
        (t.desc(0), t.desc(1))
    }) else {
        return Some(Turn::Exit(SIGHUP));
    };
    let (slot, outer, pid, job) = (st.slot, st.outer, st.pid, st.job);
    fit(slot, &input);
    let mut lent: files::Stdio = {
        let t = st.table.borrow();
        (0..3).map(|fd| t.desc(fd).filter(|d| matches!(&*d.borrow(), files::Desc::Pipe(_) | files::Desc::File(_) | files::Desc::Socket(_) | files::Desc::Device(_)))).collect()
    };
    if let Some(pipe) = lent.first().cloned().flatten().filter(|d| job && st.once.is_some() && matches!(&*d.borrow(), files::Desc::Pipe(_))) {
        loop {
            match files::take_input(&pipe, files::PIPE_SIZE) {
                files::Got::Data(d) if !d.is_empty() && st.stdin.len() < commands::OUT_MAX => st.stdin.extend_from_slice(&d),
                files::Got::Empty if st.stdin.len() < commands::OUT_MAX => return None,
                _ => break,
            }
        }
        lent[0] = Some(files::shared(files::Desc::Pipe(files::PipeEnd::filled(core::mem::take(&mut st.stdin)))));
    }
    let lending = lent.iter().any(Option::is_some);
    let piped = job && lent.first().is_some_and(Option::is_some);
    if lending {
        host::lend(pid, lent);
        host::piped(pid, piped);
    }
    let State { session, queue, held, once, .. } = st;
    let queue_cell = RefCell::new(core::mem::take(queue));
    let mut tick = |until: Option<u64>, want: Want| -> Poll {
        loop {
            if !relay(slot, outer, &output, held) {
                return Poll::Hangup;
            }
            fit(slot, &input);
            let state = if piped || host::stdin_lent(pid) { Input::Open } else { gather(&input, &mut queue_cell.borrow_mut()) };
            let typed = queue_cell.borrow().iter().position(|&b| b == 0x1a).filter(|_| job && want != Want::Quiet);
            if let Some(at) = typed {
                let inner = console::swap_sink(outer);
                files::put_output(&output, b"^Z");
                console::restore_sink(inner);
                link.stopped.set(false);
                link.stop.set(true);
                fiber::wait(timer::now());
                if link.stopped.take() {
                    queue_cell.borrow_mut().remove(at);
                    continue;
                }
            }
            if state == Input::Hangup || link.hangup.get() {
                return Poll::Hangup;
            }
            if let Some(p) = super::from_queue(&mut queue_cell.borrow_mut(), want) {
                return p;
            }
            if state == Input::Eof && want == Want::Byte {
                return Poll::Byte(4);
            }
            let now = timer::now();
            if held.len() < OUTPUT_HELD && until.is_none_or(|t| now >= t) {
                fiber::share();
                return Poll::Idle;
            }
            let wake = until.unwrap_or(NEVER);
            fiber::wait(if held.is_empty() { wake } else { wake.min(timer::deadline_us(IDLE_US)) });
        }
    };
    let end = 'turn: {
        if let Some(line) = once.take() {
            let (action, status) = session.run_once(&line, &mut tick);
            break 'turn Some(match action {
                Action::None => Turn::Exit((status & 0xff) << 8),
                a => Turn::Action(a),
            });
        }
        let state = if piped { Input::Open } else { gather(&input, &mut queue_cell.borrow_mut()) };
        loop {
            if link.hangup.get() {
                break 'turn Some(Turn::Exit(SIGHUP));
            }
            let Some(b) = queue_cell.borrow_mut().pop_front() else { break };
            match session.feed(b, timer::now(), &mut tick) {
                Action::None => {}
                a => break 'turn Some(Turn::Action(a)),
            }
            if session.closed() {
                break 'turn Some(Turn::Exit((session.status() & 0xff) << 8));
            }
        }
        match state {
            Input::Open => None,
            Input::Eof => Some(Turn::Exit((session.status() & 0xff) << 8)),
            Input::Hangup => Some(Turn::Exit(SIGHUP)),
        }
    };
    *queue = queue_cell.into_inner();
    if lending {
        host::piped(pid, false);
        host::take_back(pid);
    }
    end
}

fn fit(slot: usize, input: &Rc<RefCell<files::Desc>>) {
    if let files::Desc::Pty(p) = &*input.borrow() {
        let (cols, rows) = p.size();
        if cols > 0 && rows > 0 {
            console::set_terminal_size(slot, cols, rows);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Input {
    Open,
    Eof,
    Hangup,
}

fn gather(input: &Rc<RefCell<files::Desc>>, queue: &mut VecDeque<u8>) -> Input {
    while queue.len() < INPUT_CHUNK {
        match files::take_input(input, INPUT_CHUNK - queue.len()) {
            files::Got::Data(d) => queue.extend(d),
            files::Got::Empty => return Input::Open,
            files::Got::End if matches!(*input.borrow(), files::Desc::Pty(_)) => return Input::Hangup,
            files::Got::End => return Input::Eof,
        }
    }
    Input::Open
}

fn relay(slot: usize, outer: usize, output: &Rc<RefCell<files::Desc>>, held: &mut Vec<u8>) -> bool {
    if held.len() < OUTPUT_HELD
        && let Some(more) = console::take_output(slot)
    {
        held.extend_from_slice(&more);
    }
    let inner = console::swap_sink(outer);
    let open = put(output, held);
    console::restore_sink(inner);
    open
}

fn put(output: &Rc<RefCell<files::Desc>>, held: &mut Vec<u8>) -> bool {
    while !held.is_empty() {
        match files::put_output(output, held) {
            None => {
                held.clear();
                return false;
            }
            Some(0) => break,
            Some(n) => {
                held.drain(..n);
            }
        }
    }
    true
}
