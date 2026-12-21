mod engine;
mod look;
mod panel;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bramble_gui::sys;
use bramble_gui::ui::{self, Fonts, Rect, rounded};
use bramble_gui::window::{self, ALT, CMD, Event, FULL, Key, Menu, MenuItem, SHIFT, Wake, Window};

use engine::{Engine, Frame};
use look::{Bar, Controls, Hit, Overlay, WHITE};
use panel::{Action, Panel};

const PREFS: &str = "Library/Preferences/Player.conf";
const RECENT_MAX: usize = 8;
const IDLE_HIDE: Duration = Duration::from_millis(2000);
const FADE_MS: f32 = 240.0;
const MIN_W: f32 = 480.0;
const MAX_W: f32 = 1600.0;
const AUDIO_W: f32 = 440.0;
const AUDIO_H: f32 = 212.0;
const BAND: f32 = 52.0;
const WIN_STYLE: u64 = 1037;
const WIN_SIZE: u64 = 0x400;
const SKIP: f64 = 15.0;
const M_RECENT: u32 = 1000;
const M_CLEAR: u32 = 1100;
const M_FLOAT: u32 = 1101;
const M_UNDO: u32 = 1102;
const M_CUT: u32 = 1103;
const M_PASTE: u32 = 1104;
const M_ALL: u32 = 1105;

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| String::from("/")))
}

