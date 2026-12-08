use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::art::{self, Glyph};
use super::picture;
use super::prefs::{self, Prefs, Wallpaper};
use super::ui::{self, Group, Key, button, button_rect, human, mac, row, uptime};
use super::term;
use super::{M, SysInfo, draw_centered, theme};
use crate::gfx::{Face, Rect, Surface, font, rgb, rgba, with_alpha};
use crate::{accounts, clock, heap, net, timer, vfs, wifi};

pub const PANES: [&str; 13] =
    ["Wi-Fi", "Network", "About", "Storage", "Date & Time", "Appearance", "Desktop & Dock", "Displays", "Wallpaper", "Keyboard", "Mouse", "Users & Groups", "Terminal"];
pub const PANE_ABOUT: usize = 2;
pub const PANE_STORAGE: usize = 3;
pub const PANE_TIME: usize = 4;
pub const PANE_WALLPAPER: usize = 8;
pub const PANE_USERS: usize = 11;
pub const PANE_TERMINAL: usize = 12;
const NAME_MAX: usize = 32;
const SECRET_MAX: usize = 128;
const GAPS: [usize; 4] = [2, 5, 9, 12];
const PANE_COLORS: [u32; 13] = [
    rgb(10, 132, 255),
    rgb(52, 120, 246),
    rgb(142, 142, 147),
    rgb(142, 142, 147),
    rgb(142, 142, 147),
    rgb(36, 36, 40),
    rgb(36, 36, 40),
    rgb(40, 120, 250),
    rgb(50, 173, 230),
    rgb(142, 142, 147),
    rgb(142, 142, 147),
    rgb(84, 112, 214),
    rgb(36, 36, 40),
];
const SIDEBAR: f32 = 196.0;
pub const TOOLBAR: f32 = 52.0;
const RESCAN_US: u64 = 60_000_000;
const GREEN: u32 = rgb(52, 199, 89);
const AMBER: u32 = rgb(255, 159, 10);
const GREY: u32 = rgb(142, 142, 147);
const RED: u32 = rgb(215, 0, 21);
const ZONE_STEP: i32 = 30;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pref {
    DockSize,
    MagnifySize,
    Tracking,
    DoubleClick,
    RepeatRate,
    RepeatDelay,
    TermSize,
    TermOpacity,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Switch {
    Magnify,
    Indicators,
    Drives,
    Natural,
    Clock24,
    ShowDate,
    British,
}

#[derive(Clone, PartialEq)]
enum Hit {
    Network(String),
    Join,
    Cancel,
    Disconnect,
    Switch(Switch),
    Slider(Pref, Rect),
    Accent(usize),
    Mode(u8),
    Theme(usize),
    Color(usize),
    Picture(String),
    Zone(i32),
    Clock(i64),
    Eject(usize),
    UserPassword(&'static str),
    UserDelete(&'static str),
    UserAdd,
    UserField(usize),
    UserOk,
    UserCancel,
    TermScheme(usize),
    TermFont(usize),
}

#[derive(Clone, Copy, PartialEq)]
enum UserTask {
    Password { name: &'static str, own: bool },
    Add,
    Delete(&'static str),
}

struct UserForm {
    task: UserTask,
    fields: [String; 3],
    focus: usize,
}

impl UserForm {
    fn new(task: UserTask) -> Self {
        Self { task, fields: [String::new(), String::new(), String::new()], focus: 0 }
    }

    fn labels(&self) -> &'static [&'static str] {
        match self.task {
            UserTask::Password { own: true, .. } => &["Current password", "New password", "Type it again"],
            UserTask::Password { own: false, .. } => &["New password", "Type it again"],
            UserTask::Add => &["User name", "Password", "Type it again"],
            UserTask::Delete(_) => &[],
        }
    }

    fn secret(&self, i: usize) -> bool {
        !(self.task == UserTask::Add && i == 0)
    }

    fn clear(&mut self) {
        for f in self.fields.iter_mut() {
            wipe(core::mem::take(f));
        }
    }
}

struct Picture {
    path: String,
    thumb: Option<Surface>,
    failed: bool,
}

pub struct Settings {
    pub pane: usize,
    pub home: String,
    wifi: Option<Result<wifi::Status, String>>,
    networks: Vec<wifi::Bss>,
    scanning: bool,
    scan_at: u64,
    poll_at: u64,
    joining: Option<String>,
    asking: Option<String>,
    password: String,
    error: Option<String>,
    hits: Vec<(Rect, Hit)>,
    announce: bool,
    scroll: i32,
    content_h: i32,
    view_h: i32,
    dragging: Option<(Pref, Rect)>,
    term_logged: bool,
    themes: Vec<Surface>,
    thumb: (i32, i32),
    pictures: Vec<Picture>,
    pictures_gen: u64,
    seen_gen: u64,
    minute: u64,
    storage_error: Option<String>,
    picture_error: Option<String>,
    user: Option<accounts::Account>,
    form: Option<UserForm>,
    users_note: Option<(bool, String)>,
}

fn signal(rssi: i32) -> u32 {
    match rssi {
        r if r >= -60 => 3,
        r if r >= -72 => 2,
        _ => 1,
    }
}

pub fn wifi_bars() -> (u32, bool) {
    match wifi::status() {
        Ok(s) => (if s.network.is_some() { s.rssi.map_or(3, signal) } else { 0 }, true),
        Err(_) => (if net::interfaces().iter().any(|i| i.up && i.addr.is_some()) { 3 } else { 0 }, false),
    }
}

fn wipe(s: String) {
    let mut v = s.into_bytes();
    for b in v.iter_mut() {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
}

fn lock_glyph(s: &mut Surface, cx: f32, cy: f32, size: f32, color: u32) {
    let (bw, bh) = (size * 0.72, size * 0.56);
    let (sw, sh) = (size * 0.46, size * 0.62);
    let shackle = Rect::new((cx - sw / 2.0) as i32, (cy - size / 2.0) as i32, sw as i32, sh as i32);
    s.rounded_border(shackle, sw / 2.0, (size * 0.12).max(1.0), color);
    let body = Rect::new((cx - bw / 2.0) as i32, (cy + size / 2.0 - bh) as i32, bw as i32, bh as i32);
    s.rounded(body, size * 0.1, color);
}

fn pane_rects(m: &M) -> Vec<Rect> {
    let side = m.p(SIDEBAR);
    let h = m.p(28.0);
    let mut y = m.p(TOOLBAR) + m.p(4.0);
    let mut out = Vec::new();
    for i in 0..PANES.len() {
        if GAPS.contains(&i) {
            y += m.p(10.0);
        }
        out.push(Rect::new(m.p(10.0), y, side - m.p(20.0), h - m.p(2.0)));
        y += h;
    }
    out
}

fn pane_icon(s: &mut Surface, m: &M, ic: Rect, i: usize) {
    let bg = PANE_COLORS[i];
    s.rounded(ic, m.f(5.0), bg);
    let (cx, cy) = ((ic.x + ic.w / 2) as f32, (ic.y + ic.h / 2) as f32);
    let size = ic.w as f32 * 0.56;
    let white = rgb(255, 255, 255);
    let g = match i {
        0 => {
            art::wifi(s, cx, ic.y as f32 + ic.h as f32 * 0.78, ic.w as f32 * 0.55, 3, white, white);
            return;
        }
        12 => {
            let k = ic.w as f32;
            s.line(ic.x as f32 + k * 0.24, ic.y as f32 + k * 0.32, ic.x as f32 + k * 0.44, ic.y as f32 + k * 0.5, (k * 0.09).max(1.0), white);
            s.line(ic.x as f32 + k * 0.44, ic.y as f32 + k * 0.5, ic.x as f32 + k * 0.24, ic.y as f32 + k * 0.68, (k * 0.09).max(1.0), white);
            s.fill(Rect::new(ic.x + (k * 0.5) as i32, ic.y + (k * 0.64) as i32, (k * 0.28) as i32, (k * 0.09).max(1.0) as i32), white);
            return;
        }
        2 => {
            art::berry(s, ic.x as f32 + ic.w as f32 * 0.12, ic.y as f32 + ic.h as f32 * 0.08, ic.w as f32 * 0.78, Some(white));
            return;
        }
        1 => Glyph::Globe,
        3 => Glyph::Drive,
        4 => Glyph::Clock,
        5 => Glyph::Appearance,
        6 => Glyph::Dock,
        7 => Glyph::Display,
        8 => Glyph::Picture,
        9 => Glyph::Keyboard,
        10 => Glyph::Mouse,
        _ => Glyph::Person,
    };
    art::glyph(s, g, cx, cy, size, white, bg);
}

fn ring(s: &mut Surface, m: &M, r: Rect, radius: f32) {
    let k = m.p(3.0);
    s.rounded_border(r.grow(k), radius + k as f32, m.f(2.5), prefs::accent());
}

fn stepper(g: &mut Group, r: Rect) -> (Rect, Rect) {
    let m = g.m;
    let bw = m.p(26.0);
    let plus = Rect::new(r.right() - m.p(12.0) - bw, r.y + (r.h - m.p(22.0)) / 2, bw, m.p(22.0));
    let minus = plus.offset(-bw - m.p(6.0), 0);
    button(g.s, m, minus, "−", false);
    button(g.s, m, plus, "+", false);
    (minus, plus)
}

impl Settings {
    pub fn new(home: &str, user: Option<accounts::Account>) -> Self {
        Self {
            pane: 0,
            home: home.to_string(),
            wifi: None,
            networks: Vec::new(),
            scanning: false,
            scan_at: 0,
            poll_at: 0,
            joining: None,
            asking: None,
            password: String::new(),
            error: None,
            hits: Vec::new(),
            announce: false,
            scroll: 0,
            content_h: 0,
            view_h: 0,
            dragging: None,
            term_logged: false,
            themes: Vec::new(),
            thumb: (0, 0),
            pictures: Vec::new(),
            pictures_gen: u64::MAX,
            seen_gen: u64::MAX,
            minute: 0,
            storage_error: None,
            picture_error: None,
            user,
            form: None,
            users_note: None,
        }
    }

    pub fn show(&mut self, pane: usize) {
        if pane != self.pane {
            self.cancel();
            self.close_form();
            self.users_note = None;
            self.scroll = 0;
            self.dragging = None;
        }
        self.pane = pane.min(PANES.len() - 1);
        self.term_logged = false;
        self.poll_at = 0;
        self.seen_gen = u64::MAX;
    }

    pub fn busy(&self) -> bool {
        self.pane == PANE_WALLPAPER && self.pictures.iter().any(|p| p.thumb.is_none() && !p.failed)
    }

    pub fn tick(&mut self, now: u64, visible: bool) -> bool {
        let mut changed = false;
        if visible && (self.pane == PANE_STORAGE || self.pane == PANE_WALLPAPER) {
            let current = vfs::generation();
            if current != self.seen_gen {
                self.seen_gen = current;
                changed = true;
            }
        }
        if visible && self.pane == PANE_WALLPAPER {
            changed |= self.load_pictures();
        }
        if visible && self.pane == PANE_TIME {
            let minute = clock::now() / 60;
            if minute != self.minute {
                self.minute = minute;
                changed = true;
            }
        }
        changed | self.tick_wifi(now, visible)
    }

    fn load_pictures(&mut self) -> bool {
        let current = vfs::generation();
        if current != self.pictures_gen {
            self.pictures_gen = current;
            let found = picture::find(&self.home);
            let mut next: Vec<Picture> = Vec::new();
            for path in found {
                match self.pictures.iter().position(|p| p.path == path) {
                    Some(i) => next.push(self.pictures.swap_remove(i)),
                    None => next.push(Picture { path, thumb: None, failed: false }),
                }
            }
            self.pictures = next;
            return true;
        }
        let (tw, th) = self.thumb;
        if tw == 0 {
            return false;
        }
        if let Some(p) = self.pictures.iter_mut().find(|p| p.thumb.is_none() && !p.failed) {
            match picture::load(&p.path, tw, th, true) {
                Ok(s) => p.thumb = Some(s),
                Err(_) => p.failed = true,
            }
            return true;
        }
        false
    }

    fn tick_wifi(&mut self, now: u64, visible: bool) -> bool {
        let watching = visible && self.pane == 0;
        if !(watching || self.joining.is_some()) || now < self.poll_at {
            return false;
        }
        let busy = self.scanning || self.joining.is_some();
        self.poll_at = now + timer::us_to_ticks(if busy { 150_000 } else { 2_000_000 });
        let mut changed = false;
        if self.joining.is_some()
            && let Some(r) = wifi::join_poll()
        {
            if let Err(e) = r {
                self.error = Some(e);
            }
            self.joining = None;
            changed = true;
        }
        let status = wifi::status();
        let present = status.is_ok();
        if self.wifi.as_ref() != Some(&status) {
            self.wifi = Some(status);
            changed = true;
        }
        if self.scanning {
            if let Some(r) = wifi::scan_poll() {
                self.scanning = false;
                self.scan_at = now + timer::us_to_ticks(RESCAN_US);
                if let Ok(list) = r {
                    let mut seen: Vec<wifi::Bss> = Vec::new();
                    for b in list {
                        if !b.ssid.is_empty() && !b.ssid.bytes().all(|c| c == 0) && !seen.iter().any(|s| s.ssid == b.ssid) {
                            seen.push(b);
                        }
                    }
                    self.networks = seen;
                    self.announce = true;
                }
                changed = true;
            }
        } else if watching && present && now >= self.scan_at {
            if wifi::scan_start().is_ok() {
                self.scanning = true;
                self.poll_at = now + timer::us_to_ticks(150_000);
                changed = true;
            } else {
                self.scan_at = now + timer::us_to_ticks(RESCAN_US);
            }
        }
        changed && visible
    }

    #[cfg_attr(not(feature = "qemu"), allow(dead_code))]
    pub fn take_announced(&mut self) -> Vec<(String, Rect)> {
        if !core::mem::take(&mut self.announce) {
            return Vec::new();
        }
        self.hits.iter().filter_map(|(r, h)| if let Hit::Network(n) = h { Some((n.clone(), *r)) } else { None }).collect()
    }

    fn submit(&mut self, ssid: &str, password: Option<&str>) {
        self.error = None;
        match wifi::connect(ssid, password) {
            Ok(()) => {
                self.joining = Some(String::from(ssid));
                self.poll_at = 0;
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn join(&mut self) {
        let Some(ssid) = self.asking.take() else { return };
        let password = core::mem::take(&mut self.password);
        self.submit(&ssid, Some(&password));
        wipe(password);
    }

    fn cancel(&mut self) {
        self.asking = None;
        wipe(core::mem::take(&mut self.password));
    }

    fn close_form(&mut self) {
        if let Some(mut f) = self.form.take() {
            f.clear();
        }
    }

    fn open_form(&mut self, task: UserTask) {
        self.close_form();
        self.users_note = None;
        self.form = Some(UserForm::new(task));
    }

    fn form_key(&mut self, k: Key) -> bool {
        let Some(f) = self.form.as_mut() else { return false };
        let count = f.labels().len();
        match k {
            Key::Enter => self.submit_form(),
            Key::Esc => self.close_form(),
            Key::Tab | Key::Down if count > 0 => f.focus = (f.focus + 1) % count,
            Key::Up if count > 0 => f.focus = (f.focus + count - 1) % count,
            Key::Back if count > 0 => {
                f.fields[f.focus].pop();
            }
            Key::Char(c) if count > 0 && (' '..='~').contains(&c) => {
                let limit = if f.secret(f.focus) { SECRET_MAX } else { NAME_MAX };
                if f.fields[f.focus].len() < limit {
                    f.fields[f.focus].push(c);
                }
            }
            _ => return false,
        }
        true
    }

    fn submit_form(&mut self) {
        let Some(mut f) = self.form.take() else { return };
        let Some(me) = self.user else {
            f.clear();
            return;
        };
        let result = run_task(&f, me);
        match result {
            Ok(done) => {
                f.clear();
                self.users_note = Some((true, done));
            }
            Err((why, retry)) => {
                self.users_note = Some((false, why));
                if retry {
                    let keep_name = f.task == UserTask::Add;
                    for (i, field) in f.fields.iter_mut().enumerate() {
                        if !(keep_name && i == 0) {
                            wipe(core::mem::take(field));
                        }
                    }
                    f.focus = usize::from(keep_name);
                    self.form = Some(f);
                } else {
                    f.clear();
                }
            }
        }
    }

    pub fn key(&mut self, k: Key) -> bool {
        if self.pane == PANE_USERS && self.form.is_some() {
            return self.form_key(k);
        }
        if self.pane != 0 || self.asking.is_none() {
            return false;
        }
        match k {
            Key::Enter => self.join(),
            Key::Esc => self.cancel(),
            Key::Back => {
                self.password.pop();
            }
            Key::Char(c) if (' '..='~').contains(&c) && self.password.len() < 64 => self.password.push(c),
            _ => return false,
        }
        true
    }

    pub fn wheel(&mut self, m: &M, d: i32) -> bool {
        let max = (self.content_h - self.view_h).max(0);
        let next = (self.scroll - d * m.p(36.0)).clamp(0, max);
        if next != self.scroll {
            self.scroll = next;
            return true;
        }
        false
    }

    pub fn click(&mut self, m: &M, x: i32, y: i32) -> bool {
        if x < m.p(SIDEBAR) {
            if let Some(i) = pane_rects(m).iter().position(|r| r.grow(m.p(1.0)).contains(x, y))
                && i != self.pane
            {
                self.show(i);
                return true;
            }
            return false;
        }
        if y < m.p(TOOLBAR) {
            return false;
        }
        let Some(hit) = self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h.clone()) else { return false };
        match hit {
            Hit::Network(ssid) => {
                if self.asking.as_deref() == Some(ssid.as_str()) || self.joining.as_deref() == Some(ssid.as_str()) {
                    return false;
                }
                self.cancel();
                self.error = None;
                match self.networks.iter().find(|b| b.ssid == ssid).map(|b| b.security) {
                    Some(wifi::Security::Open) => self.submit(&ssid, None),
                    _ => self.asking = Some(ssid),
                }
            }
            Hit::Join => self.join(),
            Hit::Cancel => self.cancel(),
            Hit::Disconnect => {
                if let Err(e) = wifi::disconnect() {
                    self.error = Some(e);
                }
                self.poll_at = 0;
            }
            Hit::Switch(sw) => prefs::update(|p| {
                let v = match sw {
                    Switch::Magnify => &mut p.magnify,
                    Switch::Indicators => &mut p.indicators,
                    Switch::Drives => &mut p.show_drives,
                    Switch::Natural => &mut p.natural,
                    Switch::Clock24 => &mut p.clock_24h,
                    Switch::ShowDate => &mut p.show_date,
                    Switch::British => &mut p.british,
                };
                *v = !*v;
            }),
            Hit::Slider(pref, track) => {
                if pref == Pref::MagnifySize && !prefs::get().magnify {
                    return false;
                }
                self.dragging = Some((pref, track));
                set_slider(pref, ui::slider_value(track, x));
            }
            Hit::Accent(i) => prefs::update(|p| p.accent = i),
            Hit::TermScheme(i) => prefs::update(|p| p.term_scheme = i),
            Hit::TermFont(i) => prefs::update(|p| p.term_font = i),
            Hit::Mode(i) => prefs::update(|p| p.appearance = i),
            Hit::Theme(i) => prefs::update(|p| p.wallpaper = Wallpaper::Theme(i)),
            Hit::Color(i) => prefs::update(|p| p.wallpaper = Wallpaper::Color(i)),
            Hit::Picture(path) => {
                self.picture_error = None;
                prefs::update(|p| p.wallpaper = Wallpaper::Image(path));
            }
            Hit::Zone(d) => prefs::update(|p| p.tz_minutes += d),
            Hit::Clock(d) => {
                let now = clock::now() as i64;
                clock::set((now + d).max(0) as u64);
                crate::println!("desktop: clock set to {}", clock::now());
            }
            Hit::UserPassword(name) => {
                let own = self.user.is_some_and(|u| u.name == name);
                self.open_form(UserTask::Password { name, own });
            }
            Hit::UserDelete(name) => self.open_form(UserTask::Delete(name)),
            Hit::UserAdd => self.open_form(UserTask::Add),
            Hit::UserField(i) => {
                if let Some(f) = self.form.as_mut() {
                    f.focus = i;
                }
            }
            Hit::UserOk => self.submit_form(),
            Hit::UserCancel => self.close_form(),
            Hit::Eject(id) => {
                self.storage_error = match vfs::with(|fs| fs.eject(id)) {
                    Some(Ok(_)) => None,
                    Some(Err(e)) => Some(format!("The disk couldn't be ejected: {}.", e.text())),
                    None => Some("The disk is busy. Try again in a moment.".to_string()),
                };
            }
        }
        true
    }

    pub fn drag(&mut self, x: i32, _y: i32) -> bool {
        let Some((pref, track)) = self.dragging else { return false };
        set_slider(pref, ui::slider_value(track, x));
        true
    }

    pub fn release(&mut self) {
        self.dragging = None;
    }

    pub fn wallpaper_failed(&mut self, why: String) {
        self.picture_error = Some(why);
    }

    pub fn draw(&mut self, s: &mut Surface, m: &M, info: &SysInfo, active: bool) {
        let side = m.p(SIDEBAR);
        let b = s.bounds();
        let t = theme::get();
        s.fill(b, t.window);
        let cx = side + m.p(20.0);
        let cw = b.w - side - m.p(40.0);
        let top = m.p(TOOLBAR) + m.p(14.0);
        self.hits.clear();
        self.view_h = b.h - m.p(TOOLBAR);
        let p = prefs::get();
        let mut g = Group { s, m, x: cx, w: cw, y: top - self.scroll };
        match self.pane {
            0 => self.draw_wifi(&mut g, b.h),
            1 => draw_network(&mut g),
            2 => draw_about(&mut g, info),
            3 => self.draw_storage(&mut g),
            4 => self.draw_time(&mut g, &p),
            5 => self.draw_appearance(&mut g, &p),
            6 => self.draw_dock(&mut g, &p),
            7 => draw_displays(&mut g, info),
            8 => self.draw_wallpaper(&mut g, &p),
            9 => self.draw_keyboard(&mut g, &p),
            10 => self.draw_mouse(&mut g, &p),
            11 => self.draw_users(&mut g),
            _ => self.draw_terminal(&mut g, &p),
        }
        self.content_h = g.y + self.scroll - top + m.p(10.0);
        let max = (self.content_h - self.view_h).max(0);
        if self.scroll > max {
            self.scroll = max;
        }
        let tb = m.p(TOOLBAR);
        s.fill(Rect::new(side, 0, b.w - side, tb), t.window);
        let clip = s.bounds();
        font::draw(s, cx as f32, tb / 2 + m.p(6.0), Face::Bold, m.f(15.0), PANES[self.pane], theme::get().text, clip);
        s.fill(Rect::new(side, tb - 1, b.w - side, 1), t.line);
        if max > 0 {
            let track = b.h - tb - m.p(8.0);
            let len = (track * self.view_h / self.content_h.max(1)).max(m.p(30.0));
            let pos = tb + m.p(4.0) + (track - len) * self.scroll / max;
            s.rounded(Rect::new(b.w - m.p(8.0), pos, m.p(5.0), len), m.f(2.5), if t.dark { rgba(255, 255, 255, 70) } else { rgba(0, 0, 0, 70) });
        }
        s.fill(Rect::new(0, 0, side, b.h), if active { t.sidebar } else { t.sidebar_off });
        s.fill(Rect::new(side - 1, 0, 1, b.h), t.divider);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        for (i, r) in pane_rects(m).into_iter().enumerate() {
            let selected = i == self.pane;
            if selected {
                s.rounded(r, m.f(6.0), if active { prefs::accent() } else { t.selection_off });
            }
            let ic = Rect::new(r.x + m.p(6.0), r.y + (r.h - m.p(20.0)) / 2, m.p(20.0), m.p(20.0));
            pane_icon(s, m, ic, i);
            let color = if selected && active { rgb(255, 255, 255) } else { theme::get().text };
            font::draw(s, (ic.right() + m.p(8.0)) as f32, r.y + (r.h + asc - desc) / 2, Face::Regular, m.font, PANES[i], color, clip);
        }
    }

    fn draw_wifi(&mut self, g: &mut Group, bottom: i32) {
        let m = g.m;
        let row_h = m.p(34.0);
        let clip = g.s.bounds();
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let base = |top: i32| top + (row_h + asc - desc) / 2;
        let status = match &self.wifi {
            None => Err(String::from("Checking…")),
            Some(Err(e)) => Err(e.clone()),
            Some(Ok(st)) => Ok(st),
        };
        let st = match status {
            Err(e) => {
                g.rows(&[("Wi-Fi".to_string(), e, Some(GREY))]);
                g.heading("Supported");
                g.rows(&[row("Raspberry Pi 3 Model B", "built-in Wi-Fi"), row("Raspberry Pi 5", "built-in Wi-Fi")]);
                return;
            }
            Ok(st) => st,
        };
        let connected = st.network.clone();
        let (text, color) = match (&connected, &self.joining.clone().or(st.joining.clone())) {
            (_, Some(n)) => (format!("Connecting to {n}…"), AMBER),
            (Some(_), None) => ("Connected".to_string(), GREEN),
            (None, None) => ("Not connected".to_string(), GREY),
        };
        let (chip, mac_text, rssi) = (st.chip, mac(st.mac), st.rssi);
        let rows = if connected.is_some() { 2 } else { 1 };
        let r = Rect::new(g.x, g.y, g.w, row_h * rows);
        g.s.rounded(r, m.f(9.0), theme::get().card);
        g.s.rounded_border(r, m.f(9.0), 1.0, theme::get().card_border);
        font::draw(g.s, (g.x + m.p(12.0)) as f32, base(g.y), Face::Regular, m.font, "Wi-Fi", theme::get().text, clip);
        let vw = font::measure(Face::Regular, m.font, &text);
        let vx = g.x + g.w - m.p(12.0) - vw;
        font::draw(g.s, vx as f32, base(g.y), Face::Regular, m.font, &text, theme::get().dim, clip);
        g.s.circle((vx - m.p(10.0)) as f32, (g.y + row_h / 2) as f32, m.f(4.0), color);
        if let Some(n) = &connected {
            let top = g.y + row_h;
            g.s.fill(Rect::new(g.x + m.p(12.0), top, g.w - m.p(24.0), 1), theme::get().line);
            font::draw(g.s, (g.x + m.p(12.0)) as f32, base(top), Face::Bold, m.font, n, theme::get().text, clip);
            let br = button_rect(m, g.x + g.w - m.p(12.0), top, row_h, "Disconnect");
            button(g.s, m, br, "Disconnect", false);
            self.hits.push((br, Hit::Disconnect));
            let icon = m.f(15.0);
            art::wifi(g.s, (br.x - m.p(18.0)) as f32, (top + row_h / 2) as f32 + icon * 0.42, icon, rssi.map_or(3, signal), theme::get().text, theme::get().faint);
        }
        g.y += r.h + m.p(8.0);
        if let Some(e) = &self.error {
            let mut c = e.chars();
            let e: String = c.next().map(|f| f.to_ascii_uppercase()).into_iter().chain(c).collect();
            font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + m.p(10.0), Face::Regular, m.small, &e, RED, clip);
            g.y += m.p(16.0);
        }
        g.y += m.p(6.0);
        let heading_y = g.y;
        g.heading(if connected.is_some() { "Other networks" } else { "Networks" });
        if self.scanning {
            let t = "Searching…";
            let tw = font::measure(Face::Regular, m.small, t);
            font::draw(g.s, (g.x + g.w - m.p(4.0) - tw) as f32, heading_y + m.p(18.0), Face::Regular, m.small, t, theme::get().dim, clip);
        }
        let list: Vec<&wifi::Bss> = self.networks.iter().filter(|b| Some(&b.ssid) != connected.as_ref()).collect();
        let footer = m.p(22.0);
        let room = ((bottom - footer - g.y) / row_h).max(1) as usize;
        let extra = usize::from(self.asking.is_some());
        let shown = list.len().min(room.saturating_sub(extra)).max(usize::from(!list.is_empty()));
        let total = if list.is_empty() { 1 } else { shown + extra };
        let r = Rect::new(g.x, g.y, g.w, row_h * total as i32);
        g.s.rounded(r, m.f(9.0), theme::get().card);
        g.s.rounded_border(r, m.f(9.0), 1.0, theme::get().card_border);
        if list.is_empty() {
            let t = if self.scanning || self.wifi.is_none() { "Searching…" } else { "No networks found" };
            font::draw(g.s, (g.x + m.p(12.0)) as f32, base(g.y), Face::Regular, m.font, t, theme::get().dim, clip);
        }
        let mut top = g.y;
        for (i, b) in list.iter().take(shown).enumerate() {
            if i > 0 {
                g.s.fill(Rect::new(g.x + m.p(12.0), top, g.w - m.p(24.0), 1), theme::get().line);
            }
            let row_rect = Rect::new(g.x, top, g.w, row_h);
            self.hits.push((row_rect, Hit::Network(b.ssid.clone())));
            font::draw(g.s, (g.x + m.p(12.0)) as f32, base(top), Face::Regular, m.font, &b.ssid, theme::get().text, clip);
            let icon = m.f(15.0);
            let ix = g.x + g.w - m.p(22.0);
            art::wifi(g.s, ix as f32, (top + row_h / 2) as f32 + icon * 0.42, icon, signal(b.rssi as i32), theme::get().text, theme::get().faint);
            let mut right = ix - m.p(18.0);
            if b.security != wifi::Security::Open {
                lock_glyph(g.s, (right - m.p(4.0)) as f32, (top + row_h / 2) as f32, m.f(11.0), theme::get().dim);
                right -= m.p(18.0);
            }
            if self.joining.as_deref() == Some(b.ssid.as_str()) {
                let t = "Connecting…";
                let tw = font::measure(Face::Regular, m.font, t);
                font::draw(g.s, (right - tw) as f32, base(top), Face::Regular, m.font, t, theme::get().dim, clip);
            }
            top += row_h;
            if self.asking.as_deref() == Some(b.ssid.as_str()) {
                let join = button_rect(m, g.x + g.w - m.p(12.0), top, row_h, "Join");
                let cancel = button_rect(m, join.x - m.p(8.0), top, row_h, "Cancel");
                button(g.s, m, join, "Join", true);
                button(g.s, m, cancel, "Cancel", false);
                self.hits.push((join, Hit::Join));
                self.hits.push((cancel, Hit::Cancel));
                let field = Rect::new(g.x + m.p(12.0), join.y, cancel.x - m.p(12.0) - (g.x + m.p(12.0)), join.h);
                g.s.rounded(field, m.f(5.0), theme::get().field);
                g.s.rounded_border(field.grow(m.p(2.0)), m.f(7.0), m.f(2.5), crate::gfx::with_alpha(prefs::accent(), 110));
                g.s.rounded_border(field, m.f(5.0), 1.0, theme::get().button_border);
                let fy = (field.y + field.h / 2) as f32;
                let mut fx = (field.x + m.p(9.0)) as f32;
                if self.password.is_empty() {
                    let fb = field.y + (field.h + asc - desc) / 2;
                    font::draw(g.s, fx, fb, Face::Regular, m.font, &format!("Password for {}", b.ssid), theme::get().dim, field);
                } else {
                    let step = m.f(8.0);
                    let fits = ((field.w as f32 - m.f(24.0)) / step) as usize;
                    for _ in 0..self.password.len().min(fits) {
                        g.s.circle(fx + step / 2.0, fy, m.f(3.0), theme::get().text);
                        fx += step;
                    }
                    g.s.fill(Rect::new((fx + m.f(2.0)) as i32, field.y + m.p(4.0), m.p(1.0).max(1), field.h - m.p(8.0)), prefs::accent());
                }
                top += row_h;
            }
        }
        g.y += r.h;
        let foot = format!("{chip} chip · hardware address {mac_text}");
        font::draw(g.s, (g.x + m.p(4.0)) as f32, bottom - m.p(8.0), Face::Regular, m.small, &foot, theme::get().dim, clip);
    }

    fn draw_users(&mut self, g: &mut Group) {
        let m = g.m;
        let me = self.user;
        let admin = me.is_some_and(|u| u.is_admin());
        let list = accounts::list();
        let clip = g.s.bounds();
        let heights: Vec<i32> = list.iter().map(|_| m.p(56.0)).collect();
        let rows = g.card_rows(&heights);
        for (a, r) in list.iter().zip(rows) {
            let av = art::avatar(m.p(36.0), a.name);
            g.s.blit(&av, r.x + m.p(12.0), r.y + (r.h - av.h) / 2, clip);
            let tx = r.x + m.p(60.0);
            font::draw(g.s, tx as f32, r.y + m.p(24.0), Face::Bold, m.font, a.name, theme::get().text, clip);
            let role = if a.is_admin() { "Administrator" } else { "Standard" };
            let you = if me.is_some_and(|u| u.name == a.name) { " · you" } else { "" };
            font::draw(g.s, tx as f32, r.y + m.p(41.0), Face::Regular, m.small, &format!("{role}{you} · uid {} · {}", a.uid, a.home), theme::get().dim, clip);
            let own = me.is_some_and(|u| u.name == a.name);
            let mut right = r.right() - m.p(12.0);
            if admin && !own && !a.is_admin() {
                let del = button_rect(m, right, r.y, r.h, "Delete…");
                button(g.s, m, del, "Delete…", false);
                self.hits.push((del, Hit::UserDelete(a.name)));
                right = del.x - m.p(8.0);
            }
            if own || admin {
                let text = if own { "Change Password…" } else { "Reset Password…" };
                let b = button_rect(m, right, r.y, r.h, text);
                button(g.s, m, b, text, false);
                self.hits.push((b, Hit::UserPassword(a.name)));
            }
        }
        if admin && self.form.is_none() {
            let row_h = m.p(30.0);
            let add = button_rect(m, g.x + g.w, g.y, row_h, "Add User…");
            button(g.s, m, add, "Add User…", false);
            self.hits.push((add, Hit::UserAdd));
            g.y += row_h + m.p(10.0);
        }
        if let Some(f) = &self.form {
            let title = match f.task {
                UserTask::Password { name, own: true } => format!("Change the password for {name}"),
                UserTask::Password { name, own: false } => format!("Set a new password for {name}"),
                UserTask::Add => "New user".to_string(),
                UserTask::Delete(name) => format!("Delete {name}?"),
            };
            g.heading(&title);
            let labels = f.labels();
            if labels.is_empty() {
                g.note("The account is removed. Their home folder stays on the SD card, so nothing in it is lost.");
            } else {
                let rects = g.card(labels.len());
                let (asc, desc) = font::metrics(Face::Regular, m.font);
                for (i, (label, r)) in labels.iter().zip(rects).enumerate() {
                    g.label(r, label, true);
                    let field = Rect::new(r.x + m.p(150.0), r.y + m.p(5.0), r.w - m.p(162.0), r.h - m.p(10.0));
                    let focused = i == f.focus;
                    g.s.rounded(field, m.f(5.0), theme::get().field);
                    if focused {
                        g.s.rounded_border(field.grow(m.p(2.0)), m.f(7.0), m.f(2.5), crate::gfx::with_alpha(prefs::accent(), 110));
                    }
                    g.s.rounded_border(field, m.f(5.0), 1.0, theme::get().button_border);
                    let fy = (field.y + field.h / 2) as f32;
                    let mut fx = (field.x + m.p(8.0)) as f32;
                    let text = &f.fields[i];
                    if f.secret(i) {
                        let step = m.f(8.0);
                        let fits = ((field.w as f32 - m.f(24.0)) / step) as usize;
                        for _ in 0..text.len().min(fits) {
                            g.s.circle(fx + step / 2.0, fy, m.f(3.0), theme::get().text);
                            fx += step;
                        }
                    } else {
                        let base = field.y + (field.h + asc - desc) / 2;
                        font::draw(g.s, fx, base, Face::Regular, m.font, text, theme::get().text, field);
                        fx += font::measure(Face::Regular, m.font, text) as f32;
                    }
                    if focused {
                        g.s.fill(Rect::new((fx + m.f(2.0)) as i32, field.y + m.p(4.0), m.p(1.0).max(1), field.h - m.p(8.0)), prefs::accent());
                    }
                    self.hits.push((field, Hit::UserField(i)));
                }
            }
            let row_h = m.p(30.0);
            let ok_text = match f.task {
                UserTask::Password { .. } => "Change Password",
                UserTask::Add => "Add User",
                UserTask::Delete(_) => "Delete",
            };
            let ok = button_rect(m, g.x + g.w, g.y, row_h, ok_text);
            let cancel = button_rect(m, ok.x - m.p(8.0), g.y, row_h, "Cancel");
            button(g.s, m, ok, ok_text, true);
            button(g.s, m, cancel, "Cancel", false);
            self.hits.push((ok, Hit::UserOk));
            self.hits.push((cancel, Hit::UserCancel));
            g.y += row_h + m.p(10.0);
        }
        if let Some((good, text)) = &self.users_note {
            for line in super::wrap(text, Face::Regular, m.small, g.w - m.p(8.0)) {
                font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + m.p(11.0), Face::Regular, m.small, &line, if *good { GREEN } else { RED }, clip);
                g.y += m.p(15.0);
            }
            g.y += m.p(8.0);
        }
        let saving = if vfs::with(|v| v.can_save()).unwrap_or(false) {
            "Users and passwords are kept on the SD card in bramble/accounts. To go back to the accounts built into the kernel, delete that file on another computer."
        } else {
            "There is no SD card, so changes to users last until the next restart."
        };
        g.note(saving);
        if !admin {
            g.note("Log in as root to add or delete users.");
        }
    }

    fn usage_bar(g: &mut Group, r: Rect, used: u64, total: u64) {
        let m = g.m;
        g.s.rounded(r, r.h as f32 / 2.0, theme::get().track);
        if total > 0 && used > 0 {
            let w = ((r.w as u64 * used.min(total)) / total).max(r.h as u64) as i32;
            let full = used * 100 / total > 90;
            g.s.rounded(Rect::new(r.x, r.y, w, r.h), r.h as f32 / 2.0, if full { RED } else { prefs::accent() });
        }
        let _ = m;
    }

    fn draw_storage(&mut self, g: &mut Group) {
        let m = g.m;
        let ((used, quota, _, _), all) = vfs::with(|fs| (fs.usage(), fs.volumes())).unwrap_or(((0, 0, 0, 0), Vec::new()));
        let card = all.iter().find(|v| v.system).cloned();
        let volumes: Vec<vfs::Volume> = all.into_iter().filter(|v| !v.system).collect();
        g.heading("Built-in");
        let rows = g.card_rows(&if card.is_some() { vec![m.p(62.0), m.p(62.0)] } else { vec![m.p(62.0)] });
        let icon = art::drive_icon(m.p(36.0), false);
        let mut lines = vec![(
            "Bramble".to_string(),
            format!("Memory disk · {} of {} used · cleared at restart", human(used as u64), human(quota as u64)),
            used as u64,
            quota as u64,
        )];
        if let Some(c) = &card {
            let name = if c.model.is_empty() { "SD card".to_string() } else { format!("SD card {}", c.model) };
            let mut sub = format!("Your home folder and settings · {} available of {}", human(c.free), human(c.total));
            match &c.health {
                Some(h) => {
                    sub.push_str(" · ");
                    sub.push_str(h);
                }
                None if c.read_only => sub.push_str(" · read only"),
                None => {}
            }
            lines.push((name, sub, c.total.saturating_sub(c.free), c.total));
        }
        for (r, (name, sub, used, total)) in rows.into_iter().zip(lines) {
            let clip = g.s.bounds();
            g.s.blit(&icon, r.x + m.p(10.0), r.y + (r.h - icon.h) / 2, clip);
            let tx = r.x + m.p(56.0);
            font::draw(g.s, tx as f32, r.y + m.p(20.0), Face::Bold, m.font, &name, theme::get().text, clip);
            let sub = ui::ellipsize(Face::Regular, m.small, &sub, r.right() - m.p(14.0) - tx);
            font::draw(g.s, tx as f32, r.y + m.p(36.0), Face::Regular, m.small, &sub, theme::get().dim, clip);
            Self::usage_bar(g, Rect::new(tx, r.y + m.p(45.0), r.right() - m.p(14.0) - tx, m.p(6.0)), used, total);
        }
        if card.is_none() {
            g.note("Bramble did not find its SD card, so your settings and the files in your home folder last only until restart.");
        }
        g.heading("External disks");
        if volumes.is_empty() {
            g.note("Connect a USB drive. It opens in Files and shows on the desktop. Eject it here or in Files before you pull it out.");
        } else {
            let heights: Vec<i32> = volumes.iter().map(|_| m.p(66.0)).collect();
            let rows = g.card_rows(&heights);
            let icon = art::drive_icon(m.p(36.0), true);
            for (v, r) in volumes.iter().zip(rows) {
                let clip = g.s.bounds();
                g.s.blit(&icon, r.x + m.p(10.0), r.y + (r.h - icon.h) / 2, clip);
                let tx = r.x + m.p(56.0);
                let br = button_rect(m, r.right() - m.p(12.0), r.y, m.p(40.0), "Eject");
                button(g.s, m, br, "Eject", false);
                self.hits.push((br, Hit::Eject(v.id)));
                let name = ui::ellipsize(Face::Bold, m.font, &v.name, br.x - tx - m.p(10.0));
                font::draw(g.s, tx as f32, r.y + m.p(21.0), Face::Bold, m.font, &name, theme::get().text, clip);
                let used = v.total.saturating_sub(v.free);
                let mut sub = format!("{} · {} available of {}", v.kind, human(v.free), human(v.total));
                if !v.model.is_empty() {
                    sub = format!("{} · {sub}", v.model);
                }
                match &v.health {
                    Some(h) => {
                        sub.push_str(" · ");
                        sub.push_str(h);
                    }
                    None if v.read_only => sub.push_str(" · read only"),
                    None => {}
                }
                let sub = ui::ellipsize(Face::Regular, m.small, &sub, br.x - tx - m.p(10.0));
                font::draw(g.s, tx as f32, r.y + m.p(37.0), Face::Regular, m.small, &sub, theme::get().dim, clip);
                Self::usage_bar(g, Rect::new(tx, r.y + m.p(47.0), r.right() - m.p(14.0) - tx, m.p(6.0)), used, v.total);
            }
        }
        if let Some(e) = &self.storage_error {
            let clip = g.s.bounds();
            font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + m.p(10.0), Face::Regular, m.small, e, RED, clip);
            g.y += m.p(20.0);
        }
    }

    fn draw_time(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        let now = prefs::local(clock::now());
        let c = clock::civil(now);
        let clip = g.s.bounds();
        let time = if p.clock_24h {
            format!("{:02}:{:02}", c.hour, c.minute)
        } else {
            format!("{}:{:02} {}", (c.hour + 11) % 12 + 1, c.minute, if c.hour < 12 { "AM" } else { "PM" })
        };
        font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + m.p(34.0), Face::Bold, m.f(34.0), &time, theme::get().text, clip);
        let date = format!("{} {} {} {}", clock::DAY_NAMES[c.weekday], c.day, clock::MONTH_NAMES[(c.month - 1) as usize], c.year);
        font::draw(g.s, (g.x + m.p(4.0)) as f32, g.y + m.p(56.0), Face::Regular, m.font, &date, theme::get().dim, clip);
        g.y += m.p(72.0);
        let rows = g.card(3);
        g.label(rows[0], "24-hour time", true);
        let t = ui::toggle_rect(m, rows[0]);
        ui::toggle(g.s, m, t, p.clock_24h, true);
        self.hits.push((t.grow(m.p(4.0)), Hit::Switch(Switch::Clock24)));
        g.label(rows[1], "Show the date in the menu bar", true);
        let t = ui::toggle_rect(m, rows[1]);
        ui::toggle(g.s, m, t, p.show_date, true);
        self.hits.push((t.grow(m.p(4.0)), Hit::Switch(Switch::ShowDate)));
        g.label(rows[2], "Time zone", true);
        let (minus, plus) = stepper(g, rows[2]);
        self.hits.push((minus, Hit::Zone(-ZONE_STEP)));
        self.hits.push((plus, Hit::Zone(ZONE_STEP)));
        let z = prefs::zone(p.tz_minutes);
        let zw = font::measure(Face::Regular, m.font, &z);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        font::draw(g.s, (minus.x - m.p(10.0) - zw) as f32, rows[2].y + (rows[2].h + asc - desc) / 2, Face::Regular, m.font, &z, theme::get().dim, clip);
        g.heading("Set the clock");
        let rows = g.card(3);
        for (i, (label, step)) in [("Day", 86_400i64), ("Hour", 3_600), ("Minute", 60)].iter().enumerate() {
            g.label(rows[i], label, true);
            let (minus, plus) = stepper(g, rows[i]);
            self.hits.push((minus, Hit::Clock(-step)));
            self.hits.push((plus, Hit::Clock(*step)));
        }
        let note = match net::sntp::last() {
            Some(from) => format!("Bramble set the time from {from} and checks it again every 6 hours while it is online."),
            None => format!(
                "When Bramble is online it sets the time from {}. Until then it uses the last time it saw. You can also set the clock here or with the date command in Terminal.",
                net::sntp::DEFAULT_SERVER
            ),
        };
        g.note(&note);
    }

    fn draw_appearance(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        g.heading("Light or dark");
        let tile_w = m.p(96.0);
        let tile_h = m.p(62.0);
        let rows = g.card_rows(&[tile_h + m.p(48.0)]);
        let r = rows[0];
        let gap = ((r.w - 3 * tile_w) / 4).max(m.p(8.0));
        let clip = g.s.bounds();
        for (i, name) in ["Light", "Dark", "Auto"].iter().enumerate() {
            let tr = Rect::new(r.x + gap + i as i32 * (tile_w + gap), r.y + m.p(14.0), tile_w, tile_h);
            let paint = |s: &mut Surface, area: Rect, pal: &theme::Palette| {
                s.fill(area, pal.window);
                let win = Rect::new(tr.x + m.p(10.0), tr.y + m.p(10.0), tr.w - m.p(20.0), tr.h - m.p(18.0));
                let part = win.intersect(&area);
                s.fill(part, pal.card);
                s.fill(Rect::new(win.x, win.y, win.w, m.p(8.0)).intersect(&area), pal.title);
                s.fill(Rect::new(win.x + m.p(6.0), win.y + m.p(16.0), win.w / 2, m.p(3.0)).intersect(&area), pal.text);
                s.fill(Rect::new(win.x + m.p(6.0), win.y + m.p(24.0), win.w / 3, m.p(3.0)).intersect(&area), pal.dim);
                s.fill(Rect::new(win.x + m.p(6.0), win.y + m.p(32.0), win.w / 4, m.p(5.0)).intersect(&area), prefs::accent());
            };
            match i {
                0 => paint(g.s, tr, &theme::LIGHT),
                1 => paint(g.s, tr, &theme::DARK),
                _ => {
                    paint(g.s, Rect::new(tr.x, tr.y, tr.w / 2, tr.h), &theme::LIGHT);
                    paint(g.s, Rect::new(tr.x + tr.w / 2, tr.y, tr.w - tr.w / 2, tr.h), &theme::DARK);
                }
            }
            g.s.rounded_border(tr, m.f(6.0), 1.0, theme::get().card_border);
            if p.appearance == i as u8 {
                ring(g.s, m, tr, m.f(6.0));
            }
            draw_centered(g.s, tr.x + tr.w / 2, tr.bottom() + m.p(20.0), Face::Regular, m.small, name, theme::get().text, clip);
            self.hits.push((Rect::new(tr.x, tr.y, tr.w, tr.h + m.p(26.0)), Hit::Mode(i as u8)));
        }
        if p.appearance == 2 {
            g.note("Auto uses Dark from 7 pm to 7 am, in your time zone.");
        }
        g.heading("Accent colour");
        let rows = g.card_rows(&[m.p(70.0)]);
        let r = rows[0];
        let n = prefs::ACCENTS.len() as i32;
        let gap = ((r.w - m.p(40.0)) / n).min(m.p(44.0));
        let x0 = r.x + m.p(20.0) + gap / 2;
        let cy = r.y + m.p(28.0);
        let clip = g.s.bounds();
        for (i, (name, c)) in prefs::ACCENTS.iter().enumerate() {
            let cx = x0 + i as i32 * gap;
            g.s.circle(cx as f32, cy as f32, m.f(10.0), crate::gfx::mix(*c, rgb(0, 0, 0), 30));
            g.s.circle(cx as f32, cy as f32, m.f(9.0), *c);
            if i == p.accent {
                g.s.circle(cx as f32, cy as f32, m.f(3.5), rgb(255, 255, 255));
                draw_centered(g.s, cx, r.y + m.p(56.0), Face::Regular, m.small, name, theme::get().dim, clip);
            }
            self.hits.push((Rect::new(cx - gap / 2, r.y, gap, r.h), Hit::Accent(i)));
        }
        g.heading("Preview");
        let rows = g.card_rows(&[m.p(56.0)]);
        let r = rows[0];
        let b = Rect::new(r.x + m.p(14.0), r.y + (r.h - m.p(24.0)) / 2, m.p(110.0), m.p(24.0));
        button(g.s, m, b, "Default", true);
        let t = Rect::new(b.right() + m.p(18.0), r.y + (r.h - m.p(20.0)) / 2, m.p(34.0), m.p(20.0));
        ui::toggle(g.s, m, t, true, true);
        let track = Rect::new(t.right() + m.p(22.0), r.y + r.h / 2 - m.p(2.0), (r.right() - m.p(24.0) - t.right() - m.p(22.0)).max(m.p(40.0)), m.p(4.0));
        ui::slider(g.s, m, track, 0.62, None, true);
        g.note("Buttons, switches, sliders, selected items and menus use the accent colour.");
    }

    #[allow(clippy::too_many_arguments)]
    fn slider_row(&mut self, g: &mut Group, r: Rect, label: &str, pref: Pref, value: f32, ends: (&str, &str), enabled: bool) {
        let m = g.m;
        let lw = font::measure(Face::Regular, m.font, label);
        g.label(Rect::new(r.x, r.y, r.w, r.h - m.p(10.0)), label, enabled);
        let track = ui::slider_track(m, Rect::new(r.x, r.y, r.w, r.h - m.p(12.0)), r.x + m.p(30.0) + lw);
        ui::slider(g.s, m, track, value, Some(ends), enabled);
        if enabled {
            self.hits.push((Rect::new(track.x - m.p(10.0), track.y - m.p(12.0), track.w + m.p(20.0), track.h + m.p(24.0)), Hit::Slider(pref, track)));
        }
    }

    fn switch_row(&mut self, g: &mut Group, r: Rect, label: &str, sw: Switch, on: bool) {
        let m = g.m;
        g.label(r, label, true);
        let t = ui::toggle_rect(m, r);
        ui::toggle(g.s, m, t, on, true);
        self.hits.push((Rect::new(r.x, r.y, r.w, r.h), Hit::Switch(sw)));
    }

    fn draw_terminal(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        let clip = g.s.bounds();
        let (_, face, bold) = term::FONTS[p.term_font.min(term::FONTS.len() - 1)];
        g.heading("Colour scheme");
        let per = 4;
        let n = term::SCHEMES.len() as i32;
        let tile_h = m.p(52.0);
        let block = tile_h + m.p(28.0);
        let rows = g.card_rows(&[(n + per - 1) / per * block + m.p(6.0)]);
        let r = rows[0];
        let gap = m.p(14.0);
        let tile_w = (r.w - (per + 1) * gap) / per;
        let small = m.f(9.0);
        let line = m.p(12.0);
        for (i, sc) in term::SCHEMES.iter().enumerate() {
            let (col, row) = (i as i32 % per, i as i32 / per);
            let tr = Rect::new(r.x + gap + col * (tile_w + gap), r.y + m.p(12.0) + row * block, tile_w, tile_h);
            g.s.rounded(tr, m.f(6.0), sc.bg);
            let inner = tr.grow(-m.p(3.0));
            let x0 = (tr.x + m.p(8.0)) as f32;
            let y0 = tr.y + m.p(14.0);
            font::draw(g.s, x0, y0, bold, small, "$ ls", sc.fg, inner);
            let x = font::draw(g.s, x0, y0 + line, face, small, "docs ", sc.palette[4], inner);
            font::draw(g.s, x, y0 + line, face, small, "a.txt", sc.fg, inner);
            let x = font::draw(g.s, x0, y0 + 2 * line, face, small, "ok ", sc.palette[2], inner);
            g.s.fill(Rect::new(x as i32, y0 + 2 * line - m.p(8.0), m.p(6.0), m.p(10.0)).intersect(&inner), sc.cursor);
            g.s.rounded_border(tr, m.f(6.0), 1.0, theme::get().card_border);
            if p.term_scheme == i {
                ring(g.s, m, tr, m.f(6.0));
            }
            draw_centered(g.s, tr.x + tr.w / 2, tr.bottom() + m.p(17.0), Face::Regular, m.small, sc.name, theme::get().text, clip);
            self.hits.push((Rect::new(tr.x, tr.y, tr.w, tr.h + m.p(22.0)), Hit::TermScheme(i)));
        }
        g.heading("Font");
        let rows = g.card(term::FONTS.len().div_ceil(2));
        for (i, (name, f, _)) in term::FONTS.iter().enumerate() {
            let half = rows[i / 2].w / 2;
            let rr = Rect::new(rows[i / 2].x + (i as i32 % 2) * half, rows[i / 2].y, half - m.p(6.0), rows[i / 2].h);
            let (asc, desc) = font::metrics(*f, m.font);
            font::draw(g.s, (rr.x + m.p(14.0)) as f32, rr.y + (rr.h + asc - desc) / 2, *f, m.font, name, theme::get().text, clip);
            if p.term_font == i {
                let (cx, cy) = ((rr.right() - m.p(14.0)) as f32, (rr.y + rr.h / 2) as f32);
                let k = m.f(5.0);
                g.s.line(cx - k, cy, cx - k * 0.3, cy + k * 0.7, m.f(2.0), prefs::accent());
                g.s.line(cx - k * 0.3, cy + k * 0.7, cx + k, cy - k * 0.8, m.f(2.0), prefs::accent());
            }
            self.hits.push((rr, Hit::TermFont(i)));
        }
        let sl = m.p(50.0);
        let rows = g.card_rows(&[sl, sl]);
        let size_v = (p.term_size - prefs::TERM_SIZE_MIN) / (prefs::TERM_SIZE_MAX - prefs::TERM_SIZE_MIN);
        let opacity_v = (p.term_opacity - prefs::TERM_OPACITY_MIN) / (1.0 - prefs::TERM_OPACITY_MIN);
        self.slider_row(g, rows[0], "Size", Pref::TermSize, size_v, ("Small", "Large"), true);
        self.slider_row(g, rows[1], "Opacity", Pref::TermOpacity, opacity_v, ("Clear", "Solid"), true);
        g.note(&format!("{} pt, {}% opaque. Text stays solid when the background is see-through. ⌘+ and ⌘- change one window.", p.term_size as i32, (p.term_opacity * 100.0 + 0.5) as i32));
        g.heading("Preview");
        let rows = g.card_rows(&[m.p(112.0)]);
        let r = rows[0].grow(-m.p(10.0));
        let sc = &term::SCHEMES[p.term_scheme.min(term::SCHEMES.len() - 1)];
        g.s.vgradient(r, rgb(255, 150, 70), rgb(90, 70, 210));
        for k in 0..6 {
            let x = r.x + k * r.w / 6;
            g.s.fill(Rect::new(x, r.y, r.w / 12, r.h), rgba(255, 255, 255, 60));
        }
        g.s.blend_fill(r, with_alpha(sc.bg, (p.term_opacity * 255.0 + 0.5) as u32));
        let size = m.mono * p.term_size / 12.0;
        let (asc, desc) = font::metrics(face, size);
        let lh = asc + desc + (size * 0.12) as i32;
        let x0 = (r.x + m.p(10.0)) as f32;
        let mut y = r.y + m.p(8.0) + asc;
        let x = font::draw(g.s, x0, y, bold, size, "you@bramble", sc.palette[2], r);
        font::draw(g.s, x, y, face, size, " ~ % ls -l", sc.fg, r);
        y += lh;
        let x = font::draw(g.s, x0, y, face, size, "drwxr-xr-x  ", sc.fg, r);
        font::draw(g.s, x, y, bold, size, "Documents", sc.palette[4], r);
        y += lh;
        let x = font::draw(g.s, x0, y, face, size, "-rw-r--r--  ", sc.fg, r);
        font::draw(g.s, x, y, face, size, "notes.txt", sc.fg, r);
        y += lh;
        let x = font::draw(g.s, x0, y, face, size, "error: ", sc.palette[1], r);
        let x = font::draw(g.s, x, y, face, size, "none ", sc.fg, r);
        g.s.fill(Rect::new(x as i32, y - asc, (size * 0.6) as i32, asc + desc), sc.cursor);
        if !self.term_logged {
            self.term_logged = true;
            let tiles: Vec<Rect> = self.hits.iter().filter_map(|(r, h)| matches!(h, Hit::TermScheme(_)).then_some(*r)).collect();
            let fonts: Vec<Rect> = self.hits.iter().filter_map(|(r, h)| matches!(h, Hit::TermFont(_)).then_some(*r)).collect();
            let track = self.hits.iter().find_map(|(_, h)| if let Hit::Slider(Pref::TermOpacity, t) = h { Some(*t) } else { None });
            if let (Some(a), Some(b), Some(f), Some(t)) = (tiles.first(), tiles.get(1), fonts.get(1), track) {
                let below = tiles.get(per as usize).map_or(0, |c| c.y - a.y);
                crate::println!(
                    "settings: terminal tiles {} {} {} {} font {} {} opacity {} {} {}",
                    a.x + a.w / 2,
                    a.y + a.h / 3,
                    b.x - a.x,
                    below,
                    f.x + f.w / 2,
                    f.y + f.h / 2,
                    t.x,
                    t.right(),
                    t.y + t.h / 2
                );
            }
        }
    }

    fn draw_dock(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        g.heading("Dock");
        let (sl, row) = (m.p(50.0), m.p(36.0));
        let rows = g.card_rows(&[sl, row, sl, row]);
        self.slider_row(g, rows[0], "Size", Pref::DockSize, p.dock_size, ("Small", "Large"), true);
        self.switch_row(g, rows[1], "Magnification", Switch::Magnify, p.magnify);
        self.slider_row(g, rows[2], "Magnified size", Pref::MagnifySize, p.magnify_size, ("Small", "Large"), p.magnify);
        self.switch_row(g, rows[3], "Show dots under open applications", Switch::Indicators, p.indicators);
        g.heading("Desktop");
        let rows = g.card(1);
        self.switch_row(g, rows[0], "Show external disks on the desktop", Switch::Drives, p.show_drives);
    }

    fn draw_keyboard(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        let sl = m.p(50.0);
        let rows = g.card_rows(&[sl, sl]);
        self.slider_row(g, rows[0], "Key repeat rate", Pref::RepeatRate, p.repeat_rate, ("Slow", "Fast"), true);
        self.slider_row(g, rows[1], "Delay until repeat", Pref::RepeatDelay, p.repeat_delay, ("Long", "Short"), true);
        g.heading("Layout");
        let rows = g.card(1);
        self.switch_row(g, rows[0], "British (Mac keyboard)", Switch::British, p.british);
        g.note(if p.british { "Shift-3 types £ and Option-3 types #." } else { "U.S. layout: Shift-3 types #. Turn on British for £ on Shift-3 and # on Option-3." });
        g.heading("Keyboard shortcuts");
        g.rows(&[
            row("New window", "⌘N"),
            row("Close window", "⌘W"),
            row("Quit application", "⌘Q"),
            row("Switch window", "⌘`"),
            row("System Settings", "⌘,"),
            row("Log out", "⇧⌘Q"),
            row("Copy and paste", "⌘C  ⌘V"),
            row("Files: icons or list", "⌘1  ⌘2"),
            row("Files: delete", "⌘⌫"),
            row("Files: new folder", "⇧⌘N"),
        ]);
        g.note("The Command key is the Windows key on most PC keyboards. Control+Shift also works.");
    }

    fn draw_mouse(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        let sl = m.p(50.0);
        let rows = g.card_rows(&[sl, m.p(48.0), sl]);
        self.slider_row(g, rows[0], "Tracking speed", Pref::Tracking, p.tracking, ("Slow", "Fast"), true);
        g.label2(rows[1], "Natural scrolling", "Content follows the wheel");
        let t = ui::toggle_rect(m, rows[1]);
        ui::toggle(g.s, m, t, p.natural, true);
        self.hits.push((rows[1], Hit::Switch(Switch::Natural)));
        self.slider_row(g, rows[2], "Double-click speed", Pref::DoubleClick, p.double_click, ("Slow", "Fast"), true);
    }

    fn draw_wallpaper(&mut self, g: &mut Group, p: &Prefs) {
        let m = g.m;
        let gap = m.p(12.0);
        let cols = ((g.w + gap) / (m.p(118.0) + gap)).max(2);
        let tw = (g.w - (cols - 1) * gap) / cols;
        let th = tw * 10 / 16;
        if self.thumb != (tw, th) {
            self.thumb = (tw, th);
            self.themes.clear();
            for p in &mut self.pictures {
                p.thumb = None;
                p.failed = false;
            }
        }
        if self.themes.len() != art::THEMES.len() {
            self.themes = (0..art::THEMES.len()).map(|i| art::theme_thumb(i, tw, th)).collect();
        }
        let name = match &p.wallpaper {
            Wallpaper::Theme(i) => format!("{} wallpaper", art::THEMES[(*i).min(art::THEMES.len() - 1)].name),
            Wallpaper::Color(i) => format!("{} colour", art::COLORS[(*i).min(art::COLORS.len() - 1)].0),
            Wallpaper::Image(path) => picture::file_name(path).to_string(),
        };
        let clip = g.s.bounds();
        let rows = g.card_rows(&[th + m.p(24.0)]);
        let r = rows[0];
        let pv = Rect::new(r.x + m.p(12.0), r.y + m.p(12.0), tw, th);
        match &p.wallpaper {
            Wallpaper::Theme(i) => g.s.blit(&self.themes[(*i).min(self.themes.len() - 1)], pv.x, pv.y, clip),
            Wallpaper::Color(i) => g.s.fill(pv, art::COLORS[(*i).min(art::COLORS.len() - 1)].1 | 0xFF00_0000),
            Wallpaper::Image(path) => match self.pictures.iter().find(|q| &q.path == path).and_then(|q| q.thumb.as_ref()) {
                Some(t) => g.s.blit(t, pv.x, pv.y, clip),
                None => g.s.fill(pv, theme::get().control),
            },
        }
        g.s.rounded_border(pv, m.f(4.0), 1.0, rgba(0, 0, 0, 40));
        let tx = pv.right() + m.p(16.0);
        let nm = ui::ellipsize(Face::Bold, m.font, &name, r.right() - tx - m.p(12.0));
        font::draw(g.s, tx as f32, pv.y + m.p(18.0), Face::Bold, m.font, &nm, theme::get().text, clip);
        font::draw(g.s, tx as f32, pv.y + m.p(36.0), Face::Regular, m.small, "Fills the screen", theme::get().dim, clip);
        if let Some(e) = &self.picture_error {
            let e = ui::ellipsize(Face::Regular, m.small, e, r.right() - tx - m.p(12.0));
            font::draw(g.s, tx as f32, pv.y + m.p(54.0), Face::Regular, m.small, &e, RED, clip);
        }
        g.heading("Bramble wallpapers");
        let mut x = g.x;
        let mut y = g.y;
        for (i, t) in art::THEMES.iter().enumerate() {
            if i > 0 && i as i32 % cols == 0 {
                x = g.x;
                y += th + m.p(30.0);
            }
            let rr = Rect::new(x, y, tw, th);
            g.s.blit(&self.themes[i], rr.x, rr.y, clip);
            g.s.rounded_border(rr, m.f(4.0), 1.0, rgba(0, 0, 0, 30));
            if p.wallpaper == Wallpaper::Theme(i) {
                ring(g.s, m, rr, m.f(4.0));
            }
            draw_centered(g.s, rr.x + rr.w / 2, rr.bottom() + m.p(16.0), Face::Regular, m.small, t.name, theme::get().text, clip);
            self.hits.push((Rect::new(rr.x, rr.y, rr.w, rr.h + m.p(20.0)), Hit::Theme(i)));
            x += tw + gap;
        }
        g.y = y + th + m.p(30.0);
        g.heading("Colours");
        let sw = m.p(40.0);
        let sgap = ((g.w - art::COLORS.len() as i32 * sw) / (art::COLORS.len() as i32 - 1).max(1)).clamp(m.p(6.0), m.p(16.0));
        for (i, (name, c)) in art::COLORS.iter().enumerate() {
            let rr = Rect::new(g.x + i as i32 * (sw + sgap), g.y, sw, sw);
            g.s.rounded(rr, m.f(8.0), *c | 0xFF00_0000);
            g.s.rounded_border(rr, m.f(8.0), 1.0, rgba(0, 0, 0, 30));
            if p.wallpaper == Wallpaper::Color(i) {
                ring(g.s, m, rr, m.f(8.0));
                let _ = name;
            }
            self.hits.push((rr, Hit::Color(i)));
        }
        g.y += sw + m.p(16.0);
        g.heading("Your pictures");
        if self.pictures.is_empty() {
            g.note("Put PNG, JPEG, BMP or GIF pictures in Pictures in your home folder, or on a USB drive (at the top, or in Pictures, Wallpapers or DCIM). They show up here.");
            return;
        }
        let mut x = g.x;
        let mut y = g.y;
        for (i, pic) in self.pictures.iter().enumerate() {
            if i > 0 && i as i32 % cols == 0 {
                x = g.x;
                y += th + m.p(30.0);
            }
            let rr = Rect::new(x, y, tw, th);
            match &pic.thumb {
                Some(t) => g.s.blit(t, rr.x, rr.y, clip),
                None => {
                    g.s.rounded(rr, m.f(4.0), theme::get().control);
                    let msg = if pic.failed { "Can't open" } else { "Loading…" };
                    draw_centered(g.s, rr.x + rr.w / 2, rr.y + rr.h / 2 + m.p(4.0), Face::Regular, m.small, msg, theme::get().dim, clip);
                }
            }
            g.s.rounded_border(rr, m.f(4.0), 1.0, rgba(0, 0, 0, 30));
            if p.wallpaper == Wallpaper::Image(pic.path.clone()) {
                ring(g.s, m, rr, m.f(4.0));
            }
            let label = ui::ellipsize(Face::Regular, m.small, picture::file_name(&pic.path), tw);
            draw_centered(g.s, rr.x + rr.w / 2, rr.bottom() + m.p(16.0), Face::Regular, m.small, &label, theme::get().text, clip);
            if !pic.failed {
                self.hits.push((Rect::new(rr.x, rr.y, rr.w, rr.h + m.p(20.0)), Hit::Picture(pic.path.clone())));
            }
            x += tw + gap;
        }
        g.y = y + th + m.p(34.0);
    }
}

fn set_slider(pref: Pref, v: f32) {
    prefs::update(|p| match pref {
        Pref::DockSize => p.dock_size = v,
        Pref::MagnifySize => p.magnify_size = v,
        Pref::Tracking => p.tracking = v,
        Pref::DoubleClick => p.double_click = v,
        Pref::RepeatRate => p.repeat_rate = v,
        Pref::RepeatDelay => p.repeat_delay = v,
        Pref::TermSize => p.term_size = prefs::TERM_SIZE_MIN + v * (prefs::TERM_SIZE_MAX - prefs::TERM_SIZE_MIN),
        Pref::TermOpacity => p.term_opacity = prefs::TERM_OPACITY_MIN + v * (1.0 - prefs::TERM_OPACITY_MIN),
    });
}

fn draw_network(g: &mut Group) {
    let ifs = net::interfaces();
    if ifs.is_empty() {
        g.rows(&[row("No network interfaces", "")]);
    }
    for i in ifs.iter().take(3) {
        g.heading(&i.name);
        let (status, color) = match (i.up, i.addr) {
            (true, Some(_)) => ("Connected", rgb(52, 199, 89)),
            (true, None) => ("Waiting for an address", rgb(255, 204, 0)),
            _ => ("Cable or link down", rgb(255, 69, 58)),
        };
        let dns: Vec<String> = i.dns.iter().map(|d| net::show(*d)).collect();
        g.rows(&[
            ("Status".to_string(), status.to_string(), Some(color)),
            row("IP address", i.addr.map_or("—".to_string(), |(a, p)| format!("{}/{p}", net::show(a)))),
            row("Router", i.gateway.map_or("—".to_string(), net::show)),
            row("DNS", if dns.is_empty() { "—".to_string() } else { dns.join(", ") }),
            row("Hardware address", mac(i.mac)),
            row("Received / sent", format!("{} / {}", human(i.stats.rx_bytes), human(i.stats.tx_bytes))),
        ]);
    }
}

fn draw_about(g: &mut Group, info: &SysInfo) {
    let (used, size) = heap::usage();
    g.rows(&[
        row("Name", crate::shell::HOSTNAME),
        row("Board", info.board),
        row("Memory", format!("{} MB", info.ram >> 20)),
        row("Bramble version", env!("CARGO_PKG_VERSION")),
        row("Up for", uptime(info)),
    ]);
    g.heading("Kernel memory");
    g.rows(&[row("In use", format!("{} of {}", human(used as u64), human(size as u64)))]);
}

fn draw_displays(g: &mut Group, info: &SysInfo) {
    let m = g.m;
    g.rows(&[
        row("Resolution", format!("{} × {}", info.width, info.height)),
        row("Interface scale", format!("{}%", (m.s * 100.0 + 0.5) as u32)),
        row("Colour depth", "32-bit"),
    ]);
    g.heading("Text size in Terminal");
    g.rows(&[row("Bigger / smaller", "⌘+  /  ⌘−")]);
}


fn run_task(f: &UserForm, me: accounts::Account) -> Result<String, (String, bool)> {
    let saved = |r: Result<accounts::Saved, String>, done: String| match r {
        Ok(accounts::Saved::Card) => Ok(done),
        Ok(accounts::Saved::Memory) => Ok(format!("{done} There is no SD card, so this lasts until the next restart.")),
        Err(e) => Err((format!("Nothing was changed: {e}."), false)),
    };
    let new_password = |a: &str, b: &str| -> Result<String, (String, bool)> {
        if a != b {
            return Err(("The two new passwords differ.".to_string(), true));
        }
        accounts::new_hash(a.as_bytes()).map_err(|e| (format!("Choose another password: {e}."), true))
    };
    match f.task {
        UserTask::Password { name, own } => {
            if !own && !me.is_admin() {
                return Err(("Only root can set another user's password.".to_string(), false));
            }
            let (new, again) = if own { (&f.fields[1], &f.fields[2]) } else { (&f.fields[0], &f.fields[1]) };
            if own && accounts::login(name, f.fields[0].as_bytes()).is_none() {
                return Err(("That is not the current password.".to_string(), true));
            }
            let h = new_password(new, again)?;
            saved(accounts::change(|| accounts::set_hash(name, h)), format!("The password for {name} was changed."))
        }
        UserTask::Add => {
            if !me.is_admin() {
                return Err(("Only root can add users.".to_string(), false));
            }
            let name = f.fields[0].trim();
            if !accounts::valid_name(name) {
                return Err(("Use lower-case letters, digits, - and _ for the name, starting with a letter.".to_string(), true));
            }
            if accounts::find(name).is_some() {
                return Err((format!("There is already a user called {name}."), true));
            }
            let h = new_password(&f.fields[1], &f.fields[2])?;
            saved(accounts::change(|| accounts::add(name, h).map(|_| ())), format!("{name} was added, with the home folder /home/{name}."))
        }
        UserTask::Delete(name) => {
            if !me.is_admin() || me.name == name {
                return Err(("That account can't be deleted here.".to_string(), false));
            }
            saved(accounts::change(|| accounts::remove(name).map(|_| ())), format!("{name} was deleted. Their home folder is kept."))
        }
    }
}
