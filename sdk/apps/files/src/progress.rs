use std::sync::Arc;

use crate::copier::{DELETING, Op};
use crate::gfx::{Face, Rect, Surface, font, rgb};
use crate::ui::{self, human};
use crate::{M, prefs, theme, timer};

pub const WIDTH: f32 = 460.0;
pub const ROW: f32 = 66.0;
const PAD: f32 = 18.0;
const STOP: f32 = 8.0;
const SETTLE_US: u64 = 1_500_000;
pub const SHOW_US: u64 = 500_000;

struct Row {
    op: Arc<Op>,
    rate: f64,
    at: u64,
    seen: u64,
}

pub struct Progress {
    rows: Vec<Row>,
    pub cap: usize,
    hits: Vec<(Rect, u64)>,
    logged: Vec<u64>,
}

pub fn height(rows: usize) -> i32 {
    (ROW * rows.max(1) as f32 + 8.0) as i32
}

fn plural(n: usize, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

fn about(secs: f64) -> String {
    let s = secs.ceil() as u64;
    match s {
        0..=4 => String::from("about 5 seconds"),
        5..=59 => format!("about {} seconds", s.div_ceil(5) * 5),
        60..=89 => String::from("about a minute"),
        90..=3599 => format!("about {} minutes", (s + 30) / 60),
        3600..=5399 => String::from("about an hour"),
        _ => format!("about {} hours", (s + 1800) / 3600),
    }
}

fn label(op: &Op) -> String {
    let what = plural(op.count, "item");
    if op.verb == DELETING {
        return format!("Deleting {what}");
    }
    let name = op.dest.rsplit('/').find(|p| !p.is_empty()).unwrap_or("/");
    format!("{} {what} to “{name}”", op.verb)
}

impl Progress {
    pub fn new(cap: usize) -> Progress {
        Progress { rows: Vec::new(), cap, hits: Vec::new(), logged: Vec::new() }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn update(&mut self, ops: &[Arc<Op>], now: u64) -> bool {
        let before = self.rows.len();
        self.rows.retain(|r| ops.iter().any(|o| o.id == r.op.id));
        let mut changed = before != self.rows.len();
        for o in ops {
            if !self.rows.iter().any(|r| r.op.id == o.id) {
                self.rows.push(Row { op: o.clone(), rate: 0.0, at: now, seen: o.done() });
                changed = true;
            }
        }
        for r in &mut self.rows {
            let done = r.op.done();
            let dt = now.saturating_sub(r.at) as f64 / timer::us_to_ticks(1_000_000).max(1) as f64;
            if dt < 0.2 {
                continue;
            }
            let inst = done.saturating_sub(r.seen) as f64 / dt;
            r.rate = if r.rate == 0.0 { inst } else { r.rate * 0.75 + inst * 0.25 };
            r.at = now;
            r.seen = done;
            changed = true;
        }
        changed
    }

    pub fn click(&self, x: i32, y: i32) -> Option<u64> {
        self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, id)| *id)
    }

    fn detail(&self, r: &Row, now: u64) -> String {
        let (done, total) = (r.op.done(), r.op.total);
        let amount = if r.op.verb == DELETING { format!("{done} of {}", plural(total as usize, "item")) } else { format!("{} of {}", human(done), human(total)) };
        let settled = now.saturating_sub(r.op.started) >= timer::us_to_ticks(SETTLE_US);
        if !settled || r.rate <= 0.0 {
            return format!("{amount} — Estimating time remaining…");
        }
        format!("{amount} — {}", about(total.saturating_sub(done) as f64 / r.rate))
    }

    pub fn draw(&mut self, s: &mut Surface, m: &M, window: u32, title_h: i32) {
        let pal = theme::get();
        let b = s.bounds();
        s.fill(b, pal.window);
        let now = timer::now();
        let pad = m.p(PAD);
        let accent = prefs::accent();
        let (asc, _) = font::metrics(Face::Regular, m.font);
        let (sasc, _) = font::metrics(Face::Regular, m.small);
        let stop_r = m.f(STOP);
        let bar_w = b.w - 2 * pad - m.p(STOP * 2.0 + 12.0);
        self.hits.clear();
        let mut lines = Vec::new();
        for (k, r) in self.rows.iter().enumerate() {
            let y = m.p(4.0) + k as i32 * m.p(ROW);
            if k > 0 {
                s.fill(Rect::new(pad, y, b.w - 2 * pad, 1), pal.divider);
            }
            let text = label(&r.op);
            font::draw(s, pad as f32, y + m.p(16.0) + asc / 2, Face::Regular, m.font, &ui::ellipsize(Face::Regular, m.font, &text, bar_w), pal.text, b);
            let bar = Rect::new(pad, y + m.p(31.0), bar_w, m.p(6.0));
            s.rounded(bar, m.f(3.0), pal.track);
            let frac = if r.op.total == 0 { 0.0 } else { (r.op.done() as f64 / r.op.total as f64).min(1.0) };
            let w = (bar.w as f64 * frac) as i32;
            if w > 0 {
                s.rounded(Rect::new(bar.x, bar.y, w.max(bar.h), bar.h), m.f(3.0), accent);
            }
            let detail = self.detail(r, now);
            font::draw(s, pad as f32, y + m.p(50.0) + sasc / 2, Face::Regular, m.small, &ui::ellipsize(Face::Regular, m.small, &detail, bar_w), pal.dim, b);
            let cx = (b.w - pad) as f32 - stop_r;
            let cy = (bar.y + bar.h / 2) as f32;
            s.circle(cx, cy, stop_r, pal.dim);
            let k2 = stop_r * 0.38;
            let white = rgb(255, 255, 255);
            s.line(cx - k2, cy - k2, cx + k2, cy + k2, m.f(1.5), white);
            s.line(cx - k2, cy + k2, cx + k2, cy - k2, m.f(1.5), white);
            let hit = Rect::new((cx - stop_r) as i32 - m.p(4.0), (cy - stop_r) as i32 - m.p(4.0), (stop_r * 2.0) as i32 + m.p(8.0), (stop_r * 2.0) as i32 + m.p(8.0));
            self.hits.push((hit, r.op.id));
            lines.push(format!("files: copy row {} {text} stop at {} {}", k + 1, cx as i32, cy as i32 + title_h));
        }
        let ids: Vec<u64> = self.rows.iter().map(|r| r.op.id).collect();
        if ids != self.logged {
            self.logged = ids;
            println!("files: copy window {window} shows {} rows", self.rows.len());
            for l in lines {
                println!("{l}");
            }
        }
    }
}

pub fn wanted(ops: &[Arc<Op>], now: u64) -> bool {
    ops.iter().any(|o| now.saturating_sub(o.started) >= timer::us_to_ticks(SHOW_US))
}
