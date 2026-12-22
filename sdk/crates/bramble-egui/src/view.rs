//! One window: its input as egui wants it, and its picture.

use bramble_gui::window::{self, ALT, CMD, CTRL, Event as Ev, Key as K, Pointer, SHIFT, Window};
use egui::epaint::ClippedShape;
use egui::{Color32, CursorIcon, Event, FullOutput, Key, Modifiers, MouseWheelUnit, OutputCommand, PointerButton, Pos2, RawInput, Rect, TextureId, Theme, TouchPhase, Vec2, ViewportCommand, ViewportEvent, ViewportInfo, pos2, vec2};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::damage;
use crate::raster::{Area, Raster, Stats};

/// What a frame cost; `BRAMBLE_EGUI_STATS=1` prints them.
#[derive(Default, Clone, Copy, Debug)]
pub struct Cost {
    /// Taking in new pictures.
    pub load: Duration,
    pub loaded: usize,
    pub compare: Duration,
    pub mesh: Duration,
    pub draw: Duration,
    pub show: Duration,
    pub pixels: i64,
    pub draws: usize,
}

pub struct View {
    pub window: Window,
    raster: Raster,
    last: Vec<ClippedShape>,
    last_ppp: f32,
    last_back: u32,
    events: Vec<Event>,
    dropped: Vec<egui::DroppedFileHandle>,
    pub scale: f32,
    pub focused: bool,
    pub shown: bool,
    close: bool,
    theme: Option<Theme>,
    title: String,
    maximized: bool,
    full: bool,
    /// Frames still to make before keys are handed over, and when the last mouse button went up.
    settle: (u8, Option<Instant>),
    all: bool,
    pub clipboard_shortcuts: bool,
}

#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

pub fn modifiers(m: u32) -> Modifiers {
    // Bramble's keyboards have a Command key where these programs, built as for Linux, look
    // for Ctrl. Either key works, as one: nothing tells them apart.
    let command = m & (CTRL | CMD) != 0;
    Modifiers { alt: m & ALT != 0, ctrl: command, shift: m & SHIFT != 0, mac_cmd: false, command }
}

fn key_of(c: char) -> Option<Key> {
    if c == ' ' {
        return Some(Key::Space);
    }
    let mut buf = [0u8; 4];
    Key::from_name(c.to_ascii_uppercase().encode_utf8(&mut buf))
}

fn named(k: K) -> Option<Key> {
    Some(match k {
        K::Char(c) => return key_of(c),
        K::Enter => Key::Enter,
        K::Back => Key::Backspace,
        K::Tab => Key::Tab,
        K::Esc => Key::Escape,
        K::Left => Key::ArrowLeft,
        K::Right => Key::ArrowRight,
        K::Up => Key::ArrowUp,
        K::Down => Key::ArrowDown,
        K::Home => Key::Home,
        K::End => Key::End,
        K::PageUp => Key::PageUp,
        K::PageDown => Key::PageDown,
        K::Delete => Key::Delete,
        K::F(n) => return Key::from_name(&format!("F{n}")),
    })
}

/// A key as the events egui gets for it. Bramble reports a key once, when it goes down, so the
/// release follows at once: no program can wait for one that never comes.
pub fn key_events(key: K, mods: u32, shortcuts: bool, paste: impl FnOnce() -> String, out: &mut Vec<Event>) {
    let m = modifiers(mods);
    if shortcuts && m.command && !m.alt {
        let done = match key {
            K::Char('c' | 'C') if !m.shift => Some(Event::Copy),
            K::Char('x' | 'X') if !m.shift => Some(Event::Cut),
            // Also with no text: the program may have a picture of its own to paste.
            K::Char('v' | 'V') if !m.shift => Some(Event::Paste(paste().replace("\r\n", "\n"))),
            _ => None,
        };
        if let Some(e) = done {
            out.push(e);
            return;
        }
    }
    let known = named(key);
    let press = |pressed| known.map(|key| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: m });
    out.extend(press(true));
    if let K::Char(c) = key
        && !m.command
        && !c.is_control()
    {
        out.push(Event::Text(c.to_string()));
    }
    out.extend(press(false));
}

