use std::format;
use std::string::String;
use std::vec::Vec;

use crate::ui::Key;
use crate::{M, draw_centered, picture};
use crate::gfx::{Face, Rect, Surface, fill_polygon, font, rgb, rgba};
use crate::timer;

const STAY_US: u64 = 4_000_000;
const FADE_US: u64 = 700_000;
const CONTROLS_US: u64 = 2_500_000;

#[derive(PartialEq, Eq)]
pub enum Action {
    None,
    Redraw,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Back,
    Play,
    Next,
    Close,
}

pub struct Show {
    pub surface: Surface,
    pub controls: bool,
    paths: Vec<String>,
    index: usize,
    old: Surface,
    new: Surface,
    fade_from: u64,
    next_at: u64,
    playing: bool,
    controls_until: u64,
    pending: Option<usize>,
}

fn us(n: u64) -> u64 {
    timer::us_to_ticks(n)
}

fn slide(path: &str, w: i32, h: i32, m: &M) -> Option<Surface> {
    let got = match crate::decoder::request(path, w, h, false) {
        crate::decoder::Ask::Ready(r) => r.map(|p| p.surface),
        crate::decoder::Ask::Waiting => return None,
    };
    let mut s = Surface::new(w, h, rgb(0, 0, 0));
    match got {
        Ok(p) => {
            let b = s.bounds();
            s.copy_from(&p, (w - p.w) / 2, (h - p.h) / 2, b);
        }
        Err(e) => {
            let b = s.bounds();
            draw_centered(&mut s, w / 2, h / 2 - m.p(10.0), Face::Bold, m.font, picture::file_name(path), rgb(235, 235, 238), b);
            draw_centered(&mut s, w / 2, h / 2 + m.p(12.0), Face::Regular, m.small, &e, rgb(160, 160, 166), b);
        }
    }
    Some(s)
}

fn mix(a: u32, b: u32, t: u32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = ((a >> s) & 255, (b >> s) & 255);
        ((x * (256 - t) + y * t) >> 8) << s
    };
    0xFF00_0000 | ch(16) | ch(8) | ch(0)
}

impl Show {
    pub fn new(m: &M, paths: Vec<String>, start: usize, w: i32, h: i32, now: u64) -> Show {
        let index = start.min(paths.len().saturating_sub(1));
        let mut show = Show {
            surface: Surface::new(w, h, rgb(0, 0, 0)),
            controls: true,
            paths,
            index,
            old: Surface::new(w, h, rgb(0, 0, 0)),
            new: Surface::new(w, h, rgb(0, 0, 0)),
            fade_from: now,
            next_at: now + us(FADE_US + STAY_US),
            playing: true,
            controls_until: now + us(CONTROLS_US),
            pending: None,
        };
        show.go(m, index, now);
        show.render(m, now);
        show
    }

    pub fn index(&self) -> usize {
        self.index
    }

    fn go(&mut self, m: &M, index: usize, now: u64) {
        let index = index % self.paths.len();
        match slide(&self.paths[index], self.new.w, self.new.h, m) {
            Some(next) => self.install(index, next, now),
            None => self.pending = Some(index),
        }
    }

    fn install(&mut self, index: usize, next: Surface, now: u64) {
        self.pending = None;
        self.index = index;
        self.old = std::mem::replace(&mut self.new, next);
        let now = now.max(timer::now());
        self.fade_from = now;
        self.next_at = now + us(FADE_US + STAY_US);
        println!("files: slideshow picture {} of {} {}", self.index + 1, self.paths.len(), picture::file_name(&self.paths[self.index]));
        if self.paths.len() > 1 {
            let ahead = &self.paths[(self.index + 1) % self.paths.len()];
            let _ = crate::decoder::request(ahead, self.new.w, self.new.h, false);
        }
    }

    fn step(&mut self, m: &M, d: isize, now: u64) {
        let n = self.paths.len() as isize;
        let i = (self.pending.unwrap_or(self.index) as isize + d).rem_euclid(n) as usize;
        self.go(m, i, now);
    }

    fn fading(&self, now: u64) -> bool {
        now < self.fade_from + us(FADE_US)
    }

    pub fn deadline(&self, now: u64) -> u64 {
        if self.fading(now) || self.pending.is_some() {
            return now;
        }
        let mut t = u64::MAX;
        if self.playing {
            t = t.min(self.next_at);
        }
        if self.controls {
            t = t.min(self.controls_until);
        }
        t.max(now)
    }

    pub fn tick(&mut self, m: &M, now: u64) -> bool {
        let mut dirty = self.fading(now);
        if let Some(i) = self.pending
            && let Some(next) = slide(&self.paths[i], self.new.w, self.new.h, m)
        {
            self.install(i, next, now);
            dirty = true;
        }
        if self.playing && self.paths.len() > 1 && now >= self.next_at && self.pending.is_none() {
            self.step(m, 1, now);
            dirty = true;
        }
        let show = now < self.controls_until;
        if show != self.controls {
            self.controls = show;
            dirty = true;
        }
        if dirty {
            self.render(m, now);
        }
        dirty
    }

    pub fn poke(&mut self, m: &M, now: u64) -> bool {
        self.controls_until = now + us(CONTROLS_US);
        if !self.controls {
            self.controls = true;
            self.render(m, now);
            return true;
        }
        false
    }

