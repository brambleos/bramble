use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

use bramble_gui::Screen;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::page::Pages;
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Level, Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings};

pub const MAX_SIDE: i32 = 4096;
const WORKERS: usize = 2;
const STACK: usize = 4 << 20;
const FRESH_CACHE: u32 = 32;
const SMALL: i32 = 256 * 256;
const KEEP_BYTES: usize = 40 << 20;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Page,
    Thumb,
    Area([i32; 4]),
}

#[derive(Clone, Copy, Debug)]
pub struct Job {
    pub page: usize,
    pub scale: f32,
    pub kind: Kind,
    pub urgent: bool,
}

impl Job {
    pub fn same(&self, o: &Job) -> bool {
        self.page == o.page && self.scale.to_bits() == o.scale.to_bits() && self.kind == o.kind
    }
}

pub struct Done {
    pub job: Job,
    pub shot: Result<Screen, String>,
    pub ms: u128,
}

#[derive(Default)]
struct Queue {
    jobs: Vec<Job>,
    busy: Vec<Job>,
    done: Vec<Done>,
    workers: usize,
    idle: usize,
    quit: bool,
}

impl Queue {
    fn free(&self, j: &Job) -> bool {
        !self.busy.iter().any(|b| b.same(j)) && !self.done.iter().any(|d| d.job.same(j))
    }

    fn pick(&self) -> Option<Job> {
        if let Some(j) = self.jobs.iter().find(|j| j.urgent && self.free(j)) {
            return Some(*j);
        }
        if self.busy.is_empty() {
            return self.jobs.iter().find(|j| self.free(j)).copied();
        }
        None
    }

    fn wanted(&self, j: &Job) -> bool {
        self.jobs.iter().any(|w| w.same(j))
    }
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Renderer {
    pdf: Arc<Pdf>,
    shared: Arc<Shared>,
}

impl Renderer {
    pub fn new(pdf: Arc<Pdf>) -> Self {
        Renderer { pdf, shared: Arc::new(Shared { queue: Mutex::new(Queue::default()), wake: Condvar::new() }) }
    }

    pub fn want(&self, jobs: Vec<Job>) {
        let mut q = self.shared.lock();
        q.jobs = jobs;
        let waiting = q.pick().is_some();
        let stuck = q.idle == 0 && q.jobs.iter().any(|j| j.urgent && q.free(j));
        if waiting && (q.workers == 0 || (stuck && q.workers < WORKERS)) {
            let (pdf, shared) = (self.pdf.clone(), self.shared.clone());
            if std::thread::Builder::new().name(String::from("pages")).stack_size(STACK).spawn(move || work(&pdf, &shared)).is_ok() {
                q.workers += 1;
                q.idle += 1;
            }
        }
        drop(q);
        self.shared.wake.notify_all();
    }

    pub fn take(&self) -> Vec<Done> {
        let mut q = self.shared.lock();
        let done = std::mem::take(&mut q.done);
        q.jobs.retain(|j| !done.iter().any(|d| d.job.same(j)));
        done
    }