fn button(b: u8) -> PointerButton {
    match b {
        window::RIGHT => PointerButton::Secondary,
        3 => PointerButton::Middle,
        _ => PointerButton::Primary,
    }
}

fn pointer(c: CursorIcon) -> Pointer {
    match c {
        CursorIcon::Text | CursorIcon::VerticalText => Pointer::Text,
        CursorIcon::PointingHand | CursorIcon::Grab | CursorIcon::Grabbing => Pointer::Hand,
        CursorIcon::ResizeHorizontal | CursorIcon::ResizeColumn | CursorIcon::ResizeEast | CursorIcon::ResizeWest => Pointer::LeftRight,
        CursorIcon::ResizeVertical | CursorIcon::ResizeRow | CursorIcon::ResizeNorth | CursorIcon::ResizeSouth => Pointer::UpDown,
        CursorIcon::ResizeNwSe | CursorIcon::ResizeNorthWest | CursorIcon::ResizeSouthEast => Pointer::Falling,
        CursorIcon::ResizeNeSw | CursorIcon::ResizeNorthEast | CursorIcon::ResizeSouthWest => Pointer::Rising,
        _ => Pointer::Arrow,
    }
}

/// How many keys a program takes in one frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Keys {
    /// All of them: a text field has the focus, or the program reads every key itself.
    All,
    /// One, with its repeats: a key may give the focus to something else, which has it from the
    /// next frame on, and the keys after it are meant for that.
    One,
}

/// Whether what follows this key may be meant for something else than the key itself.
fn moves_on(e: &Event) -> bool {
    match e {
        Event::Copy | Event::Cut | Event::Paste(_) => true,
        Event::Key { key, pressed: true, modifiers, .. } => modifiers.command || modifiers.alt || matches!(key, Key::Tab | Key::Enter | Key::Escape) || *key >= Key::F1,
        _ => false,
    }
}

/// What the next frame is told: all that has come up to where a program could miss something.
///
/// Programs ask once a frame whether a button went down, so of a double click that came while a
/// slow frame was made they would see a single one; and the first letter typed into a cell opens
/// the field that is to get the others. The rest stays for the frame after, which follows at once.
fn batch(events: &mut Vec<Event>, keys: Keys) -> Vec<Event> {
    let (mut button, mut last): (bool, Option<&Event>) = (false, None);
    let mut let_go = false;
    let (mut down, mut at) = (None, None);
    let mut end = events.len();
    for (i, e) in events.iter().enumerate() {
        let new = match e {
            Event::PointerButton { pressed: true, pos, .. } => {
                (down, at) = (Some(*pos), Some(*pos));
                core::mem::replace(&mut button, true) || last.is_some()
            }
            // What a click does happens as the button goes up, and the field it opens is there one
            // frame later.
            // A stroke that began in this frame ends in the next, or its end would never be seen.
            Event::PointerButton { pressed: false, .. } => {
                let_go = true;
                matches!((down, at), (Some(a), Some(b)) if Pos2::distance(a, b) > 2.0)
            }
            Event::PointerMoved(p) => {
                at = Some(*p);
                false
            }
            Event::Key { pressed: true, .. } | Event::Copy | Event::Cut | Event::Paste(_) => {
                let new = button || let_go || last.is_some_and(|l| l != e && (keys == Keys::One || moves_on(l)));
                last = Some(e);
                new
            }
            _ => false,
        };
        if new {
            // The move to where a press is belongs to it.
            end = if i > 0 && matches!((&events[i - 1], e), (Event::PointerMoved(_), Event::PointerButton { pressed: true, .. })) { i - 1 } else { i };
            break;
        }
    }
    let rest = events.split_off(end);
    core::mem::replace(events, rest)
}

