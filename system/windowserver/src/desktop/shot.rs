use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use super::{CursorKind, Desktop, Item, Mode, art, client, files, item, png, prefs, sep, theme};
use crate::gfx::{Face, Rect, Surface, blend, font, rgb, rgba};
use crate::input::Mouse;
use crate::{clock, timer};
use bramble_draw::metrics::M;
use bramble_draw::ui::Key;

const SHOW_US: u64 = 5_000_000;
const SLIDE_US: u64 = 280_000;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pick {
    Screen,
    Window,
    Area,
}

pub struct Shot {
    pick: Pick,
    clip: bool,
    panel: bool,
    origin: Option<(i32, i32)>,
    sel: Option<Rect>,
    hover: Option<(u32, Rect)>,
    at: (i32, i32),
    drawn: Rect,
    bar: Option<Bar>,
}

struct Bar {
    rect: Rect,
    surface: Surface,
    buttons: Vec<Rect>,
    hover: Option<usize>,
}

pub struct Thumb {
    path: String,
    surface: Surface,
    home: Rect,
    start: u64,
    leaving: Option<u64>,
    press: Option<(i32, bool)>,
    dx: i32,
    ready: Arc<AtomicBool>,
    open_when_ready: bool,
    drawn: Rect,
}

const B_CLOSE: usize = 0;
const B_SCREEN: usize = 1;
const B_WINDOW: usize = 2;
const B_AREA: usize = 3;
const B_OPTIONS: usize = 4;
const B_CAPTURE: usize = 5;

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
}

fn span(a: (i32, i32), b: (i32, i32)) -> Rect {
    let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
    let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
    Rect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1)
}

pub fn cross(scale: f32) -> art::Cursor {
    let arm = (11.0 * scale).round() as i32;
    let n = 2 * arm + 1;
    let mut s = Surface::new(n, n, 0);
    let w = scale.max(1.0);
    let c = arm as f32 + 0.5;
    for (width, colour) in [(w + 2.0, rgba(255, 255, 255, 230)), (w, rgb(0, 0, 0))] {
        s.line(c, 0.5, c, n as f32 - 0.5, width, colour);
        s.line(0.5, c, n as f32 - 0.5, c, width, colour);
    }
    art::Cursor { surface: s, hot: (arm, arm) }
}

fn label(m: &M, text: &str) -> Surface {
    let size = m.f(11.0);
    let pad = m.p(5.0);
    let w = font::measure(Face::Regular, size, text) + 2 * pad;
    let h = m.p(18.0);
    let mut s = Surface::new(w, h, 0);
    s.rounded(Rect::new(0, 0, w, h), m.f(5.0), rgba(20, 20, 22, 200));
    font::draw(&mut s, pad as f32, h / 2 + (size * 0.36) as i32, Face::Regular, size, text, rgb(255, 255, 255), Rect::new(0, 0, w, h));
    s
}

fn shutter() -> Vec<i16> {
    let rate = 44_100usize;
    let mut out = vec![0i16; rate * 18 / 100];
    let mut seed = 0x1234_5678u32;
    for (start, gain) in [(0usize, 0.55f32), (rate * 7 / 100, 0.4)] {
        let mut low = 0.0f32;
        for i in 0..rate * 5 / 100 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (seed >> 9) as f32 / (1u32 << 23) as f32 * 2.0 - 1.0;
            low += (noise - low) * 0.35;
            let env = (-(i as f32) / (rate as f32 * 0.008)).exp();
            let v = (low * env * gain * 32_000.0) as i32;
            let at = start + i;
            if at < out.len() {
                out[at] = (out[at] as i32 + v).clamp(-32_000, 32_000) as i16;
            }
        }
    }
    out
}