    fn bar(&self, m: &M) -> (Rect, [(Control, Rect); 4]) {
        let (w, h) = (self.surface.w, self.surface.h);
        let bw = m.p(300.0);
        let bar = Rect::new((w - bw) / 2, h - m.p(90.0), bw, m.p(52.0));
        let b = m.p(40.0);
        let y = bar.y + (bar.h - b) / 2;
        let x0 = bar.x + m.p(14.0);
        let items = [
            (Control::Back, Rect::new(x0, y, b, b)),
            (Control::Play, Rect::new(x0 + m.p(46.0), y, b, b)),
            (Control::Next, Rect::new(x0 + m.p(92.0), y, b, b)),
            (Control::Close, Rect::new(bar.right() - m.p(14.0) - b, y, b, b)),
        ];
        (bar, items)
    }

    pub fn render(&mut self, m: &M, now: u64) {
        let fade = self.fading(now);
        if fade {
            let t = (((now - self.fade_from) * 256) / us(FADE_US).max(1)).min(256) as u32;
            for ((d, &a), &b) in self.surface.px.iter_mut().zip(&self.old.px).zip(&self.new.px) {
                *d = mix(a, b, t);
            }
        } else {
            self.surface.px.copy_from_slice(&self.new.px);
        }
        if !self.controls {
            return;
        }
        let clip = self.surface.bounds();
        let (bar, items) = self.bar(m);
        let s = &mut self.surface;
        let name = picture::file_name(&self.paths[self.index]);
        let label = format!("{name}  ·  {} of {}", self.index + 1, self.paths.len());
        let tw = font::measure(Face::Regular, m.small, &label) + m.p(24.0);
        let top = Rect::new((s.w - tw) / 2, m.p(18.0), tw, m.p(26.0));
        s.rounded(top, m.f(13.0), rgba(20, 20, 22, 190));
        let (asc, desc) = font::metrics(Face::Regular, m.small);
        draw_centered(s, top.x + top.w / 2, top.y + (top.h + asc - desc) / 2, Face::Regular, m.small, &label, rgb(240, 240, 242), clip);
        s.rounded(bar, m.f(16.0), rgba(20, 20, 22, 200));
        let ink = rgb(240, 240, 242);
        for (c, r) in items {
            let (cx, cy) = ((r.x + r.w / 2) as f32, (r.y + r.h / 2) as f32);
            let u = m.f(1.0);
            match c {
                Control::Back | Control::Next => {
                    let d = if c == Control::Next { 1.0 } else { -1.0 };
                    for k in [-4.0f32, 5.0] {
                        let x = cx + d * k * u;
                        fill_polygon(s, &[(x - d * 7.0 * u, cy - 8.0 * u), (x + d * 3.0 * u, cy), (x - d * 7.0 * u, cy + 8.0 * u)], ink, clip);
                    }
                }
                Control::Play => {
                    if self.playing {
                        s.rounded(Rect::new((cx - 7.0 * u) as i32, (cy - 9.0 * u) as i32, (5.0 * u) as i32, (18.0 * u) as i32), m.f(1.5), ink);
                        s.rounded(Rect::new((cx + 2.0 * u) as i32, (cy - 9.0 * u) as i32, (5.0 * u) as i32, (18.0 * u) as i32), m.f(1.5), ink);
                    } else {
                        fill_polygon(s, &[(cx - 6.0 * u, cy - 10.0 * u), (cx + 10.0 * u, cy), (cx - 6.0 * u, cy + 10.0 * u)], ink, clip);
                    }
                }
                Control::Close => {
                    let d = 6.5 * u;
                    s.line(cx - d, cy - d, cx + d, cy + d, 2.2 * u, ink);
                    s.line(cx - d, cy + d, cx + d, cy - d, 2.2 * u, ink);
                }
            }
        }
    }

    pub fn click(&mut self, m: &M, x: i32, y: i32, now: u64) -> Action {
        self.controls_until = now + us(CONTROLS_US);
        let (bar, items) = self.bar(m);
        if self.controls && bar.contains(x, y) {
            match items.iter().find(|(_, r)| r.contains(x, y)).map(|(c, _)| *c) {
                Some(Control::Back) => self.step(m, -1, now),
                Some(Control::Next) => self.step(m, 1, now),
                Some(Control::Play) => self.toggle(now),
                Some(Control::Close) => return Action::Close,
                None => return Action::None,
            }
        } else if !self.controls {
            self.controls = true;
        } else {
            self.step(m, 1, now);
        }
        self.render(m, now);
        Action::Redraw
    }

    fn toggle(&mut self, now: u64) {
        self.playing = !self.playing;
        if self.playing {
            self.next_at = now + us(STAY_US);
        }
        println!("files: slideshow {}", if self.playing { "playing" } else { "paused" });
    }

    pub fn key(&mut self, m: &M, k: Key, now: u64) -> Action {
        match k {
            Key::Esc | Key::Char('q') => return Action::Close,
            Key::Right | Key::Down | Key::PageDown => self.step(m, 1, now),
            Key::Left | Key::Up | Key::PageUp => self.step(m, -1, now),
            Key::Home => self.go(m, 0, now),
            Key::End => self.go(m, self.paths.len() - 1, now),
            Key::Char(' ') | Key::Enter => {
                self.toggle(now);
                self.controls_until = now + us(CONTROLS_US);
                self.controls = true;
            }
            _ => return Action::None,
        }
        self.render(m, now);
        Action::Redraw
    }
}