/// As `batch`, but keys typed right after a click wait two frames: the field a click opens asks for
/// the focus in the frame after it, and letters handed over before that would go nowhere.
fn settled(events: &mut Vec<Event>, settle: &mut (u8, Option<Instant>), now: Instant, keys: Keys) -> Vec<Event> {
    let (left, up) = *settle;
    settle.0 = left.saturating_sub(1);
    let key = matches!(events.first(), Some(Event::Key { .. } | Event::Text(_) | Event::Copy | Event::Cut | Event::Paste(_)));
    if left > 0 && key && up.is_some_and(|t| now.duration_since(t) < Duration::from_secs(1)) {
        return Vec::new();
    }
    let out = batch(events, keys);
    if out.iter().any(|e| matches!(e, Event::PointerButton { pressed: false, .. })) {
        *settle = (2, Some(now));
    }
    out
}

impl View {
    /// `size` is in points; the desktop fits it to the screen and answers with a `Resize`.
    pub fn open(title: &str, size: Vec2) -> Result<View, i64> {
        let mut window = Window::open(title, size.x.round() as i32, size.y.round() as i32)?;
        window.set_direct();
        window.accept_drops();
        Ok(View {
            window,
            raster: Raster::default(),
            last: Vec::new(),
            last_ppp: 0.0,
            last_back: 0,
            events: Vec::new(),
            dropped: Vec::new(),
            scale: 1.0,
            focused: true,
            shown: true,
            close: false,
            theme: None,
            title: title.to_owned(),
            maximized: false,
            full: false,
            settle: (0, None),
            all: true,
            clipboard_shortcuts: true,
        })
    }

    pub fn id(&self) -> u32 {
        self.window.id
    }

    /// Reads light or dark and the accent off the desktop. True when it changed.
    pub fn sync_theme(&mut self) -> bool {
        bramble_gui::ui::sync_appearance();
        let now = Some(if bramble_gui::ui::dark() { Theme::Dark } else { Theme::Light });
        let changed = self.theme != now;
        self.theme = now;
        changed
    }

    /// Takes one event of this window. `zoom` is egui's own zoom factor.
    pub fn event(&mut self, e: Ev, zoom: f32) {
        self.window.apply(&e);
        let ppp = self.scale * zoom;
        let at = |x: i32, y: i32| pos2(x as f32 / ppp, y as f32 / ppp);
        match e {
            Ev::Resize { scale, .. } => {
                self.scale = scale;
                self.all = true;
            }
            Ev::Close => self.close = true,
            Ev::Move { x: -1, y: -1, held: false } => self.events.push(Event::PointerGone),
            Ev::Move { x, y, .. } => {
                // Only the last of a row of moves matters.
                if let Some(Event::PointerMoved(p)) = self.events.last_mut() {
                    *p = at(x, y);
                } else {
                    self.events.push(Event::PointerMoved(at(x, y)));
                }
            }
            Ev::Down { x, y, button: b, mods, .. } => {
                self.events.push(Event::PointerMoved(at(x, y)));
                self.events.push(Event::PointerButton { pos: at(x, y), button: button(b), pressed: true, modifiers: modifiers(mods) });
            }
            Ev::Up { x, y, button: b, mods } => {
                self.events.push(Event::PointerMoved(at(x, y)));
                self.events.push(Event::PointerButton { pos: at(x, y), button: button(b), pressed: false, modifiers: modifiers(mods) });
            }
            Ev::Wheel { x, y, dy } => {
                self.events.push(Event::PointerMoved(at(x, y)));
                self.events.push(Event::MouseWheel {
                    unit: MouseWheelUnit::Line,
                    delta: vec2(0.0, -dy as f32),
                    phase: TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: modifiers(window::wheel_mods()),
                });
            }
            Ev::Key { key, mods } => key_events(key, mods, self.clipboard_shortcuts, window::clipboard, &mut self.events),
            Ev::Focus(on) => {
                // The desktop says the same focus again when its look has changed: no news for the program.
                if self.focused != on {
                    self.focused = on;
                    self.events.push(Event::WindowFocused(on));
                }
                if self.sync_theme() {
                    self.all = true;
                }
            }
            Ev::Shown(on) => self.shown = on,
            Ev::Drop { x, y, count } => {
                self.events.push(Event::PointerMoved(at(x, y)));
                for _ in 0..count {
                    let Some(path) = window::opened() else { break };
                    self.dropped.push(Arc::new(Dropped(PathBuf::from(path))));
                }
            }
            // Files opened with this program while it runs come in as if dropped on the window.
            Ev::Open => {
                while let Some(path) = window::opened() {
                    self.push_file(PathBuf::from(path));
                }
            }
            Ev::Menu(_) => {}
        }
    }