fn draw_glyph(s: &mut Surface, m: &M, r: Rect, which: usize, ink: u32) {
    let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
    let t = m.f(1.5);
    match which {
        B_CLOSE => {
            let a = m.f(5.0);
            s.line(cx as f32 - a, cy as f32 - a, cx as f32 + a, cy as f32 + a, t, ink);
            s.line(cx as f32 - a, cy as f32 + a, cx as f32 + a, cy as f32 - a, t, ink);
        }
        B_SCREEN => {
            let g = Rect::new(cx - m.p(11.0), cy - m.p(8.0), m.p(22.0), m.p(16.0));
            s.rounded_border(g, m.f(2.5), t, ink);
        }
        B_WINDOW => {
            let g = Rect::new(cx - m.p(10.0), cy - m.p(7.0), m.p(20.0), m.p(14.0));
            s.rounded_border(g, m.f(2.5), t, ink);
            s.fill(Rect::new(g.x, g.y, g.w, m.p(4.0)), ink);
        }
        _ => {
            let g = Rect::new(cx - m.p(11.0), cy - m.p(8.0), m.p(22.0), m.p(16.0));
            let dash = m.p(3.0);
            let w = m.p(1.5).max(1);
            let mut x = g.x;
            while x < g.right() {
                s.fill(Rect::new(x, g.y, dash.min(g.right() - x), w), ink);
                s.fill(Rect::new(x, g.bottom() - w, dash.min(g.right() - x), w), ink);
                x += 2 * dash;
            }
            let mut y = g.y;
            while y < g.bottom() {
                s.fill(Rect::new(g.x, y, w, dash.min(g.bottom() - y)), ink);
                s.fill(Rect::new(g.right() - w, y, w, dash.min(g.bottom() - y)), ink);
                y += 2 * dash;
            }
        }
    }
}

impl Desktop {
    pub(super) fn shot_code(&mut self, c: u8) -> bool {
        use crate::input::*;
        let (pick, clip, panel) = match c {
            KEY_SHOT_SCREEN => (Pick::Screen, false, false),
            KEY_SHOT_AREA => (Pick::Area, false, false),
            KEY_SHOT_PANEL => (Pick::Area, false, true),
            KEY_SHOT_SCREEN_CLIP => (Pick::Screen, true, false),
            KEY_SHOT_AREA_CLIP => (Pick::Area, true, false),
            KEY_SHOT_PANEL_CLIP => (Pick::Area, true, true),
            _ => {
                if self.shot.is_some() {
                    self.end_shot();
                }
                return false;
            }
        };
        if self.user.is_none() {
            return true;
        }
        self.end_shot();
        self.close_menu();
        self.close_spotlight();
        self.close_launchpad();
        if pick == Pick::Screen && !panel {
            let r = Rect::new(0, 0, self.screen.w, self.screen.h);
            self.capture(r, None, clip);
            return true;
        }
        let at = (self.mx as i32, self.my as i32);
        self.shot = Some(Shot { pick, clip, panel, origin: None, sel: None, hover: None, at, drawn: Rect::default(), bar: None });
        if panel {
            self.build_bar();
        }
        crate::println!("desktop: screenshot {} mode", if panel { "toolbar" } else { "selection" });
        self.shot_moved(at.0, at.1);
        true
    }

    fn build_bar(&mut self) {
        let m = self.m;
        let Some(sh) = &mut self.shot else { return };
        let bh = m.p(48.0);
        let icon = m.p(40.0);
        let gap = m.p(6.0);
        let pad = m.p(8.0);
        let opts = font::measure(Face::Regular, m.font, "Options") + m.p(26.0);
        let cap = font::measure(Face::Bold, m.font, "Capture") + m.p(26.0);
        let w = pad + icon + gap * 3 + icon * 3 + gap * 3 + opts + gap + cap + pad;
        let dock_top = self.dock.y.min(self.screen.h);
        let rect = Rect::new((self.screen.w - w) / 2, dock_top - bh - m.p(18.0), w, bh);
        let by = (bh - m.p(32.0)) / 2;
        let bht = m.p(32.0);
        let mut x = pad;
        let mut buttons = Vec::new();
        buttons.push(Rect::new(x, by, icon, bht));
        x += icon + gap * 3;
        for _ in 0..3 {
            buttons.push(Rect::new(x, by, icon, bht));
            x += icon + gap;
        }
        x += gap * 2;
        buttons.push(Rect::new(x, by, opts, bht));
        x += opts + gap;
        buttons.push(Rect::new(x, by, cap, bht));
        sh.bar = Some(Bar { rect, surface: Surface::new(w, bh, 0), buttons, hover: None });
        self.paint_bar();
    }