fn absolute(p: &str) -> PathBuf {
    let path = PathBuf::from(p);
    if path.is_absolute() {
        return path;
    }
    let base = std::env::var("PWD").map(PathBuf::from).ok().filter(|d| d.join(&path).exists()).or_else(|| std::env::current_dir().ok());
    base.map_or(path.clone(), |b| b.join(&path))
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

fn resize_window(win: &Window, w: i32, h: i32) {
    sys::syscall(WIN_STYLE, win.id as u64, WIN_SIZE, w.max(1) as u64, h.max(1) as u64);
}

fn fit_rect(src: (i32, i32), area: Rect) -> Rect {
    let (sw, sh) = (src.0.max(1) as f64, src.1.max(1) as f64);
    let k = (area.w as f64 / sw).min(area.h as f64 / sh);
    let (w, h) = (((sw * k).round() as i32).clamp(1, area.w.max(1)), ((sh * k).round() as i32).clamp(1, area.h.max(1)));
    Rect::new(area.x + (area.w - w) / 2, area.y + (area.h - h) / 2, w, h)
}

fn put_frame(s: &mut bramble_gui::Screen, f: &Frame, r: Rect) {
    if f.w == r.w && f.h == r.h {
        for y in 0..r.h {
            let ty = r.y + y;
            if ty < 0 || ty >= s.h {
                continue;
            }
            let x0 = r.x.max(0);
            let x1 = (r.x + r.w).min(s.w);
            if x0 >= x1 {
                continue;
            }
            let src = (y * f.w + (x0 - r.x)) as usize;
            let dst = (ty * s.w + x0) as usize;
            s.px[dst..dst + (x1 - x0) as usize].copy_from_slice(&f.px[src..src + (x1 - x0) as usize]);
        }
        return;
    }
    let cols: Vec<usize> = (0..r.w).map(|x| ((x as i64 * f.w as i64 / r.w.max(1) as i64) as i32).clamp(0, f.w - 1) as usize).collect();
    for y in 0..r.h {
        let ty = r.y + y;
        if ty < 0 || ty >= s.h {
            continue;
        }
        let sy = ((y as i64 * f.h as i64 / r.h.max(1) as i64) as i32).clamp(0, f.h - 1) as usize * f.w as usize;
        for (x, &sx) in cols.iter().enumerate() {
            let tx = r.x + x as i32;
            if tx >= 0 && tx < s.w {
                s.px[(ty * s.w + tx) as usize] = f.px[sy + sx];
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Stamp {
    size: (i32, i32),
    playing: bool,
    elapsed: u64,
    remaining: Option<u64>,
    level: u32,
    full: bool,
    pressed: Option<Hit>,
    dark: bool,
}

struct Movie {
    win: Window,
    engine: Engine,
    path: PathBuf,
    name: String,
    current: Option<Frame>,
    shown_pts: f64,
    frame_step: f64,
    full: bool,
    fade: f32,
    faded_at: Instant,
    active: Instant,
    mouse: (i32, i32),
    pressed: Option<Hit>,
    drag: Option<Hit>,
    was_playing: bool,
    last_seek: Instant,
    preview: bool,
    stepped: bool,
    fit_at: Option<Instant>,
    resized_at: Option<Instant>,
    bar_cache: Option<(Stamp, Overlay)>,
    band_cache: Option<((i32, bool), Overlay)>,
    dirty: bool,
    painted: Option<(u64, i32, i32, u32)>,
    shown_logged: bool,
    summarised: bool,
}

impl Movie {
    fn new(engine: Engine, path: &Path) -> Result<Movie, String> {
        let name = file_name(path);
        let (w, h) = match engine.media.video {
            Some((vw, vh)) => {
                let k = (MIN_W / vw as f32).max(1.0).min(MAX_W / vw as f32);
                ((vw as f32 * k).round() as i32, (vh as f32 * k).round() as i32)
            }
            None => (AUDIO_W as i32, AUDIO_H as i32),
        };
        let win = Window::open(&name, w, (h - 28).max(60)).map_err(|e| format!("the window could not be opened ({e})"))?;
        win.set_style(FULL);
        win.accept_drops();
        let now = Instant::now();
        Ok(Movie {
            win,
            engine,
            path: path.to_path_buf(),
            name,
            current: None,
            shown_pts: 0.0,
            frame_step: 1.0 / 25.0,
            full: false,
            fade: 1.0,
            faded_at: now,
            active: now,
            mouse: (-1, -1),
            pressed: None,
            drag: None,
            was_playing: false,
            last_seek: now,
            preview: true,
            stepped: false,
            fit_at: Some(now + Duration::from_millis(160)),
            resized_at: None,
            bar_cache: None,
            band_cache: None,
            dirty: true,
            painted: None,
            shown_logged: true,
            summarised: false,
        })
    }

    fn video(&self) -> Option<(i32, i32)> {
        self.engine.media.video
    }

    fn p(&self, v: f32) -> i32 {
        (v * self.win.scale).round() as i32
    }

    fn area(&self) -> Rect {
        Rect::new(0, 0, self.win.screen.w, self.win.screen.h)
    }

    fn video_rect(&self) -> Rect {
        self.video().map_or(Rect::default(), |v| fit_rect(v, self.area()))
    }

    fn bar(&self) -> Bar {
        let (w, h) = (self.win.screen.w, self.win.screen.h);
        let u = self.win.scale;
        if self.video().is_none() {
            let r = Rect::new(self.p(12.0), h - self.p(12.0) - self.p(62.0), w - self.p(24.0), self.p(62.0));
            return Bar::new(r, u, false);
        }
        let bw = (w - self.p(28.0)).min(self.p(560.0)).max(self.p(200.0).min(w));
        let bh = self.p(62.0);
        Bar::new(Rect::new((w - bw) / 2, h - bh - self.p(16.0), bw, bh), u, true)
    }

    fn position(&self) -> f64 {
        if self.engine.playing() { self.engine.position() } else { self.shown_pts.max(0.0).min(if self.engine.media.duration > 0.0 { self.engine.media.duration } else { f64::MAX }) }
    }

    fn wants_controls(&self) -> bool {
        let over = self.bar().rect.contains(self.mouse.0, self.mouse.1);
        !self.engine.playing() || self.drag.is_some() || over || self.active.elapsed() < IDLE_HIDE
    }

    fn show(&mut self, f: Frame) {
        if let Some(old) = self.current.as_ref() {
            let d = f.pts - old.pts;
            if d > 0.001 && d < 0.5 {
                self.frame_step = d;
            }
        }
        self.shown_pts = f.pts;
        if let Some(old) = self.current.replace(f) {
            self.engine.recycle(old);
        }
    }

    fn seek(&mut self, t: f64) {
        let t = if self.engine.media.duration > 0.0 { t.clamp(0.0, self.engine.media.duration) } else { t.max(0.0) };
        self.engine.seek(t);
        self.shown_pts = t;
        self.preview = self.video().is_some();
        self.stepped = false;
        self.last_seek = Instant::now();
        println!("player: seeked to {t:.2} s");
    }

    fn toggle(&mut self) {
        if self.engine.playing() {
            self.engine.pause();
            self.shown_pts = if self.video().is_some() { self.current.as_ref().map_or(self.engine.position(), |f| f.pts) } else { self.engine.position() };
            self.engine.step_clock(self.shown_pts);
            println!("player: paused at {:.2} s after {} frames shown, {} sound frames written to /dev/dsp", self.shown_pts, self.engine.shown, self.engine.audio_written());
        } else {
            if self.stepped {
                let t = self.shown_pts;
                self.engine.seek(t);
                self.stepped = false;
            } else if self.engine.finished() {
                self.seek(0.0);
            }
            self.engine.play();
            println!("player: playing from {:.2} s", self.engine.position());
            self.summarised = false;
        }
        self.active = Instant::now();
    }

    fn step(&mut self, forward: bool) {
        if self.video().is_none() || self.engine.playing() {
            let t = self.position() + if forward { 5.0 } else { -5.0 };
            self.seek(t);
            return;
        }
        if forward {
            if let (Some(f), _) = self.engine.next_frame(true) {
                self.show(f);
                self.engine.step_clock(self.shown_pts);
                self.stepped = true;
                self.preview = false;
            }
        } else {
            let t = (self.shown_pts - self.frame_step).max(0.0);
            self.engine.seek(t);
            self.shown_pts = t;
            self.engine.step_clock(t);
            self.preview = true;
        }
    }

    fn toggle_full(&mut self) {
        self.full = !self.full;
        self.win.zoom();
        self.dirty = true;
        println!("player: full screen {}", if self.full { "on" } else { "off" });
    }

    fn set_target(&self) {
        if self.video().is_some() {
            let r = self.video_rect();
            self.engine.set_target(r.w, r.h);
        }
    }

    fn scrub_to(&mut self, x: i32, last: bool) {
        let d = self.engine.media.duration;
        if d <= 0.0 {
            return;
        }
        let t = Bar::fraction(self.bar().track(), x) * d;
        self.shown_pts = t;
        if last || self.last_seek.elapsed() >= Duration::from_millis(90) {
            self.seek(t);
        }
    }

    fn stamp(&self, volume: u32) -> Stamp {
        let pos = self.position();
        let d = self.engine.media.duration;
        Stamp {
            size: (self.win.screen.w, self.win.screen.h),
            playing: self.engine.playing(),
            elapsed: pos as u64,
            remaining: (d > 0.0).then(|| (d - pos).max(0.0).ceil() as u64),
            level: if volume == 0 { 0 } else { volume / 34 + 1 },
            full: self.full,
            pressed: self.pressed,
            dark: ui::dark(),
        }
    }

    fn controls<'a>(&self, fonts: &'a mut Fonts, volume: u32, ink: look::Ink) -> Controls<'a> {
        let pos = self.position();
        let d = self.engine.media.duration;
        Controls { bar: self.bar(), playing: self.engine.playing(), elapsed: pos, remaining: (d > 0.0).then(|| (d - pos).max(0.0)), volume, full: self.full, pressed: self.pressed, ink, fonts }
    }

    fn paint(&mut self, fonts: &mut Fonts, volume: u32) {
        if self.video().is_none() {
            self.paint_audio(fonts, volume);
            return;
        }
        let stamp = self.stamp(volume);
        let bar = self.bar();
        let fade = (self.fade.clamp(0.0, 1.0) * 255.0).round() as u32;
        if fade > 0 && self.bar_cache.as_ref().is_none_or(|(k, _)| *k != stamp) {
            let mut c = self.controls(fonts, volume, look::video_ink());
            let o = Overlay::render(bar.rect.w, bar.rect.h, |s| look::draw_controls(s, &mut c, bar.rect.x, bar.rect.y));
            self.bar_cache = Some((stamp, o));
        }
        let band_h = self.p(BAND);
        let band_key = (self.win.screen.w, ui::dark());
        if fade > 0 && self.band_cache.as_ref().is_none_or(|(k, _)| *k != band_key) {
            let name = self.name.clone();
            let u = self.win.scale;
            let o = Overlay::render(self.win.screen.w, band_h, |s| look::title_band(s, fonts, &name, u));
            self.band_cache = Some((band_key, o));
        }
        let vr = self.video_rect();
        let full = self.dirty;
        let d = self.engine.media.duration;
        let pos = if self.drag == Some(Hit::Scrub) { self.shown_pts } else { self.position() };
        let s = &mut self.win.screen;
        if full {
            s.clear(0, 0, s.w, s.h, look::BLACK);
        } else {
            s.clear(0, 0, s.w, band_h, look::BLACK);
            s.clear(bar.rect.x, bar.rect.y, bar.rect.w, bar.rect.h, look::BLACK);
        }
        match &self.current {
            Some(f) => put_frame(s, f, vr),
            None => s.clear(vr.x, vr.y, vr.w, vr.h, look::BLACK),
        }
        if fade > 0 {
            if let Some((_, o)) = &self.band_cache {
                o.put(s, 0, 0, fade);
            }
            if let Some((_, o)) = &self.bar_cache {
                o.put(s, bar.rect.x, bar.rect.y, fade);
            }
            let ink = look::video_ink();
            let frac = if d > 0.0 { pos / d } else { 0.0 };
            let hot = self.drag == Some(Hit::Scrub) || bar.track().contains(self.mouse.0, self.mouse.1) || Rect::new(bar.scrub.x, bar.scrub.y, bar.scrub.w, bar.scrub.h).contains(self.mouse.0, self.mouse.1);
            look::draw_track(s, bar.track(), frac, hot, ink, fade, self.win.scale);
            if bar.volume.w > 0 {
                look::draw_track(s, bar.volume_track(), volume as f64 / 100.0, self.drag == Some(Hit::Volume), ink, fade, self.win.scale);
            }
        }
        self.dirty = false;
        if full {
            self.win.present();
        } else {
            let x0 = vr.x.min(bar.rect.x).min(0);
            let y0 = 0;
            let x1 = (vr.x + vr.w).max(bar.rect.x + bar.rect.w).max(self.win.screen.w);
            let y1 = (vr.y + vr.h).max(bar.rect.y + bar.rect.h);
            self.win.present_rect(x0, y0, x1 - x0, y1 - y0);
        }
        self.painted = Some((stamp.elapsed, (frac_px(self)), fade as i32, volume));
    }

    fn paint_audio(&mut self, fonts: &mut Fonts, volume: u32) {
        let u = self.win.scale;
        let p = |v: f32| (v * u).round() as i32;
        let t = *ui::theme();
        let bar = self.bar();
        let ink = look::audio_ink();
        let pos = if self.drag == Some(Hit::Scrub) { self.shown_pts } else { self.position() };
        let m = self.engine.media.clone();
        let name = self.name.clone();
        let mut c = self.controls(fonts, volume, ink);
        let s = &mut self.win.screen;
        let (w, h) = (s.w, s.h);
        s.clear(0, 0, w, h, t.window);
        let size = 13.0 * u;
        let label = look::fit(&c.fonts.bold, size, &name, w - p(160.0));
        let tw = c.fonts.bold.measure(size, &label);
        let (asc, desc) = c.fonts.bold.metrics(size);
        s.text(&mut c.fonts.bold, (w - tw) / 2, p(26.0) + (asc - desc.abs()) / 2, size, &label, t.dim);
        let tile = Rect::new(p(20.0), p(50.0), p(72.0), p(72.0));
        look::art_tile(s, tile, u);
        let x = tile.x + tile.w + p(16.0);
        let room = w - x - p(20.0);
        let title = if m.title.is_empty() { Path::new(&name).file_stem().map_or(name.clone(), |s| s.to_string_lossy().into_owned()) } else { m.title.clone() };
        let artist = if m.artist.is_empty() { String::from("Unknown artist") } else { m.artist.clone() };
        let mut details = vec![m.format.to_uppercase()];
        if !m.audio_codec.is_empty() && !m.format.eq_ignore_ascii_case(&m.audio_codec) {
            details.push(m.audio_codec.to_uppercase());
        }
        if let Some(r) = m.audio {
            details.push(format!("{:.1} kHz", r as f64 / 1000.0));
        }
        if !m.album.is_empty() {
            details.insert(0, m.album.clone());
        }
        let title = look::fit(&c.fonts.bold, 15.0 * u, &title, room);
        ui::text(s, &mut c.fonts.bold, x, p(60.0), 15.0 * u, &title, t.text);
        let artist = look::fit(&c.fonts.regular, 13.0 * u, &artist, room);
        ui::text(s, &mut c.fonts.regular, x, p(82.0), 13.0 * u, &artist, t.text);
        let details = look::fit(&c.fonts.regular, 11.5 * u, &details.join(" \u{b7} "), room);
        ui::text(s, &mut c.fonts.regular, x, p(102.0), 11.5 * u, &details, t.dim);
        look::draw_controls(s, &mut c, 0, 0);
        let d = m.duration;
        let frac = if d > 0.0 { pos / d } else { 0.0 };
        let hot = self.drag == Some(Hit::Scrub) || bar.scrub.contains(self.mouse.0, self.mouse.1);
        look::draw_track(s, bar.track(), frac, hot, ink, 255, u);
        if bar.volume.w > 0 {
            look::draw_track(s, bar.volume_track(), volume as f64 / 100.0, self.drag == Some(Hit::Volume), ink, 255, u);
        }
        self.dirty = false;
        self.win.present();
        self.painted = Some((pos as u64, frac_px(self), 255, volume));
    }

    fn click(&mut self, x: i32, y: i32, clicks: u8, app_volume: &mut u32, muted: &mut Option<u32>) -> bool {
        self.active = Instant::now();
        self.mouse = (x, y);
        let bar = self.bar();
        let visible = self.fade > 0.05 || self.video().is_none();
        match bar.hit(x, y).filter(|_| visible) {
            Some(Hit::Play) => {
                self.pressed = Some(Hit::Play);
                self.toggle();
            }
            Some(Hit::Back) => {
                self.pressed = Some(Hit::Back);
                let t = self.position() - SKIP;
                self.seek(t);
            }
            Some(Hit::Forward) => {
                self.pressed = Some(Hit::Forward);
                let t = self.position() + SKIP;
                self.seek(t);
            }
            Some(Hit::Mute) => {
                self.pressed = Some(Hit::Mute);
                match muted.take() {
                    Some(v) => *app_volume = v.max(10),
                    None => {
                        *muted = Some(*app_volume);
                        *app_volume = 0;
                    }
                }
                self.engine.set_volume(*app_volume);
            }
            Some(Hit::Volume) => {
                self.drag = Some(Hit::Volume);
                *app_volume = (Bar::fraction(bar.volume_track(), x) * 100.0).round() as u32;
                *muted = None;
                self.engine.set_volume(*app_volume);
            }
            Some(Hit::Scrub) => {
                self.drag = Some(Hit::Scrub);
                self.was_playing = self.engine.playing();
                if self.was_playing {
                    self.engine.pause();
                }
                self.scrub_to(x, true);
            }
            Some(Hit::Full) => {
                self.pressed = Some(Hit::Full);
                self.toggle_full();
            }
            Some(Hit::Bar) => {}
            None => {
                if clicks >= 2 && self.video().is_some() {
                    self.toggle_full();
                } else {
                    self.win.begin_move();
                }
            }
        }
        true
    }

    fn release(&mut self, x: i32) {
        if self.drag == Some(Hit::Scrub) {
            self.scrub_to(x, true);
            if self.was_playing {
                self.engine.play();
            }
        }
        self.drag = None;
        self.pressed = None;
    }

    fn tick(&mut self) -> (bool, i64) {
        let mut repaint = false;
        let mut wait: i64 = if self.engine.playing() { 100 } else { 1000 };
        if let Some(at) = self.fit_at
            && Instant::now() >= at
        {
            self.fit_at = None;
            let (mut w, mut h) = (self.win.screen.w, self.win.screen.h);
            if let Some(v) = self.video() {
                let r = fit_rect(v, self.area());
                if (r.w - w).abs() > 2 || (r.h - h).abs() > 2 {
                    resize_window(&self.win, r.w, r.h);
                    (w, h) = (r.w, r.h);
                }
            }
            println!("player: showing {} at {w}x{h}", self.name);
        } else if self.fit_at.is_some() {
            wait = wait.min(20);
        }
        if self.engine.playing() && self.engine.finished() {
            self.engine.stop_at_end();
            self.shown_pts = self.engine.position();
            println!("player: reached the end at {:.2} s after {} frames shown, {} sound frames written to /dev/dsp", self.shown_pts, self.engine.shown, self.engine.audio_written());
            if !self.summarised {
                self.summarised = true;
                println!("{}", self.engine.summary());
            }
            repaint = true;
        }
        if self.video().is_some() {
            if self.engine.playing() {
                let (f, due) = self.engine.next_frame(false);
                if let Some(f) = f {
                    self.show(f);
                    repaint = true;
                }
                wait = wait.min(due.map_or(5, |d| ((d * 1000.0) as i64).clamp(1, 20)));
            } else if self.preview {
                let (f, _) = self.engine.next_frame(true);
                if let Some(f) = f {
                    self.show(f);
                    self.engine.step_clock(self.shown_pts);
                    self.preview = false;
                    repaint = true;
                } else {
                    wait = wait.min(8);
                }
            }
            if let Some(at) = self.resized_at
                && at.elapsed() >= Duration::from_millis(250)
            {
                self.resized_at = None;
                let r = self.video_rect();
                if !self.engine.playing() && self.current.as_ref().is_some_and(|f| (f.w, f.h) != (r.w, r.h)) {
                    let t = self.shown_pts;
                    self.engine.seek(t);
                    self.engine.step_clock(t);
                    self.preview = true;
                }
            } else if self.resized_at.is_some() {
                wait = wait.min(50);
            }
            let target = if self.wants_controls() { 1.0 } else { 0.0 };
            if self.fade != target {
                let dt = self.faded_at.elapsed().as_secs_f32() * 1000.0 / FADE_MS;
                self.fade = if target > self.fade { (self.fade + dt).min(1.0) } else { (self.fade - dt).max(0.0) };
                repaint = true;
                wait = wait.min(16);
                if self.fade == 0.0 && self.shown_logged {
                    self.shown_logged = false;
                    println!("player: controls hidden at {:.2} s", self.position());
                } else if self.fade > 0.0 && !self.shown_logged {
                    self.shown_logged = true;
                    println!("player: controls shown at {:.2} s", self.position());
                }
            } else if target > 0.0 && self.engine.playing() {
                let left = IDLE_HIDE.saturating_sub(self.active.elapsed()).as_millis() as i64;
                wait = wait.min(left.max(10));
            }
            self.faded_at = Instant::now();
        }
        if !repaint && self.fade > 0.0 {
            let pos = self.position() as u64;
            if self.painted.is_none_or(|(e, px, _, _)| e != pos || px != frac_px(self)) {
                repaint = true;
            }
        }
        (repaint || self.dirty, wait)
    }
}

fn frac_px(m: &Movie) -> i32 {
    let d = m.engine.media.duration;
    let pos = if m.drag == Some(Hit::Scrub) { m.shown_pts } else { m.position() };
    if d <= 0.0 { 0 } else { (m.bar().track().w as f64 * (pos / d).clamp(0.0, 1.0)) as i32 }
}

struct Alert {
    win: Window,
    message: String,
    reason: String,
    then_panel: bool,
    pressed: bool,
}

impl Alert {
    fn ok(&self) -> Rect {
        let u = self.win.scale;
        let p = |v: f32| (v * u).round() as i32;
        Rect::new(p(16.0), self.win.screen.h - p(16.0) - p(28.0), self.win.screen.w - p(32.0), p(28.0))
    }

    fn draw(&mut self, fonts: &mut Fonts) {
        let u = self.win.scale;
        let p = |v: f32| (v * u).round() as i32;
        let t = *ui::theme();
        let ok = self.ok();
        let s = &mut self.win.screen;
        let w = s.w;
        s.clear(0, 0, w, s.h, t.window);
        let tile = Rect::new((w - p(56.0)) / 2, p(28.0), p(56.0), p(56.0));
        app_tile(s, tile, u);
        let mut y = tile.y + tile.h + p(14.0);
        for line in ui::wrap(&fonts.bold, 13.0 * u, &self.message, w - p(40.0)) {
            let lw = fonts.bold.measure(13.0 * u, &line);
            ui::text(s, &mut fonts.bold, (w - lw) / 2, y, 13.0 * u, &line, t.text);
            y += p(18.0);
        }
        y += p(4.0);
        for line in ui::wrap(&fonts.regular, 11.0 * u, &self.reason, w - p(40.0)) {
            let lw = fonts.regular.measure(11.0 * u, &line);
            ui::text(s, &mut fonts.regular, (w - lw) / 2, y, 11.0 * u, &line, t.text);
            y += p(15.0);
        }
        look::button(s, fonts, ok, "OK", true, u);
        if self.pressed {
            rounded(s, ok, 6.0 * u, 0x30000000);
        }
        self.win.present();
    }
}

fn app_tile(s: &mut bramble_gui::Screen, r: Rect, u: f32) {
    let mut tile = bramble_gui::Screen::new(r.w, r.h, 0);
    for y in 0..r.h {
        let k = y as f32 / r.h.max(1) as f32;
        let mix = |a: f32, b: f32| (a + (b - a) * k) as u8;
        tile.clear(0, y, r.w, 1, bramble_gui::rgb(mix(60.0, 18.0), mix(68.0, 22.0), mix(150.0, 60.0)));
    }
    let (cx, cy) = (r.w as f32 / 2.0, r.h as f32 / 2.0);
    ui::circle(&mut tile, cx, cy, r.w as f32 * 0.28, 0xF0FF_FFFF);
    look::play_glyph(&mut tile, cx + r.w as f32 * 0.02, cy, r.w as f32 * 0.26, bramble_gui::rgb(62, 44, 130));
    let mut mask = bramble_gui::Screen::new(r.w, r.h, 0);
    rounded(&mut mask, Rect::new(0, 0, r.w, r.h), 12.0 * u, WHITE);
    for y in 0..r.h {
        for x in 0..r.w {
            let a = mask.px[(y * r.w + x) as usize] & 255;
            if a > 0 {
                s.blend_at(r.x + x, r.y + y, ui::alpha(tile.px[(y * r.w + x) as usize] | 0xFF00_0000, a));
            }
        }
    }
}

struct App {
    fonts: Fonts,
    movie: Option<Movie>,
    panel: Option<Panel>,
    alert: Option<Alert>,
    recent: Vec<PathBuf>,
    volume: u32,
    muted: Option<u32>,
    menus: String,
    appearance_at: Instant,
}

impl App {
    fn load_prefs(&mut self) {
        let Ok(text) = fs::read_to_string(home().join(PREFS)) else { return };
        for line in text.lines() {
            match line.split_once('=') {
                Some(("volume", v)) => self.volume = v.trim().parse::<u32>().unwrap_or(80).min(100),
                Some(("recent", p)) if self.recent.len() < RECENT_MAX => self.recent.push(PathBuf::from(p)),
                _ => {}
            }
        }
    }

    fn save_prefs(&self) {
        let mut text = format!("volume={}\n", self.muted.unwrap_or(self.volume));
        for p in &self.recent {
            text.push_str(&format!("recent={}\n", p.display()));
        }
        let path = home().join(PREFS);
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(path, text);
    }

    fn remember(&mut self, p: &Path) {
        let p = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        self.recent.retain(|r| *r != p);
        self.recent.insert(0, p);
        self.recent.truncate(RECENT_MAX);
        self.save_prefs();
    }

    fn open(&mut self, path: &Path) {
        let started = Instant::now();
        match Engine::open(path, self.volume) {
            Ok(engine) => {
                let m = &engine.media;
                let video = m.video.map_or(String::from("no video"), |(w, h)| format!("{} {w}x{h}", m.video_codec));
                let audio = m.audio.map_or(String::from("no sound"), |r| format!("{} {r} Hz", m.audio_codec));
                println!("player: opened {} ({}, {video}, {audio}, {:.1} s) in {} ms", file_name(path), m.format, m.duration, started.elapsed().as_millis());
                self.movie = None;
                match Movie::new(engine, path) {
                    Ok(movie) => {
                        self.movie = Some(movie);
                        self.panel = None;
                        self.remember(path);
                    }
                    Err(e) => self.fail(path, &e),
                }
            }
            Err(why) => self.fail(path, &why),
        }
    }

    fn fail(&mut self, path: &Path, why: &str) {
        println!("player: {} could not be opened: {why}", file_name(path));
        let message = format!("The file \u{201c}{}\u{201d} couldn\u{2019}t be opened.", file_name(path));
        let reason = format!("{why}.");
        self.alert = None;
        let w = 340.0f32;
        let title = ui::wrap(&self.fonts.bold, 13.0, &message, (w - 40.0) as i32).len() as f32;
        let body = ui::wrap(&self.fonts.regular, 11.0, &reason, (w - 40.0) as i32).len() as f32;
        let h = 28.0 + 56.0 + 14.0 + title * 18.0 + 4.0 + body * 15.0 + 22.0 + 28.0 + 16.0;
        match Window::open("Player", w as i32, (h - 28.0) as i32) {
            Ok(win) => {
                win.set_style(FULL);
                self.alert = Some(Alert { win, message, reason, then_panel: self.movie.is_none(), pressed: false });
                self.panel = None;
            }
            Err(e) => {
                eprintln!("player: cannot open a window ({e})");
            }
        }
    }

    fn show_panel(&mut self) {
        if let Some(p) = &self.panel {
            p.win.zoom();
            p.win.zoom();
            return;
        }
        if let Some(m) = self.movie.as_mut()
            && m.engine.playing()
        {
            m.toggle();
        }
        match Panel::open(&self.recent) {
            Ok(p) => {
                println!("player: showing the open panel");
                self.panel = Some(p);
            }
            Err(e) => eprintln!("player: cannot open a window ({e})"),
        }
    }

    fn update_menus(&mut self) {
        let movie = self.movie.is_some();
        let full = self.movie.as_ref().is_some_and(|m| m.full);
        let mut file = vec![MenuItem::key("Open\u{2026}", 'o'), MenuItem::new("Open Recent", 0).enabled(false)];
        for (i, p) in self.recent.iter().enumerate() {
            file.push(MenuItem::new(&format!("    {}", file_name(p)), M_RECENT + i as u32));
        }
        file.push(MenuItem::new("Clear Menu", M_CLEAR).enabled(!self.recent.is_empty()));
        file.push(MenuItem::separator());
        file.push(MenuItem::key("Close", 'w'));
        let menus = vec![
            Menu::new("File", file),
            Menu::new(
                "Edit",
                vec![
                    MenuItem::new("Undo", M_UNDO).keys("\u{2318}Z").enabled(false),
                    MenuItem::separator(),
                    MenuItem::new("Cut", M_CUT).keys("\u{2318}X").enabled(false),
                    MenuItem::key("Copy", 'c').enabled(movie),
                    MenuItem::new("Paste", M_PASTE).keys("\u{2318}V").enabled(false),
                    MenuItem::new("Select All", M_ALL).keys("\u{2318}A").enabled(false),
                ],
            ),
            Menu::new("View", vec![MenuItem::key(if full { "Exit Full Screen" } else { "Enter Full Screen" }, 'f').enabled(self.movie.as_ref().is_some_and(|m| m.video().is_some())), MenuItem::new("Float on Top", M_FLOAT).enabled(false)]),
        ];
        let key = format!("{movie}{full}{:?}", self.recent);
        if key != self.menus {
            self.menus = key;
            window::set_app_menus(&menus);
        }
    }

    fn close_front(&mut self, id: u32) {
        if self.alert.as_ref().is_some_and(|a| a.win.id == id) {
            self.dismiss_alert();
        } else if self.panel.as_ref().is_some_and(|p| p.win.id == id) {
            self.panel = None;
        } else if self.movie.is_some() {
            self.movie = None;
        } else if self.panel.is_some() {
            self.panel = None;
        }
    }

    fn dismiss_alert(&mut self) {
        if let Some(a) = self.alert.take()
            && a.then_panel
        {
            self.show_panel();
        }
    }

    fn key(&mut self, key: Key, mods: u32) -> bool {
        let cmd = mods & CMD != 0;
        match key {
            Key::Char('o') if cmd => {
                self.show_panel();
                return true;
            }
            Key::Char('c') if cmd => {
                if let Some(m) = &self.movie {
                    window::set_clipboard(&m.path.display().to_string());
                }
                return true;
            }
            _ => {}
        }
        let Some(m) = self.movie.as_mut() else { return false };
        m.active = Instant::now();
        match key {
            Key::Char(' ') if !cmd => m.toggle(),
            Key::Char('f') if cmd => {
                if m.video().is_some() {
                    m.toggle_full();
                }
            }
            Key::Esc if m.full => m.toggle_full(),
            Key::Char('k' | 'K') if !cmd => {
                if m.engine.playing() {
                    m.toggle();
                }
            }
            Key::Char('l' | 'L') if !cmd => {
                if !m.engine.playing() {
                    m.toggle();
                }
            }
            Key::Char('j' | 'J') if !cmd => {
                let t = m.position() - 5.0;
                m.seek(t);
            }
            Key::Left if mods & ALT != 0 => m.seek(0.0),
            Key::Right if mods & ALT != 0 => {
                let d = m.engine.media.duration;
                m.seek(d);
            }
            Key::Left if mods & SHIFT != 0 => {
                let t = m.position() - SKIP;
                m.seek(t);
            }
            Key::Right if mods & SHIFT != 0 => {
                let t = m.position() + SKIP;
                m.seek(t);
            }
            Key::Left => m.step(false),
            Key::Right => m.step(true),
            Key::Up | Key::Down => {
                let base = self.muted.take().unwrap_or(self.volume);
                self.volume = if key == Key::Up { (base + 10).min(100) } else { base.saturating_sub(10) };
                m.engine.set_volume(self.volume);
                println!("player: volume {}%", self.volume);
                self.save_prefs();
            }
            _ => return false,
        }
        true
    }

    fn menu(&mut self, id: u32) {
        if id == M_CLEAR {
            self.recent.clear();
            self.save_prefs();
        } else if (M_RECENT..M_RECENT + RECENT_MAX as u32).contains(&id)
            && let Some(p) = self.recent.get((id - M_RECENT) as usize).cloned()
        {
            self.open(&p);
        }
    }

    fn take_opened(&mut self) {
        let mut last = None;
        while let Some(p) = window::opened() {
            last = Some(p);
        }
        if let Some(p) = last {
            self.open(Path::new(&p));
        }
    }

    fn movie_event(&mut self, e: Event) {
        let Some(m) = self.movie.as_mut() else { return };
        match e {
            Event::Resize { .. } => {
                m.dirty = true;
                m.bar_cache = None;
                m.band_cache = None;
                m.set_target();
                if !m.engine.playing() && m.current.is_some() {
                    m.resized_at = Some(Instant::now());
                }
            }
            Event::Close => {
                if let Some(mv) = &self.movie {
                    if !mv.summarised {
                        println!("{}", mv.engine.summary());
                    }
                }
                self.movie = None
            }
            Event::Move { x, y, .. } => {
                if (x, y) != m.mouse {
                    m.active = Instant::now();
                }
                m.mouse = (x, y);
                match m.drag {
                    Some(Hit::Scrub) => m.scrub_to(x, false),
                    Some(Hit::Volume) => {
                        self.volume = (Bar::fraction(m.bar().volume_track(), x) * 100.0).round() as u32;
                        self.muted = None;
                        m.engine.set_volume(self.volume);
                    }
                    _ => {}
                }
            }
            Event::Down { x, y, clicks, button, .. } if button <= 1 => {
                m.click(x, y, clicks, &mut self.volume, &mut self.muted);
            }
            Event::Up { x, .. } => {
                let was = (m.drag, m.pressed);
                m.release(x);
                if was.0 == Some(Hit::Volume) || was.1 == Some(Hit::Mute) {
                    self.save_prefs();
                }
            }
            Event::Focus(true) if ui::sync_appearance() => {
                m.dirty = true;
                m.bar_cache = None;
            }
            _ => {}
        }
    }

    fn run(&mut self) {
        loop {
            if self.movie.is_none() && self.panel.is_none() && self.alert.is_none() {
                self.save_prefs();
                return;
            }
            self.update_menus();
            let mut wait: i64 = 1000;
            let volume = self.volume;
            if let Some(m) = self.movie.as_mut() {
                let (repaint, w) = m.tick();
                if repaint {
                    m.paint(&mut self.fonts, volume);
                }
                wait = wait.min(w);
            }
            if self.appearance_at.elapsed() >= Duration::from_secs(1) {
                self.appearance_at = Instant::now();
                if ui::sync_appearance() {
                    if let Some(m) = self.movie.as_mut() {
                        m.dirty = true;
                        m.bar_cache = None;
                    }
                    if let Some(p) = self.panel.as_mut() {
                        p.draw(&mut self.fonts);
                    }
                    if let Some(a) = self.alert.as_mut() {
                        a.draw(&mut self.fonts);
                    }
                }
            }
            let (id, e) = match window::wait(wait.max(0), &[]) {
                Wake::Event(id, e) => (id, e.shortcut()),
                _ => continue,
            };
            if let Event::Menu(n) = e {
                self.menu(n);
                continue;
            }
            if matches!(e, Event::Open | Event::Drop { .. }) {
                self.take_opened();
                continue;
            }
            if let Event::Key { key, mods } = e
                && mods & CMD != 0
                && key == Key::Char('w')
            {
                self.close_front(id);
                continue;
            }
            if let Some(a) = self.alert.as_mut().filter(|a| a.win.id == id) {
                a.win.apply(&e);
                match e {
                    Event::Close | Event::Key { key: Key::Enter | Key::Esc, .. } => self.dismiss_alert(),
                    Event::Down { x, y, .. } => {
                        if a.ok().contains(x, y) {
                            a.pressed = true;
                            a.draw(&mut self.fonts);
                        } else {
                            a.win.begin_move();
                        }
                    }
                    Event::Up { x, y, .. } => {
                        let hit = a.pressed && a.ok().contains(x, y);
                        a.pressed = false;
                        if hit {
                            self.dismiss_alert();
                        } else {
                            a.draw(&mut self.fonts);
                        }
                    }
                    Event::Resize { .. } | Event::Focus(_) => a.draw(&mut self.fonts),
                    _ => {}
                }
                continue;
            }
            if let Some(p) = self.panel.as_mut().filter(|p| p.win.id == id) {
                p.win.apply(&e);
                if let Event::Key { key, mods } = e
                    && mods & CMD != 0
                    && self.key(key, mods)
                {
                    continue;
                }
                let Some(p) = self.panel.as_mut() else { continue };
                match p.event(e) {
                    Action::Nothing => {}
                    Action::Redraw => p.draw(&mut self.fonts),
                    Action::Open(path) => self.open(&path),
                    Action::Cancel => {
                        self.panel = None;
                    }
                }
                continue;
            }
            if let Some(m) = self.movie.as_mut().filter(|m| m.win.id == id) {
                m.win.apply(&e);
                if let Event::Key { key, mods } = e {
                    self.key(key, mods);
                    continue;
                }
                self.movie_event(e);
                continue;
            }
            if let Event::Key { key, mods } = e {
                self.key(key, mods);
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 2 && args[1] == "--check" {
        let mut bad = 0;
        for p in &args[2..] {
            match engine::probe(&absolute(p), 24) {
                Ok(s) => println!("player: check {}: {s}", file_name(Path::new(p))),
                Err(e) => {
                    bad += 1;
                    println!("player: check {}: could not be opened: {e}", file_name(Path::new(p)));
                }
            }
        }
        std::process::exit(if bad > 0 { 1 } else { 0 });
    }
    let Some(fonts) = Fonts::system() else {
        eprintln!("player: cannot load the system fonts");
        std::process::exit(1);
    };
    ui::sync_appearance();
    let mut app = App { fonts, movie: None, panel: None, alert: None, recent: Vec::new(), volume: 80, muted: None, menus: String::new(), appearance_at: Instant::now() };
    app.load_prefs();
    let start = args.get(1).filter(|a| !a.starts_with('-')).cloned().or_else(window::opened);
    match start {
        Some(p) => app.open(&absolute(&p)),
        None => app.show_panel(),
    }
    if let Some(p) = app.panel.as_mut() {
        p.draw(&mut app.fonts);
    }
    app.run();
}