    pub fn push(&mut self, e: Event) {
        self.events.push(e);
    }

    fn push_file(&mut self, path: PathBuf) {
        self.dropped.push(Arc::new(Dropped(path)));
    }

    pub fn has_input(&self) -> bool {
        !self.events.is_empty() || !self.dropped.is_empty() || self.close || self.all
    }

    pub fn take_input(&mut self, zoom: f32, keys: Keys) -> RawInput {
        if self.theme.is_none() {
            self.sync_theme();
        }
        let ppp = self.scale * zoom;
        let (w, h) = self.window.size();
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32) / ppp);
        let mut info = ViewportInfo::default();
        info.title = Some(self.title.clone());
        info.native_pixels_per_point = Some(self.scale);
        info.inner_rect = Some(rect);
        info.outer_rect = Some(rect);
        info.minimized = Some(!self.shown);
        info.occluded = Some(!self.shown);
        info.maximized = Some(self.maximized);
        info.fullscreen = Some(self.full);
        info.focused = Some(self.focused);
        if core::mem::take(&mut self.close) {
            info.events.push(ViewportEvent::Close);
        }
        let mut raw = RawInput::default();
        raw.viewports.insert(egui::ViewportId::ROOT, info);
        raw.screen_rect = Some(rect);
        raw.max_texture_side = Some(8192);
        raw.events = settled(&mut self.events, &mut self.settle, Instant::now(), keys);
        raw.dropped_files = core::mem::take(&mut self.dropped);
        raw.focused = self.focused;
        raw.system_theme = self.theme;
        raw
    }

    /// Carries out what egui asked of the system. True when the window is to close.
    pub fn commands(&mut self, commands: &[ViewportCommand], zoom: f32) -> bool {
        let mut close = false;
        for c in commands {
            match c {
                ViewportCommand::Close => {
                    self.close = true;
                    close = true;
                }
                ViewportCommand::Title(t) => self.set_title(t),
                ViewportCommand::InnerSize(s) => {
                    let k = self.scale * zoom;
                    self.window.request_size((s.x * k).round() as i32, (s.y * k).round() as i32);
                }
                ViewportCommand::StartDrag => self.window.begin_move(),
                ViewportCommand::Maximized(on) => {
                    if *on != self.maximized {
                        self.window.zoom();
                        self.maximized = *on;
                    }
                }
                ViewportCommand::Fullscreen(on) => self.set_full(*on),
                ViewportCommand::RequestCopy => self.events.push(Event::Copy),
                ViewportCommand::RequestCut => self.events.push(Event::Cut),
                ViewportCommand::RequestPaste => {
                    let text = window::clipboard();
                    if !text.is_empty() {
                        self.events.push(Event::Paste(text));
                    }
                }
                _ => {}
            }
        }
        close
    }

    pub fn set_full(&mut self, on: bool) {
        if on == self.full {
            return;
        }
        self.full = on;
        self.window.set_style(if on { window::FULL } else { 0 });
        if on != self.maximized {
            self.window.zoom();
        }
    }

    pub fn set_title(&mut self, t: &str) {
        if t != self.title {
            self.window.set_title(t);
            self.title = t.to_owned();
        }
    }

    /// Shows what egui made of a frame: clipboard, pointer and picture.
    pub fn show(&mut self, ctx: &egui::Context, out: &mut FullOutput, back: Color32) -> Cost {
        for c in core::mem::take(&mut out.platform_output.commands) {
            match c {
                OutputCommand::CopyText(t) => window::set_clipboard(&t),
                OutputCommand::OpenUrl(u) => hub_open_url(&u.url),
                OutputCommand::CopyImage(_) => log::warn!("the clipboard holds text only"),
                _ => {}
            }
        }
        if self.focused {
            self.window.set_pointer(pointer(out.platform_output.cursor_icon));
        }
        let mut cost = Cost::default();
        let t0 = Instant::now();
        let ppp = out.pixels_per_point;
        self.raster.set_textures(&out.textures_delta);
        (cost.load, cost.loaded) = (t0.elapsed(), self.raster.new_pixels);
        let t0 = Instant::now();
        let shapes = core::mem::take(&mut out.shapes);
        let (w, h) = self.window.size();
        let whole = Area::new(0, 0, w, h);
        let back = crate::span::pixel(back.to_opaque().to_array());
        let areas = if self.all || self.window.needs_all() || ppp != self.last_ppp || back != self.last_back {
            let mut a = damage::Areas::default();
            a.add(whole);
            a
        } else {
            // New letters go to free places of the font picture, so text on screen stays as it is.
            self.raster.touched.remove(&TextureId::default());
            damage::changed(&self.last, &shapes, &self.raster.touched, ppp, whole)
        };
        cost.compare = t0.elapsed();
        if self.shown && !areas.list().is_empty() {
            let t1 = Instant::now();
            let part = damage::touching(&shapes, areas.list(), ppp);
            let meshes = ctx.tessellate(part, ppp);
            cost.mesh = t1.elapsed();
            let t2 = Instant::now();
            let parts: Vec<_> = areas.list().iter().map(|a| (a.x0, a.y0, a.x1, a.y1)).collect();
            let raster = &mut self.raster;
            let mut stats = Stats { draws: 0, pixels: 0, callbacks: 0 };
            let mut drawn = Duration::ZERO;
            let ok = self.window.draw(&parts, |px| {
                let t = Instant::now();
                stats = raster.paint(&meshes, ppp, areas.list(), back, px, w);
                drawn = t.elapsed();
            });
            cost.draw = drawn;
            cost.show = t2.elapsed() - drawn;
            (cost.pixels, cost.draws) = (stats.pixels, stats.draws);
            self.all = !ok;
        }
        if self.shown {
            (self.last, self.last_ppp, self.last_back) = (shapes, ppp, back);
        } else {
            self.all = true;
        }
        self.raster.free(&out.textures_delta);
        out.textures_delta.clear();
        cost
    }
}