    fn paint_bar(&mut self) {
        let m = self.m;
        let accent = theme::accent();
        let Some(sh) = &mut self.shot else { return };
        let pick = sh.pick;
        let Some(bar) = &mut sh.bar else { return };
        let (w, h) = (bar.surface.w, bar.surface.h);
        let s = &mut bar.surface;
        s.px.fill(0);
        let all = Rect::new(0, 0, w, h);
        s.rounded(all, m.f(12.0), rgba(36, 36, 38, 236));
        s.rounded_border(all, m.f(12.0), 1.0, rgba(255, 255, 255, 40));
        let ink = rgb(235, 235, 240);
        for (i, r) in bar.buttons.iter().enumerate() {
            let on = matches!((i, pick), (B_SCREEN, Pick::Screen) | (B_WINDOW, Pick::Window) | (B_AREA, Pick::Area));
            if on {
                s.rounded(*r, m.f(7.0), rgba(255, 255, 255, 52));
            } else if bar.hover == Some(i) {
                s.rounded(*r, m.f(7.0), rgba(255, 255, 255, 26));
            }
            match i {
                B_OPTIONS => {
                    let base = r.y + r.h / 2 + (m.font * 0.36) as i32;
                    font::draw(s, (r.x + m.p(10.0)) as f32, base, Face::Regular, m.font, "Options", ink, all);
                    let (cx, cy) = ((r.right() - m.p(10.0)) as f32, (r.y + r.h / 2) as f32);
                    let a = m.f(3.0);
                    s.line(cx - a, cy - a / 2.0, cx, cy + a / 2.0, m.f(1.4), ink);
                    s.line(cx, cy + a / 2.0, cx + a, cy - a / 2.0, m.f(1.4), ink);
                }
                B_CAPTURE => {
                    s.rounded(*r, m.f(7.0), if bar.hover == Some(i) { theme::accent_hover() } else { accent });
                    let tw = font::measure(Face::Bold, m.font, "Capture");
                    let base = r.y + r.h / 2 + (m.font * 0.36) as i32;
                    font::draw(s, (r.x + (r.w - tw) / 2) as f32, base, Face::Bold, m.font, "Capture", rgb(255, 255, 255), all);
                }
                _ => draw_glyph(s, &m, *r, i, ink),
            }
        }
        let sep_x = bar.buttons[B_CLOSE].right() + m.p(9.0);
        s.blend_fill(Rect::new(sep_x, m.p(12.0), 1, h - m.p(24.0)), rgba(255, 255, 255, 50));
        let r = bar.rect;
        self.add_damage(r);
    }

    pub(super) fn end_shot(&mut self) {
        if let Some(sh) = self.shot.take() {
            self.add_damage(sh.drawn);
            if let Some(b) = sh.bar {
                self.add_damage(b.rect);
            }
            self.cursor = CursorKind::Arrow;
            self.update_cursor();
        }
    }

    pub(super) fn shot_key(&mut self, k: Key) {
        let Some(sh) = &mut self.shot else { return };
        match k {
            Key::Esc => {
                crate::println!("desktop: screenshot cancelled");
                self.end_shot();
            }
            Key::Char(' ') if sh.origin.is_none() && sh.pick != Pick::Screen => {
                sh.pick = if sh.pick == Pick::Area { Pick::Window } else { Pick::Area };
                sh.sel = None;
                let at = sh.at;
                crate::println!("desktop: screenshot picks a {}", if sh.pick == Pick::Window { "window" } else { "selection" });
                self.paint_bar();
                self.shot_moved(at.0, at.1);
            }
            Key::Enter if sh.panel => self.shot_capture_now(),
            _ => {}
        }
    }