    pub fn busy(&self) -> bool {
        let q = self.shared.lock();
        !q.busy.is_empty() || !q.done.is_empty() || q.pick().is_some()
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.shared.lock().quit = true;
        self.shared.wake.notify_all();
    }
}

fn helpers() -> u16 {
    let n = std::thread::available_parallelism().map_or(1, |n| n.get());
    if n >= 3 { (n - 1).min(3) as u16 } else { 0 }
}

fn work(pdf: &Pdf, shared: &Shared) {
    let pages = pdf.pages();
    let threads = helpers();
    let mut cache = RenderCache::new();
    let mut ctxs: Vec<(u16, u16, u16, RenderContext)> = Vec::new();
    let mut count = 0;
    loop {
        let job = {
            let mut q = shared.lock();
            loop {
                if q.quit {
                    return;
                }
                if let Some(j) = q.pick() {
                    q.busy.push(j);
                    q.idle -= 1;
                    break j;
                }
                if !ctxs.is_empty() {
                    drop(q);
                    ctxs.clear();
                    q = shared.lock();
                    continue;
                }
                q = shared.wake.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let start = Instant::now();
        let live = || shared.lock().wanted(&job);
        let out = match catch_unwind(AssertUnwindSafe(|| paint(pages, &cache, &mut ctxs, &job, threads, live))) {
            Ok(r) => r,
            Err(_) => {
                cache = RenderCache::new();
                ctxs.clear();
                Err(String::from("the page could not be drawn"))
            }
        };
        count += 1;
        if count % FRESH_CACHE == 0 {
            cache = RenderCache::new();
        }
        let ms = start.elapsed().as_millis();
        let mut q = shared.lock();
        q.idle += 1;
        q.busy.retain(|b| !b.same(&job));
        match out {
            Ok(None) => {}
            Ok(Some(shot)) => q.done.push(Done { job, shot: Ok(shot), ms }),
            Err(e) => q.done.push(Done { job, shot: Err(e), ms }),
        }
        drop(q);
        shared.wake.notify_all();
    }
}

fn context(ctxs: &mut Vec<(u16, u16, u16, RenderContext)>, w: u16, h: u16, threads: u16) -> &mut RenderContext {
    let i = match ctxs.iter().position(|c| c.0 == w && c.1 == h && c.2 == threads) {
        Some(i) => i,
        None => {
            if ctxs.len() >= 2 {
                ctxs.remove(0);
            }
            ctxs.push((w, h, threads, RenderContext::new_with(w, h, hayro::vello_cpu::RenderSettings { level: Level::new(), num_threads: threads })));
            ctxs.len() - 1
        }
    };
    &mut ctxs[i].3
}

pub fn size(pages: &Pages<'_>, index: usize) -> Result<(f32, f32), String> {
    let page = pages.get(index).ok_or("the page is missing")?;
    let (w, h) = page.render_dimensions();
    if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 {
        return Err(String::from("the page has no size"));
    }
    Ok((w, h))
}

fn paint<'a>(pages: &'a Pages<'a>, cache: &RenderCache<'a>, ctxs: &mut Vec<(u16, u16, u16, RenderContext)>, job: &Job, threads: u16, live: impl Fn() -> bool) -> Result<Option<Screen>, String> {
    let (w, h) = size(pages, job.page)?;
    let page = &pages[job.page];
    let s = job.scale;
    let [x, y, cw, ch] = match job.kind {
        Kind::Area(r) => r,
        _ => [0, 0, ((w * s).round() as i32).max(1), ((h * s).round() as i32).max(1)],
    };
    if cw < 1 || ch < 1 || cw > MAX_SIDE || ch > MAX_SIDE || !(s.is_finite() && s > 0.0) {
        return Err(String::from("the page is too large to draw"));
    }
    let ctx = context(ctxs, cw as u16, ch as u16, if cw * ch < SMALL { 0 } else { threads });
    ctx.reset();
    let t = Affine::translate((-x as f64, -y as f64)) * Affine::scale(s as f64) * page.initial_transform(true).to_kurbo();
    hayro::render_into(page, cache, &InterpreterSettings::default(), &RenderSettings::default(), ctx, t);
    if !live() {
        ctx.reset();
        return Ok(None);
    }
    ctx.flush();
    let mut pix = Pixmap::new(cw as u16, ch as u16);
    ctx.render_with(&mut pix, &mut Resources::default(), RasterizerSettings { target_init: TargetInit::Clear(WHITE), ..Default::default() });
    ctx.reset();
    let mut shot = Screen::new(cw, ch, 0xFFFF_FFFF);
    for (d, p) in shot.px.iter_mut().zip(pix.data()) {
        *d = 0xFF00_0000 | (p.r as u32) << 16 | (p.g as u32) << 8 | p.b as u32;
    }
    Ok(Some(shot))
}

pub struct Kept {
    pub page: usize,
    pub scale: f32,
    pub shot: Screen,
    used: u64,
}

#[derive(Default)]
pub struct Store {
    kept: Vec<Kept>,
    clock: u64,
}

impl Store {
    pub fn put(&mut self, page: usize, scale: f32, shot: Screen, current: usize) {
        self.clock += 1;
        self.kept.retain(|k| !(k.page == page && k.scale.to_bits() == scale.to_bits()));
        self.kept.push(Kept { page, scale, shot, used: self.clock });
        while self.bytes() > KEEP_BYTES {
            let newest = self.kept.iter().filter(|k| k.page == current).map(|k| k.used).max();
            let Some(i) = self.kept.iter().enumerate().filter(|(_, k)| Some(k.used) != newest || k.page != current).min_by_key(|(_, k)| k.used).map(|(i, _)| i) else { break };
            self.kept.remove(i);
        }
    }

    fn bytes(&self) -> usize {
        self.kept.iter().map(|k| k.shot.px.len() * 4).sum()
    }

    pub fn any(&self, page: usize) -> bool {
        self.kept.iter().any(|k| k.page == page)
    }

    pub fn has(&self, page: usize, scale: f32) -> bool {
        self.kept.iter().any(|k| k.page == page && k.scale.to_bits() == scale.to_bits())
    }

    pub fn best(&mut self, page: usize, scale: f32) -> Option<&Kept> {
        let above = self.kept.iter().enumerate().filter(|(_, k)| k.page == page && k.scale >= scale).min_by(|a, b| a.1.scale.total_cmp(&b.1.scale)).map(|(i, _)| i);
        let i = above.or_else(|| self.kept.iter().enumerate().filter(|(_, k)| k.page == page).max_by(|a, b| a.1.scale.total_cmp(&b.1.scale)).map(|(i, _)| i))?;
        self.clock += 1;
        self.kept[i].used = self.clock;
        Some(&self.kept[i])
    }
}

pub fn unturn(mut r: [i32; 4], mut size: (i32, i32), turns: u8) -> [i32; 4] {
    for _ in 0..turns % 4 {
        r = [r[1], size.0 - r[0] - r[2], r[3], r[2]];
        size = (size.1, size.0);
    }
    r
}

pub fn turn_rect(mut r: [i32; 4], mut size: (i32, i32), turns: u8) -> [i32; 4] {
    for _ in 0..turns % 4 {
        r = [size.1 - r[1] - r[3], r[0], r[3], r[2]];
        size = (size.1, size.0);
    }
    r
}