fn hub_open_url(url: &str) {
    crate::hub::open_url(url);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_press_gets_a_frame_of_its_own() {
        let button = |pressed| Event::PointerButton { pos: pos2(5.0, 5.0), button: PointerButton::Primary, pressed, modifiers: Modifiers::default() };
        let moved = Event::PointerMoved(pos2(5.0, 5.0));
        let click = [moved.clone(), button(true), moved.clone(), button(false)];
        let mut all: Vec<Event> = [click.clone(), click.clone(), click.clone()].concat();
        all.extend(events(K::Char('x'), 0));
        for _ in 0..3 {
            assert_eq!(batch(&mut all, Keys::All), click);
        }
        assert_eq!(batch(&mut all, Keys::All), events(K::Char('x'), 0));
        // A quick stroke: the move is seen while the button is down.
        let far = Event::PointerMoved(pos2(90.0, 5.0));
        let mut all = vec![button(true), far.clone(), button(false)];
        assert_eq!(batch(&mut all, Keys::All), [button(true), far]);
        assert_eq!(batch(&mut all, Keys::All), [button(false)]);
        // A key pressed while the click was still on its way goes to the field the click opens.
        let mut all = vec![button(false)];
        all.extend(events(K::Char('x'), 0));
        assert_eq!(batch(&mut all, Keys::All), [button(false)]);
        assert_eq!(batch(&mut all, Keys::All), events(K::Char('x'), 0));
        assert!(all.is_empty() && batch(&mut all, Keys::One).is_empty());
    }

    #[test]
    fn letters_wait_for_the_field_a_click_opens() {
        let up = Event::PointerButton { pos: pos2(5.0, 5.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::default() };
        let (now, mut settle) = (Instant::now(), (0, None));
        let mut all = vec![up.clone()];
        all.extend(events(K::Char('x'), 0));
        let mut take = |all: &mut Vec<Event>, at| settled(all, &mut settle, at, Keys::All);
        assert_eq!(take(&mut all, now), [up.clone()]);
        assert!(take(&mut all, now).is_empty() && take(&mut all, now).is_empty());
        assert_eq!(take(&mut all, now), events(K::Char('x'), 0));
        // A second later the field is there, and nothing waits.
        assert_eq!(take(&mut vec![up.clone()], now), [up.clone()]);
        assert_eq!(take(&mut events(K::Char('x'), 0), now + Duration::from_secs(1)), events(K::Char('x'), 0));
    }

    #[test]
    fn keys_wait_for_the_focus_to_move() {
        let typed = |keys: &[K]| keys.iter().flat_map(|k| events(*k, 0)).collect::<Vec<_>>();
        // Into a field: together, up to the key that leaves it.
        let mut all = typed(&[K::Char('a'), K::Char('b'), K::Tab, K::Char('c')]);
        assert_eq!(batch(&mut all, Keys::All), typed(&[K::Char('a'), K::Char('b'), K::Tab]));
        assert_eq!(batch(&mut all, Keys::All), typed(&[K::Char('c')]));
        // Anywhere else one by one, but a key held down stays together.
        let mut all = typed(&[K::Char('a'), K::Char('b'), K::Down, K::Down, K::Down, K::Up]);
        assert_eq!(batch(&mut all, Keys::One), typed(&[K::Char('a')]));
        assert_eq!(batch(&mut all, Keys::One), typed(&[K::Char('b')]));
        assert_eq!(batch(&mut all, Keys::One), typed(&[K::Down; 3]));
        assert_eq!(batch(&mut all, Keys::One), typed(&[K::Up]));
        // A shortcut may open a dialog.
        let mut all = [events(K::Char('s'), CMD), typed(&[K::Char('n')])].concat();
        assert_eq!(batch(&mut all, Keys::All), events(K::Char('s'), CMD));
        assert_eq!(all, typed(&[K::Char('n')]));
    }

    fn events(k: K, mods: u32) -> Vec<Event> {
        let mut out = Vec::new();
        key_events(k, mods, true, || "pasted".into(), &mut out);
        out
    }

    #[test]
    fn letters_type_and_shortcuts_do_not() {
        let e = events(K::Char('a'), 0);
        assert!(e.contains(&Event::Text("a".into())));
        for held in [CMD, CTRL] {
            let e = events(K::Char('b'), held);
            assert!(!e.iter().any(|e| matches!(e, Event::Text(_))));
            assert!(e.iter().any(|e| matches!(e, Event::Key { key: Key::B, pressed: true, modifiers, .. } if modifiers.command && modifiers.ctrl)));
        }
    }

    #[test]
    fn a_letter_without_a_key_still_types() {
        assert_eq!(events(K::Char('ł'), 0), vec![Event::Text("ł".into())]);
    }

    #[test]
    fn copy_cut_and_paste() {
        assert_eq!(events(K::Char('c'), CMD), vec![Event::Copy]);
        assert_eq!(events(K::Char('x'), CMD), vec![Event::Cut]);
        assert_eq!(events(K::Char('v'), CMD), vec![Event::Paste("pasted".into())]);
        assert!(events(K::Char('C'), CMD | SHIFT).iter().any(|e| matches!(e, Event::Key { key: Key::C, .. })));
    }

    #[test]
    fn every_key_that_goes_down_comes_up() {
        for k in [K::Enter, K::Back, K::F(5), K::F(12), K::Char(' '), K::Char('='), K::PageDown] {
            let e = events(k, 0);
            let n = |want: bool| e.iter().filter(|e| matches!(e, Event::Key { pressed, .. } if *pressed == want)).count();
            assert_eq!((n(true), n(false)), (1, 1), "{k:?}");
        }
    }
}