    fn shot_capture_now(&mut self) {
        let Some(sh) = &self.shot else { return };
        let clip = sh.clip || self.shot_dir == 2;
        match (sh.pick, sh.sel, sh.hover) {
            (Pick::Screen, _, _) => {
                self.end_shot();
                self.capture(Rect::new(0, 0, self.screen.w, self.screen.h), None, clip);
            }
            (Pick::Area, Some(r), _) => {
                self.end_shot();
                self.capture(r, None, clip);
            }
            (Pick::Window, _, Some((id, _))) => {
                let bare = client::mods() & 4 != 0;
                self.end_shot();
                self.capture(Rect::default(), Some((id, !bare)), clip);
            }
            _ => {}
        }
    }

    pub(super) fn shot_mouse(&mut self, e: Mouse) {
        let (x, y) = (e.x, e.y);
        if e.dx != 0 || e.dy != 0 {
            self.mx = x as f32;
            self.my = y as f32;
            self.shot_moved(x, y);
        }
        let changed = e.buttons ^ self.buttons;
        self.buttons = e.buttons;
        if changed & 1 == 0 {
            return;
        }
        let Some(sh) = &mut self.shot else { return };
        let on_bar = sh.bar.as_ref().and_then(|b| b.buttons.iter().position(|r| r.offset(b.rect.x, b.rect.y).contains(x, y)).map(|i| (i, b.rect)).or_else(|| b.rect.contains(x, y).then_some((usize::MAX, b.rect))));
        if e.buttons & 1 != 0 {
            match on_bar {
                Some((B_CLOSE, _)) => self.end_shot(),
                Some((B_SCREEN, _)) => self.set_pick(Pick::Screen),
                Some((B_WINDOW, _)) => self.set_pick(Pick::Window),
                Some((B_AREA, _)) => self.set_pick(Pick::Area),
                Some((B_OPTIONS, r)) => {
                    let b = self.shot.as_ref().and_then(|s| s.bar.as_ref()).map(|b| b.buttons[B_OPTIONS].offset(r.x, r.y)).unwrap_or(r);
                    let items = self.shot_options();
                    self.open_popup(items, b.x, b.y - 1);
                    if let Some(menu) = &mut self.menu {
                        let h = menu.rect.h;
                        let old = menu.rect;
                        menu.rect.y = (b.y - h - self.m.p(6.0)).max(self.m.menu_h);
                        self.add_damage(old.grow(self.m.p(22.0)));
                        self.redraw_menu();
                    }
                }
                Some((B_CAPTURE, _)) => self.shot_capture_now(),
                Some(_) => {}
                None => match sh.pick {
                    Pick::Area => {
                        sh.origin = Some((x, y));
                        sh.sel = None;
                    }
                    _ => self.shot_capture_now(),
                },
            }
            return;
        }
        if let Some(o) = sh.origin.take() {
            let r = span(o, (x, y)).intersect(&Rect::new(0, 0, self.screen.w, self.screen.h));
            if r.w < 3 || r.h < 3 {
                sh.sel = None;
                self.shot_moved(x, y);
                return;
            }
            sh.sel = Some(r);
            if !sh.panel {
                self.shot_capture_now();
            }
        }
    }

    fn set_pick(&mut self, pick: Pick) {
        if let Some(sh) = &mut self.shot {
            sh.pick = pick;
            sh.sel = if pick == Pick::Area { sh.sel } else { None };
            let at = sh.at;
            self.paint_bar();
            self.shot_moved(at.0, at.1);
        }
    }

    fn shot_options(&self) -> Vec<Item> {
        let mut v = vec![item("Save to", "", super::Cmd::Nothing, false)];
        for (i, name) in ["Desktop", "Documents", "Clipboard"].iter().enumerate() {
            let mut it = item(name, "", super::Cmd::ShotSave(i as u8), true);
            it.check = self.shot_dir == i as u8;
            v.push(it);
        }
        v.push(sep());
        v
    }

