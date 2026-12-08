use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::ToString;

use super::settings::TOOLBAR;
use super::ui::{human, uptime};
use super::{Kind, M, SysInfo, art, draw_centered, theme};
use crate::gfx::{Face, Rect, Surface, font, rgb};
use crate::{heap, timer};

const HISTORY: usize = 60;

pub struct Monitor {
    cpu: VecDeque<u8>,
    mem: VecDeque<u8>,
    last: u64,
    last_idle: u64,
    last_work: u64,
}

impl Monitor {
    pub fn new(now: u64) -> Self {
        Self { cpu: VecDeque::new(), mem: VecDeque::new(), last: now, last_idle: timer::idle_ticks(), last_work: crate::smp::work_ticks() }
    }

    pub fn sample(&mut self, now: u64) -> bool {
        if now.saturating_sub(self.last) < timer::us_to_ticks(1_000_000) {
            return false;
        }
        let (idle, work) = (timer::idle_ticks(), crate::smp::work_ticks());
        let span = (now - self.last).max(1) as f32;
        let first = span - (idle - self.last_idle) as f32;
        let busy = (first.max(0.0) + (work - self.last_work) as f32) / (span * crate::smp::online() as f32);
        self.last = now;
        self.last_idle = idle;
        self.last_work = work;
        if self.cpu.len() >= HISTORY {
            self.cpu.pop_front();
            self.mem.pop_front();
        }
        self.cpu.push_back((busy.clamp(0.0, 1.0) * 100.0) as u8);
        let (used, size) = heap::usage();
        self.mem.push_back((used as u64 * 100 / size.max(1) as u64) as u8);
        true
    }

    pub fn draw(&self, s: &mut Surface, m: &M, info: &SysInfo, _active: bool) {
        let b = s.bounds();
        let t = theme::get();
        s.fill(b, t.window);
        s.fill(Rect::new(0, 0, b.w, m.title_h), t.title);
        s.fill(Rect::new(0, m.title_h - 1, b.w, 1), t.divider);
        let pad = m.p(18.0);
        let w = b.w - 2 * pad;
        let gh = (b.h - m.title_h - m.p(150.0)) / 2;
        let mut y = m.title_h + m.p(14.0);
        let (used, size) = heap::usage();
        let cpu_now = self.cpu.back().copied().unwrap_or(0);
        let rows = [
            (if crate::smp::online() > 1 { "CPU, all cores" } else { "CPU" }, format!("{cpu_now}%")),
            ("Memory", format!("{} of {}", human(used as u64), human(size as u64))),
            ("Up for", uptime(info)),
        ];
        let clip = s.bounds();
        for (i, (label, value)) in rows.iter().enumerate() {
            let x = pad + w * [0, 22, 70][i] / 100;
            font::draw(s, x as f32, y + m.p(11.0), Face::Regular, m.small, label, theme::get().dim, clip);
            font::draw(s, x as f32, y + m.p(30.0), Face::Bold, m.f(16.0), value, theme::get().text, clip);
        }
        y += m.p(46.0);
        for (title, hist, color) in [("CPU load, last minute", &self.cpu, rgb(52, 199, 89)), ("Kernel memory in use", &self.mem, rgb(10, 132, 255))] {
            font::draw(s, pad as f32, y + m.p(12.0), Face::Bold, m.small, title, theme::get().text, clip);
            y += m.p(18.0);
            let r = Rect::new(pad, y, w, gh);
            s.rounded(r, m.f(8.0), rgb(28, 28, 32));
            for k in 1..4 {
                s.fill(Rect::new(r.x + m.p(6.0), r.y + r.h * k / 4, r.w - m.p(12.0), 1), rgb(52, 52, 58));
            }
            let n = HISTORY as i32;
            let step = (r.w - m.p(12.0)) as f32 / (n - 1) as f32;
            let start = n - hist.len() as i32;
            let inner = r.grow(-m.p(6.0));
            let pt = |i: usize, v: u8| (inner.x as f32 + (start + i as i32) as f32 * step, inner.bottom() as f32 - inner.h as f32 * v as f32 / 100.0);
            for (i, &v) in hist.iter().enumerate() {
                let (x, top) = pt(i, v);
                let bar = Rect::new(x as i32, top as i32, step.max(1.0) as i32 + 1, inner.bottom() - top as i32).intersect(&inner);
                s.fill(bar, crate::gfx::with_alpha(color, 60));
            }
            for i in 1..hist.len() {
                let (a, b2) = (pt(i - 1, hist[i - 1]), pt(i, hist[i]));
                s.line(a.0, a.1, b2.0, b2.1, m.f(1.6), color);
            }
            y += gh + m.p(14.0);
        }
    }
}

pub fn draw_about(s: &mut Surface, m: &M, info: &SysInfo) {
    let b = s.bounds();
    let t = theme::get();
    s.fill(b, t.window);
    let clip = s.bounds();
    let logo = m.p(92.0);
    let cx = b.w / 2;
    art::berry(s, (cx - logo / 2) as f32, (m.title_h + m.p(10.0)) as f32, logo as f32, None);
    let mut y = m.title_h + m.p(10.0) + logo + m.p(30.0);
    draw_centered(s, cx, y, Face::Bold, m.f(24.0), "Bramble", theme::get().text, clip);
    y += m.p(20.0);
    draw_centered(s, cx, y, Face::Regular, m.small, &format!("Version {}", env!("CARGO_PKG_VERSION")), theme::get().dim, clip);
    y += m.p(28.0);
    let rows = [("Board", info.board.to_string()), ("Memory", format!("{} MB", info.ram >> 20)), ("Display", format!("{} × {}", info.width, info.height))];
    for (label, value) in rows {
        let lw = font::measure(Face::Bold, m.small, label);
        font::draw(s, (cx - m.p(6.0) - lw) as f32, y, Face::Bold, m.small, label, theme::get().text, clip);
        let mut v = value;
        while font::measure(Face::Regular, m.small, &v) > b.w / 2 - m.p(16.0) && v.len() > 3 {
            v.pop();
        }
        font::draw(s, (cx + m.p(6.0)) as f32, y, Face::Regular, m.small, &v, theme::get().dim, clip);
        y += m.p(17.0);
    }
    let r = more_info_rect(m, b.w, b.h);
    s.rounded(r, m.f(6.0), t.button);
    s.rounded_border(r, m.f(6.0), 1.0, t.button_border);
    let (asc, desc) = font::metrics(Face::Regular, m.font);
    draw_centered(s, r.x + r.w / 2, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, "More Info…", theme::get().text, clip);
}

fn more_info_rect(m: &M, w: i32, h: i32) -> Rect {
    let bw = m.p(110.0);
    Rect::new((w - bw) / 2, h - m.p(48.0), bw, m.p(24.0))
}

pub fn about_more_info(m: &M, frame: Rect, x: i32, y: i32) -> bool {
    more_info_rect(m, frame.w, frame.h).contains(x, y)
}

pub fn draggable(m: &M, kind: &Kind, frame: Rect, x: i32, y: i32) -> bool {
    match kind {
        Kind::About => !more_info_rect(m, frame.w, frame.h).contains(x, y),
        Kind::Settings => y < m.p(TOOLBAR) && x > m.p(70.0),
        Kind::Disks => y < m.p(TOOLBAR) && x > m.p(70.0),
        Kind::Files => super::files::draggable(m, frame, x, y),
        _ => false,
    }
}