    fn shot_moved(&mut self, x: i32, y: i32) {
        let m = self.m;
        let hover_win = self.windows.iter().rev().find(|w| !w.hidden() && w.frame.contains(x, y)).map(|w| (w.id, w.frame));
        let Some(sh) = &mut self.shot else { return };
        sh.at = (x, y);
        if let Some(o) = sh.origin {
            sh.sel = Some(span(o, (x, y)));
        }
        sh.hover = if sh.pick == Pick::Window { hover_win } else { None };
        let mut over_bar = None;
        if let Some(b) = &sh.bar {
            over_bar = b.buttons.iter().position(|r| r.offset(b.rect.x, b.rect.y).contains(x, y));
        }
        let bar_changed = sh.bar.as_ref().is_some_and(|b| b.hover != over_bar);
        if let Some(b) = &mut sh.bar {
            b.hover = over_bar;
        }
        let want = if sh.pick == Pick::Area && sh.bar.as_ref().is_none_or(|b| !b.rect.contains(x, y)) { CursorKind::Cross } else { CursorKind::Arrow };
        let mut area = Rect::default();
        if let Some(r) = sh.sel {
            area = area.union(&r.grow(2));
        }
        if let Some((_, f)) = sh.hover {
            area = area.union(&f);
        }
        if sh.pick == Pick::Area {
            let l = Rect::new(x + m.p(12.0), y + m.p(10.0), m.p(140.0), m.p(20.0));
            area = area.union(&l);
        }
        let old = core::mem::replace(&mut sh.drawn, area);
        self.add_damage(old);
        self.add_damage(area);
        if bar_changed {
            self.paint_bar();
        }
        if self.cursor != want {
            self.cursor = want;
            self.update_cursor();
        }
    }

    pub(super) fn draw_shot(&self, s: &mut Surface, clip: Rect) {
        if let Some(sh) = &self.shot {
            let m = &self.m;
            if let Some((_, f)) = sh.hover {
                s.rounded_in(f, m.f(10.0), rgba(90, 150, 255, 80), clip);
            }
            if let Some(r) = sh.sel {
                s.blend_fill(r.intersect(&clip), rgba(120, 120, 128, 70));
                s.rounded_border_in(r, 0.0, 1.0, rgba(255, 255, 255, 200), clip);
            }
            if sh.pick == Pick::Area && sh.bar.as_ref().is_none_or(|b| !b.rect.contains(sh.at.0, sh.at.1)) {
                let text = match sh.sel {
                    Some(r) => format!("{} × {}", r.w, r.h),
                    None => format!("{}, {}", sh.at.0, sh.at.1),
                };
                let l = label(m, &text);
                s.blit(&l, sh.at.0 + m.p(12.0), sh.at.1 + m.p(10.0), clip);
            }
            if let Some(b) = &sh.bar {
                s.blit(&b.surface, b.rect.x, b.rect.y, clip);
            }
        }
        if let Some(t) = &self.thumb {
            let r = t.drawn;
            if !r.intersect(&clip).is_empty() {
                s.rounded_in(r.grow(1), self.m.f(7.0), rgba(0, 0, 0, 60), clip);
                s.blit(&t.surface, r.x, r.y, clip);
            }
        }
    }

    fn grab(&mut self) -> Surface {
        let full = Rect::new(0, 0, self.screen.w, self.screen.h);
        let mut s = Surface::new(full.w, full.h, rgb(0, 0, 0));
        let shot = self.shot.take();
        let thumb = self.thumb.take();
        let tile = self.tile.take();
        self.compose(&mut s, full, &[]);
        self.shot = shot;
        self.thumb = thumb;
        self.tile = tile;
        s
    }

    fn window_image(&self, id: u32, shadow: bool) -> Option<Surface> {
        let w = self.windows.iter().find(|w| w.id == id)?;
        let f = w.frame;
        let sh = &self.shadow_active;
        let outer = if shadow { sh.bounds(f).union(&f) } else { f };
        let mut s = Surface::new(outer.w, outer.h, 0);
        let local = f.offset(-outer.x, -outer.y);
        let all = Rect::new(0, 0, outer.w, outer.h);
        if shadow {
            sh.draw(&mut s, local, all, self.corners.size, w.opaque());
        }
        self.corners.blit(&mut s, &w.surface, local, all, w.opaque());
        Some(s)
    }

    fn capture(&mut self, r: Rect, window: Option<(u32, bool)>, clip: bool) {
        let Some(user) = self.user else { return };
        let (img, alpha) = match window {
            Some((id, shadow)) => match self.window_image(id, shadow) {
                Some(s) => (s, true),
                None => return,
            },
            None => {
                let full = self.grab();
                let r = r.intersect(&full.bounds());
                if r.is_empty() {
                    return;
                }
                let mut s = Surface::new(r.w, r.h, 0);
                s.blit(&full, -r.x, -r.y, Rect::new(0, 0, r.w, r.h));
                (s, false)
            }
        };
        let home = user.home.trim_end_matches('/');
        let c = bramble_draw::date::civil(prefs::local(clock::now()));
        let name = format!("Screenshot {:04}-{:02}-{:02} at {:02}.{:02}.{:02}.png", c.year, c.month, c.day, c.hour, c.minute, c.second);
        let to_clip = clip || self.shot_dir == 2;
        let (dir, file) = if to_clip {
            (format!("{home}/.Clipboard"), String::from("Screenshot.png"))
        } else if self.shot_dir == 1 {
            (format!("{home}/Documents"), name)
        } else {
            (format!("{home}/Desktop"), name)
        };
        let path = format!("{dir}/{file}");
        let ready = Arc::new(AtomicBool::new(false));
        let done = ready.clone();
        let (w, h) = (img.w as u32, img.h as u32);
        let quiet = crate::sound::settings().muted;
        let (uid, gid) = (user.uid, user.gid);
        let px = img.px.clone();
        let thumb_src = if to_clip { None } else { Some(img) };
        let target = path.clone();
        let spawned = std::thread::Builder::new().name(String::from("screenshot")).spawn(move || {
            if !quiet {
                let _ = bramble_gui::sound::play(44_100, 1, &shutter());
            }
            let data = png::encode(w, h, &px, alpha);
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::os::unix::fs::lchown(&dir, Some(uid), Some(gid));
            let tmp = format!("{dir}/.{file}.part");
            let r = std::fs::write(&tmp, &data).and_then(|_| std::fs::rename(&tmp, &target));
            match r {
                Ok(()) => {
                    let _ = std::os::unix::fs::lchown(&target, Some(uid), Some(gid));
                    crate::println!("desktop: screenshot saved to {target} ({} bytes, {w}x{h})", data.len());
                }
                Err(e) => crate::println!("desktop: could not save the screenshot to {target}: {e}"),
            }
            done.store(true, Ordering::Release);
        });
        let thumb_src = match (spawned, thumb_src) {
            (Ok(_), t) => t,
            (Err(e), _) => {
                crate::println!("desktop: screenshot thread failed: {e}");
                return;
            }
        };
        if to_clip {
            crate::println!("desktop: screenshot copied to the clipboard ({w}x{h})");
            return;
        }
        let Some(src) = thumb_src else { return };
        self.show_thumb(path, &src, ready);
    }

    fn show_thumb(&mut self, path: String, src: &Surface, ready: Arc<AtomicBool>) {
        let m = self.m;
        let max_w = m.p(150.0) as f32;
        let max_h = m.p(100.0) as f32;
        let k = (max_w / src.w as f32).min(max_h / src.h as f32).min(1.0);
        let (tw, th) = (((src.w as f32 * k) as i32).max(8), ((src.h as f32 * k) as i32).max(8));
        let border = m.p(3.0).max(2);
        let mut s = Surface::new(tw + 2 * border, th + 2 * border, 0);
        let all = Rect::new(0, 0, s.w, s.h);
        s.rounded(all, m.f(6.0), rgb(255, 255, 255));
        let inner = Rect::new(border, border, tw, th);
        for y in 0..th {
            let sy = ((y as f32 + 0.5) / k) as i32;
            for x in 0..tw {
                let sx = ((x as f32 + 0.5) / k) as i32;
                let p = src.px[(sy.min(src.h - 1) * src.w + sx.min(src.w - 1)) as usize];
                let at = ((inner.y + y) * s.w + inner.x + x) as usize;
                s.px[at] = blend(s.px[at], p);
            }
        }
        let margin = m.p(16.0);
        let home = Rect::new(self.screen.w - s.w - margin, self.screen.h - s.h - margin, s.w, s.h);
        if let Some(old) = self.thumb.take() {
            self.add_damage(old.drawn.grow(2));
        }
        let now = timer::now();
        self.thumb = Some(Thumb { path, surface: s, home, start: now, leaving: None, press: None, dx: 0, ready, open_when_ready: false, drawn: Rect::default() });
        self.tick_thumb(now);
    }

    pub(super) fn thumb_deadline(&self, now: u64) -> Option<u64> {
        let t = self.thumb.as_ref()?;
        if t.leaving.is_some() || now < t.start + timer::us_to_ticks(SLIDE_US) || t.open_when_ready {
            return Some(now);
        }
        if t.press.is_some() {
            return None;
        }
        Some(t.start + timer::us_to_ticks(SHOW_US))
    }

    pub(super) fn tick_thumb(&mut self, now: u64) {
        let screen_w = self.screen.w;
        let Some(t) = &mut self.thumb else { return };
        if t.open_when_ready && t.ready.load(Ordering::Acquire) {
            let path = t.path.clone();
            let r = t.drawn.grow(2);
            self.thumb = None;
            self.add_damage(r);
            let name = path.rsplit('/').next().unwrap_or("").to_string();
            self.open_file(&path, files::kind_of(&name));
            return;
        }
        if t.leaving.is_none() && t.press.is_none() && now >= t.start + timer::us_to_ticks(SHOW_US) {
            t.leaving = Some(now);
        }
        let off = screen_w - t.home.x + 2;
        let x = if let Some(l) = t.leaving {
            let p = (now.saturating_sub(l)) as f32 / timer::us_to_ticks(SLIDE_US) as f32;
            if p >= 1.0 {
                let r = t.drawn.grow(2);
                self.thumb = None;
                self.add_damage(r);
                return;
            }
            t.home.x + t.dx + ((off - t.dx) as f32 * ease(p)) as i32
        } else if t.press.is_some() {
            t.home.x + t.dx
        } else {
            let p = (now.saturating_sub(t.start)) as f32 / timer::us_to_ticks(SLIDE_US) as f32;
            t.home.x + (off as f32 * (1.0 - ease(p))) as i32
        };
        let r = Rect::new(x, t.home.y, t.home.w, t.home.h);
        if r != t.drawn {
            let old = core::mem::replace(&mut t.drawn, r);
            self.add_damage(old.grow(2));
            self.add_damage(r.grow(2));
        }
    }

    pub(super) fn thumb_mouse(&mut self, e: Mouse) -> bool {
        let (x, y) = (e.x, e.y);
        let down = e.buttons & 1 != 0 && self.buttons & 1 == 0;
        let up = e.buttons & 1 == 0 && self.buttons & 1 != 0;
        let Some(t) = &mut self.thumb else { return false };
        if t.leaving.is_some() || !matches!(self.mode, Mode::Desktop) {
            return false;
        }
        if t.press.is_none() {
            if !(down && t.drawn.contains(x, y)) {
                return false;
            }
            t.press = Some((x, false));
            self.buttons = e.buttons;
            return true;
        }
        let Some((x0, moved)) = t.press else { return false };
        self.mx = x as f32;
        self.my = y as f32;
        let moved = moved || (x - x0).abs() > self.m.p(4.0);
        t.press = Some((x0, moved));
        t.dx = (x - x0).max(0);
        if up {
            self.buttons = e.buttons;
            t.press = None;
            if !moved {
                t.open_when_ready = true;
                crate::println!("desktop: screenshot thumbnail opens {}", t.path);
            } else if t.dx > self.m.p(30.0) {
                t.leaving = Some(timer::now());
                crate::println!("desktop: screenshot thumbnail dismissed");
            } else {
                t.dx = 0;
                t.start = timer::now().saturating_sub(timer::us_to_ticks(SLIDE_US));
            }
        }
        self.tick_thumb(timer::now());
        true
    }

    pub(super) fn ensure_cross(&mut self) {
        let s = self.m.s;
        if self.cross.as_ref().is_none_or(|c| c.0 != s.to_bits()) {
            self.cross = Some((s.to_bits(), cross(s)));
        }
    }
}
