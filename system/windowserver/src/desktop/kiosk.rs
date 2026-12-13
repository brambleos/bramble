use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::{Alert, App, Cmd, Corners, Desktop, M, Mode, Shadow, client, prefs, theme, ui, wayland};
use crate::gfx::{Face, Mask, Rect, Surface, font, rgb};
use crate::input::{self, Mouse};
use crate::shell::proc::{self as procs, Event};
use crate::{accounts, sys, timer};
use bramble_draw::art;
use bramble_draw::ui::{draw_centered, wrap};

const HIDE_US: u64 = 3_000_000;
const QUICK_US: u64 = 30_000_000;
const CALM_AFTER: u32 = 3;
const FIRST_DELAY_US: u64 = 500_000;
const DELAY_MAX_US: u64 = 60_000_000;
const REVEAL_US: u64 = 10_000_000;
const PROMPT_IDLE_US: u64 = 60_000_000;
const WINDOWLESS_US: u64 = 30_000_000;
const WAYLAND_WINDOWLESS_US: u64 = 300_000_000;
const BRIDGE_WAIT_US: u64 = 10_000_000;
const BRIDGE_POLL_US: u64 = 100_000;
const NAME_MAX: usize = 32;
const SECRET_MAX: usize = 128;
const ALT: u8 = 0x44;
const BLACK: u32 = rgb(0, 0, 0);
const WHITE: u32 = rgb(255, 255, 255);
const GREY: u32 = rgb(170, 170, 170);
const RED: u32 = rgb(215, 0, 21);
const EAGAIN: i64 = -11;
const EPERM: i64 = -1;

fn value<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.strip_prefix('\t'))).unwrap_or("")
}

fn wipe(s: &mut String) {
    unsafe { s.as_bytes_mut().fill(0) };
    s.clear();
}

struct Prompt {
    name: String,
    password: String,
    focus: usize,
    message: Option<String>,
    touched: u64,
    look: (bool, u32),
    fields: [Rect; 2],
}

pub struct Kiosk {
    app: String,
    title: String,
    args: Vec<String>,
    wayland: bool,
    bridge: Option<u32>,
    bridge_at: u64,
    bridge_ready: bool,
    screen_on: bool,
    sleep_us: u64,
    proc: Option<u32>,
    windowless: Option<u64>,
    started_at: u64,
    waiting: Option<u64>,
    quick: u32,
    restarts: u32,
    calm: bool,
    shown: Vec<u32>,
    placed: Vec<(u32, u64)>,
    hidden: Vec<u32>,
    on_screen: bool,
    last_input: u64,
    last_move: u64,
    pointer: bool,
    asleep: bool,
    prompt: Option<Prompt>,
    status: String,
    logo: Surface,
    normal: Option<(Corners, Shadow, Shadow)>,
}

impl Kiosk {
    fn new(text: &str, m: &M) -> Kiosk {
        let size = m.p(84.0);
        let mut logo = Surface::new(size, size, 0);
        art::mark(&mut logo, 0.0, 0.0, size as f32, art::Look::Mono(WHITE));
        let now = timer::now();
        Kiosk {
            app: value(text, "app").to_string(),
            title: value(text, "title").to_string(),
            args: text.lines().filter_map(|l| l.strip_prefix("arg\t")).map(String::from).collect(),
            wayland: value(text, "wayland") == "1",
            bridge: None,
            bridge_at: now,
            bridge_ready: false,
            screen_on: value(text, "screen") != "0",
            sleep_us: value(text, "sleep").parse::<u64>().unwrap_or(600).max(5) * 1_000_000,
            proc: None,
            windowless: None,
            started_at: now,
            waiting: Some(now),
            quick: 0,
            restarts: 0,
            calm: false,
            shown: Vec::new(),
            placed: Vec::new(),
            hidden: Vec::new(),
            on_screen: false,
            last_input: now,
            last_move: now,
            pointer: true,
            asleep: false,
            prompt: None,
            status: String::new(),
            logo,
            normal: None,
        }
    }

    fn delay(&self) -> u64 {
        (FIRST_DELAY_US << self.quick.saturating_sub(1).min(16)).min(DELAY_MAX_US)
    }
}

fn pointer(on: bool) {
    sys::call(sys::WS_CURSOR, [sys::C_SHOW, u64::from(on), 0, 0, 0, 0]);
}

impl Desktop {
    pub(super) fn kiosk_start(&mut self) -> bool {
        let text = sys::text(sys::WS_LOGIN, sys::L_KIOSK, [0; 3]).unwrap_or_default();
        if value(&text, "active") != "1" {
            let why = value(&text, "why");
            if !why.is_empty() {
                crate::println!("kiosk: not used this start: {why}");
            }
            return false;
        }
        let user = match accounts::current() {
            Some(u) => u,
            None => {
                let r = sys::call(sys::WS_LOGIN, [sys::L_AUTO, 0, 0, 0, 0, 0]);
                match accounts::current() {
                    Some(u) if r >= 0 => u,
                    _ => {
                        crate::println!("kiosk: the automatic login failed ({r}); showing the login window");
                        return false;
                    }
                }
            }
        };
        let mut k = Kiosk::new(&text, &self.m);
        k.normal = Some((core::mem::replace(&mut self.corners, Corners::new(0.0)), core::mem::replace(&mut self.shadow_active, Shadow::new(0.0, &[(0, 0, 0)])), core::mem::replace(&mut self.shadow_inactive, Shadow::new(0.0, &[(0, 0, 0)]))));
        crate::println!(
            "kiosk: {} runs {} full screen{}{}",
            user.name,
            k.title,
            if k.wayland { " through the Wayland bridge" } else { "" },
            if k.args.is_empty() { String::new() } else { format!(" with {}", k.args.join(" ")) }
        );
        self.kiosk = Some(Box::new(k));
        self.user = Some(user);
        self.desk = None;
        self.desk_sel = None;
        self.mode = Mode::Desktop;
        self.menubar = Surface { w: 0, h: 0, px: Vec::new() };
        self.dock_surface = Surface { w: 0, h: 0, px: Vec::new() };
        self.menubar_dirty = false;
        self.dock_dirty = false;
        self.full_damage();
        let a = self.screen;
        sys::call(sys::WS_RELAY, [sys::R_GEOMETRY, self.m.s.to_bits() as u64, (u64::from(a.x as u32) << 32) | u64::from(a.y as u32), (u64::from(a.w as u32) << 32) | u64::from(a.h as u32), 0, 0]);
        true
    }

    pub(super) fn kiosk_ended(&mut self, id: u32, status: i32) {
        let Some(k) = self.kiosk.as_mut() else { return };
        if k.bridge == Some(id) {
            k.bridge = None;
            k.bridge_ready = false;
            crate::println!("kiosk: the Wayland bridge ended with status {status}; it starts again with {}", k.title);
            if let Some(pid) = k.proc
                && let Some(p) = self.procs.iter().find(|p| p.id == pid)
            {
                p.kill(1);
            }
            return;
        }
        if k.proc != Some(id) {
            return;
        }
        let now = timer::now();
        let ran = timer::ticks_to_us(now.saturating_sub(k.started_at));
        k.proc = None;
        k.quick = if ran < QUICK_US { k.quick + 1 } else { 1 };
        k.restarts += 1;
        k.calm |= k.quick >= CALM_AFTER;
        let delay = k.delay();
        k.waiting = Some(now + timer::us_to_ticks(delay));
        k.on_screen = false;
        crate::println!(
            "kiosk: {} ended with status {status} after {} s; starting it again in {:.1} s (restart {}, {} in a row){}",
            k.title,
            ran / 1_000_000,
            delay as f32 / 1e6,
            k.restarts,
            k.quick,
            if k.calm { "; showing the restarting screen" } else { "" }
        );
        self.full_damage();
    }

    fn kiosk_bridge(&mut self, now: u64) -> Result<bool, i64> {
        let socket = format!("/run/user/{}/wayland-0", self.user.map_or(0, |u| u.uid));
        let Some(k) = self.kiosk.as_mut() else { return Ok(false) };
        if k.bridge.is_none() {
            let _ = std::fs::remove_file(&socket);
            let path = wayland::PATH;
            let r = sys::call(sys::WS_RELAY, [sys::R_LAUNCH, path.as_ptr() as u64, path.len() as u64, 0, 0, 0]);
            if r < 0 {
                return Err(r);
            }
            k.bridge = Some(r as u32);
            k.bridge_at = now;
            k.bridge_ready = false;
            crate::println!("kiosk: started the Wayland bridge for {} (process {r})", k.title);
            return Ok(false);
        }
        if k.bridge_ready {
            return Ok(true);
        }
        let waited = timer::ticks_to_us(now.saturating_sub(k.bridge_at));
        let listening = std::fs::metadata(&socket).is_ok();
        if listening || waited > BRIDGE_WAIT_US {
            k.bridge_ready = true;
            crate::println!("kiosk: the Wayland bridge {} after {} ms", if listening { "is listening" } else { "has not been seen listening; going on" }, waited / 1000);
        }
        Ok(k.bridge_ready)
    }

    fn kiosk_failed(&mut self, now: u64, why: &str) {
        let Some(k) = self.kiosk.as_mut() else { return };
        k.quick += 1;
        k.restarts += 1;
        k.calm |= k.quick >= CALM_AFTER;
        let delay = k.delay();
        k.waiting = Some(now + timer::us_to_ticks(delay));
        crate::println!("kiosk: {} could not start ({why}); trying again in {:.1} s", k.title, delay as f32 / 1e6);
        self.full_damage();
    }

    fn kiosk_launch(&mut self, now: u64) {
        if self.kiosk.as_ref().is_some_and(|k| k.wayland) {
            match self.kiosk_bridge(now) {
                Ok(true) => {}
                Ok(false) => {
                    if let Some(k) = self.kiosk.as_mut() {
                        k.waiting = Some(now + timer::us_to_ticks(BRIDGE_POLL_US));
                    }
                    return;
                }
                Err(r) => {
                    self.kiosk_failed(now, &format!("the Wayland bridge could not start: {r}"));
                    return;
                }
            }
        }
        let Some(k) = self.kiosk.as_mut() else { return };
        k.waiting = None;
        k.started_at = now;
        let path = k.app.clone();
        let joined = k.args.join("\n");
        let r = sys::call(sys::WS_RELAY, [sys::R_LAUNCH, path.as_ptr() as u64, path.len() as u64, joined.as_ptr() as u64, if k.args.is_empty() { 0 } else { joined.len() as u64 }, 0]);
        if r >= 0 {
            k.proc = Some(r as u32);
            crate::println!("kiosk: started {} (process {r})", k.title);
            return;
        }
        self.kiosk_failed(now, &r.to_string());
    }

    fn kiosk_watch(&mut self, now: u64) {
        let has = self.windows.iter().any(|w| matches!(&w.app, App::Client(c) if self.kiosk_owner(c.proc)));
        let Some(k) = self.kiosk.as_mut() else { return };
        let Some(pid) = k.proc else {
            k.windowless = None;
            return;
        };
        if has {
            k.windowless = None;
            return;
        }
        let limit = if k.wayland { WAYLAND_WINDOWLESS_US } else { WINDOWLESS_US };
        let since = *k.windowless.get_or_insert(now);
        if timer::ticks_to_us(now.saturating_sub(since)) < limit {
            return;
        }
        k.windowless = Some(now);
        crate::println!("kiosk: {} has shown no window for {} s; quitting it so it starts again", k.title, limit / 1_000_000);
        if let Some(p) = self.procs.iter().find(|p| p.id == pid) {
            p.kill(1);
        }
    }

    fn kiosk_owner(&self, pid: u32) -> bool {
        let Some(k) = &self.kiosk else { return false };
        Some(pid) == k.proc || (k.wayland && k.proc.is_some() && Some(pid) == k.bridge)
    }

    pub(super) fn kiosk_tick(&mut self, now: u64) {
        let Some(k) = self.kiosk.as_mut() else { return };
        if k.prompt.is_some() && self.alert.is_none() {
            self.kiosk_close_prompt("cancelled");
        }
        self.kiosk_prompt_tick(now);
        let Some(k) = self.kiosk.as_mut() else { return };
        if k.proc.is_none() && k.waiting.is_some_and(|t| now >= t) {
            self.kiosk_launch(now);
        }
        self.kiosk_watch(now);
        let screen = self.screen;
        let mut fix = Vec::new();
        let mut damage = false;
        if let Some(k) = self.kiosk.as_mut()
            && !k.screen_on
            && !k.asleep
            && k.prompt.is_none()
            && timer::ticks_to_us(now.saturating_sub(k.last_input)) > k.sleep_us
        {
            k.asleep = true;
            damage = true;
            crate::println!("kiosk: picture off after {} s without input", k.sleep_us / 1_000_000);
        }
        let ids: Vec<(u32, Option<u32>)> = self.windows.iter().map(|w| (w.id, match &w.app { App::Client(c) => Some(c.proc) })).collect();
        for (id, pid) in ids {
            let mine = pid.is_some_and(|p| self.kiosk_owner(p));
            let Some(i) = self.index(id) else { continue };
            let Some(k) = self.kiosk.as_mut() else { return };
            let w = &mut self.windows[i];
            if !mine {
                if !w.minimized {
                    w.minimized = true;
                    damage = true;
                }
                if !k.hidden.contains(&id) {
                    k.hidden.push(id);
                    crate::println!("kiosk: hid window {id}, which is not {}'s", k.title);
                }
                continue;
            }
            if let App::Client(c) = &mut w.app
                && !c.bare
            {
                c.bare = true;
                w.redraw = true;
            }
            if w.frame != screen {
                fix.push(id);
            }
            let placed = match k.placed.iter().find(|p| p.0 == id) {
                Some(p) => p.1,
                None => {
                    k.placed.push((id, now));
                    now
                }
            };
            let drawn = matches!(&w.app, App::Client(c) if c.shared.size() == Some((screen.w, screen.h)));
            if !k.shown.contains(&id) && (drawn || timer::ticks_to_us(now.saturating_sub(placed)) > REVEAL_US) {
                k.shown.push(id);
                damage = true;
                if !k.on_screen {
                    k.on_screen = true;
                    k.calm = false;
                    crate::println!("kiosk: {} is on the screen ({}x{}{})", k.title, screen.w, screen.h, if drawn { "" } else { ", not yet drawn at full size" });
                }
            }
            let hide = k.asleep || !k.shown.contains(&id);
            if w.minimized != hide {
                w.minimized = hide;
                damage = true;
            }
        }
        let windows = &self.windows;
        if let Some(k) = self.kiosk.as_mut() {
            k.placed.retain(|p| windows.iter().any(|w| w.id == p.0));
            k.shown.retain(|s| windows.iter().any(|w| w.id == *s));
            k.hidden.retain(|s| windows.iter().any(|w| w.id == *s));
        }
        for id in fix {
            self.set_frame(id, screen);
            damage = true;
        }
        let Some(k) = self.kiosk.as_mut() else { return };
        if k.pointer && k.prompt.is_none() && timer::ticks_to_us(now.saturating_sub(k.last_move)) > HIDE_US {
            k.pointer = false;
            pointer(false);
            if sys::qemu() {
                crate::println!("kiosk: pointer hidden");
            }
        }
        let status = if !k.calm || k.on_screen {
            String::new()
        } else if let Some(t) = k.waiting {
            let left = timer::ticks_to_us(t.saturating_sub(now)).div_ceil(1_000_000);
            if left > 1 { format!("{} stopped. Starting it again in {left} seconds.", k.title) } else { format!("Starting {}…", k.title) }
        } else {
            format!("Starting {}…", k.title)
        };
        if status != k.status {
            k.status = status;
            damage = true;
        }
        if damage {
            self.full_damage();
        }
    }

    fn kiosk_wake(&mut self, now: u64) -> bool {
        let Some(k) = self.kiosk.as_mut() else { return false };
        k.last_input = now;
        if !k.asleep {
            return false;
        }
        k.asleep = false;
        crate::println!("kiosk: picture back on");
        self.full_damage();
        true
    }

    pub(super) fn kiosk_paint(&self, back: &mut Surface, r: Rect) -> bool {
        let Some(k) = &self.kiosk else { return false };
        back.fill(r, BLACK);
        if k.asleep {
            return true;
        }
        let m = &self.m;
        let (w, h) = (self.screen.w, self.screen.h);
        let size = k.logo.w;
        let top = h / 2 - size;
        back.blit(&k.logo, (w - size) / 2, top, r);
        if k.status.is_empty() {
            return true;
        }
        let title = top + size + m.p(44.0);
        draw_centered(back, w / 2, title, Face::Bold, m.f(17.0), "Restarting", WHITE, r);
        draw_centered(back, w / 2, title + m.p(26.0), Face::Regular, m.small, &k.status, GREY, r);
        true
    }

    pub(super) fn kiosk_quiet(&self, what: &str) -> bool {
        if self.kiosk.is_none() {
            return false;
        }
        crate::println!("kiosk: kept off the screen: {what}");
        true
    }

    pub(super) fn kiosk_next(&self, now: u64) -> Option<u64> {
        let k = self.kiosk.as_ref()?;
        let tick = now + timer::us_to_ticks(250_000);
        let mut t = k.waiting.map(|w| w.max(now));
        if k.pointer || k.prompt.is_some() || !k.on_screen || !k.status.is_empty() {
            t = Some(t.map_or(tick, |v| v.min(tick)));
        }
        t
    }

    pub(super) fn kiosk_mouse(&mut self, e: Mouse, now: u64) -> bool {
        let Some(k) = self.kiosk.as_mut() else { return false };
        let moved = e.dx != 0 || e.dy != 0;
        let changed = e.buttons ^ self.buttons;
        if moved {
            self.mx = e.x as f32;
            self.my = e.y as f32;
            k.last_move = now;
            if !k.pointer {
                k.pointer = true;
                pointer(true);
                if sys::qemu() {
                    crate::println!("kiosk: pointer shown");
                }
            }
        }
        let prompt = k.prompt.is_some();
        if (moved || changed != 0 || e.wheel != 0) && self.kiosk_wake(now) {
            self.buttons = e.buttons;
            return true;
        }
        self.buttons = e.buttons;
        let (x, y) = (self.mx as i32, self.my as i32);
        if prompt {
            if changed & 1 != 0 && e.buttons & 1 != 0 {
                self.kiosk_prompt_click(x, y, now);
            }
            return true;
        }
        let Some(i) = self.windows.iter().rposition(|w| !w.hidden() && w.frame.contains(x, y)) else { return true };
        let (id, f) = (self.windows[i].id, self.windows[i].frame);
        let App::Client(c) = &self.windows[i].app;
        let pid = c.proc;
        let (lx, ly) = (x - f.x, y - f.y);
        if moved {
            self.send(pid, Event { kind: procs::EV_MOVE, window: id, x: lx, y: ly, a: u32::from(e.buttons & 1 != 0), ..Event::default() });
        }
        if e.wheel != 0 {
            let wheel = if self.prefs.natural { -e.wheel } else { e.wheel };
            self.send(pid, Event { kind: procs::EV_WHEEL, window: id, x: lx, y: ly, d: wheel, ..Event::default() });
        }
        if changed & 1 != 0 {
            if e.buttons & 1 != 0 {
                let double = now.saturating_sub(self.last_click.0) < timer::us_to_ticks(prefs::double_click_us(&self.prefs)) && (x - self.last_click.1).abs() < self.m.p(5.0) && (y - self.last_click.2).abs() < self.m.p(5.0);
                self.last_click = (now, x, y);
                self.send(pid, Event { kind: procs::EV_DOWN, window: id, x: lx, y: ly, a: 1, b: client::mods(), c: if double { 2 } else { 1 }, ..Event::default() });
            } else {
                self.send(pid, Event { kind: procs::EV_UP, window: id, x: lx, y: ly, a: 1, b: client::mods(), ..Event::default() });
            }
        }
        if changed & 2 != 0 && e.buttons & 2 != 0 {
            self.send(pid, Event { kind: procs::EV_DOWN, window: id, x: lx, y: ly, a: 2, b: client::mods(), c: 1, ..Event::default() });
            self.send(pid, Event { kind: procs::EV_UP, window: id, x: lx, y: ly, a: 2, b: client::mods(), ..Event::default() });
        }
        true
    }

    pub(super) fn kiosk_key(&mut self, b: u8, now: u64) -> bool {
        if self.kiosk.is_none() {
            return false;
        }
        if self.kiosk_wake(now) {
            return true;
        }
        let Some(p) = self.kiosk.as_mut().and_then(|k| k.prompt.as_mut()) else { return false };
        p.touched = now;
        match (self.esc, b) {
            (0, 0x1B) => {
                self.esc = 1;
                return true;
            }
            (1, b'[') | (1, b'O') => {
                self.esc = 2;
                return true;
            }
            (2, 0x40..=0x7E) => {
                self.esc = 0;
                return true;
            }
            (2, _) => return true,
            (1, _) => {
                self.esc = 0;
                self.kiosk_close_prompt("cancelled");
                return true;
            }
            _ => {}
        }
        let field = if p.focus == 0 { &mut p.name } else { &mut p.password };
        match b {
            b'\r' | b'\n' => {
                self.kiosk_submit(now);
                return true;
            }
            b'\t' => p.focus = 1 - p.focus,
            0x7F | 0x08 => {
                field.pop();
            }
            0x15 => wipe(field),
            0x20..=0x7E if p.focus == 0 && field.len() < NAME_MAX => field.push(b as char),
            0x20..=0x7E if p.focus == 1 && field.len() < SECRET_MAX => field.push(b as char),
            _ => return true,
        }
        p.message = None;
        self.kiosk_render_prompt();
        true
    }

    pub(super) fn kiosk_shortcut(&mut self, c: u8) -> bool {
        if self.kiosk.is_none() {
            return false;
        }
        let now = timer::now();
        if self.kiosk_wake(now) {
            return true;
        }
        let mods = input::modifiers();
        if c == b'k' && mods & input::CTRL != 0 && mods & ALT != 0 {
            self.kiosk_open_prompt(now);
            return true;
        }
        if self.kiosk.as_ref().is_some_and(|k| k.prompt.is_some()) || matches!(c, b'w' | b'q' | b'Q' | b'm' | b'h' | b'H' | b',' | b' ' | b'\t' | b'`' | b'l') {
            return true;
        }
        self.client_shortcut(c);
        true
    }

    fn kiosk_open_prompt(&mut self, now: u64) {
        let Some(k) = self.kiosk.as_mut() else { return };
        if k.prompt.is_some() {
            return;
        }
        k.last_move = now;
        if !k.pointer {
            k.pointer = true;
            pointer(true);
        }
        let name = accounts::list().1.iter().find(|a| a.admin).map(|a| a.name.to_string()).unwrap_or_default();
        k.prompt = Some(Prompt { name, password: String::new(), focus: 1, message: None, touched: now, look: (false, 0), fields: [Rect::default(); 2] });
        crate::println!("kiosk: asking for an administrator's password to leave kiosk mode");
        self.kiosk_render_prompt();
    }

    fn kiosk_close_prompt(&mut self, why: &str) {
        let Some(k) = self.kiosk.as_mut() else { return };
        let Some(mut p) = k.prompt.take() else { return };
        wipe(&mut p.password);
        k.last_move = timer::now();
        crate::println!("kiosk: password prompt {why}");
        self.close_alert();
    }

    fn kiosk_prompt_tick(&mut self, now: u64) {
        let Some(p) = self.kiosk.as_ref().and_then(|k| k.prompt.as_ref()) else { return };
        if timer::ticks_to_us(now.saturating_sub(p.touched)) > PROMPT_IDLE_US {
            self.kiosk_close_prompt("closed after a minute without input");
            return;
        }
        if p.look != (theme::get().dark, prefs::accent()) {
            self.kiosk_render_prompt();
        }
    }

    fn kiosk_render_prompt(&mut self) {
        let m = self.m;
        let screen = self.screen;
        let Some(p) = self.kiosk.as_mut().and_then(|k| k.prompt.as_mut()) else { return };
        let t = theme::get();
        p.look = (t.dark, prefs::accent());
        let w = m.p(300.0);
        let pad = m.p(16.0);
        let icon = m.p(48.0);
        let title = "Leave kiosk mode";
        let note = "Enter an administrator's name and password. The desktop opens until the next restart.";
        let lines = wrap(note, Face::Regular, m.small, w - 2 * pad);
        let field_h = m.p(26.0);
        let button_h = m.p(28.0);
        let message_h = if p.message.is_some() { m.p(18.0) } else { 0 };
        let h = pad + icon + m.p(14.0) + m.p(17.0) + m.p(6.0) + lines.len() as i32 * m.p(15.0) + m.p(12.0) + 2 * (field_h + m.p(8.0)) + message_h + m.p(8.0) + button_h + pad;
        let mut s = Surface::new(w, h, 0);
        let b = s.bounds();
        s.rounded(b, m.f(12.0), t.alert);
        s.rounded_border(b, m.f(12.0), 1.0, t.menu_border);
        let clip = s.bounds();
        art::mark(&mut s, ((w - icon) / 2) as f32, pad as f32, icon as f32, if t.dark { art::Look::Dark } else { art::Look::Light });
        let mut y = pad + icon + m.p(14.0) + m.p(12.0);
        draw_centered(&mut s, w / 2, y, Face::Bold, m.font, title, t.text, clip);
        y += m.p(17.0) + m.p(4.0);
        for l in &lines {
            draw_centered(&mut s, w / 2, y, Face::Regular, m.small, l, t.text, clip);
            y += m.p(15.0);
        }
        y += m.p(6.0);
        let label_w = m.p(70.0);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        for (i, label) in ["Name", "Password"].iter().enumerate() {
            let r = Rect::new(pad + label_w, y, w - 2 * pad - label_w, field_h);
            font::draw(&mut s, pad as f32, y + (field_h + asc - desc) / 2, Face::Regular, m.font, label, t.text, clip);
            let text = if i == 0 { p.name.as_str() } else { p.password.as_str() };
            ui::text_field(&mut s, &m, r, text, if i == 0 { "Name" } else { "Required" }, p.focus == i, i == 1);
            p.fields[i] = r;
            y += field_h + m.p(8.0);
        }
        if let Some(msg) = &p.message {
            draw_centered(&mut s, w / 2, y + m.p(10.0), Face::Regular, m.small, msg, RED, clip);
            y += message_h;
        }
        y += m.p(8.0);
        let bw = (w - 2 * pad - m.p(8.0)) / 2;
        let buttons = [Rect::new(pad, y, bw, button_h), Rect::new(w - pad - bw, y, bw, button_h)];
        ui::button(&mut s, &m, buttons[0], "Cancel", false);
        ui::button(&mut s, &m, buttons[1], "Unlock", true);
        let rect = Rect::new((screen.w - w) / 2, (screen.h - h) / 2 - screen.h / 10, w, h);
        let blur = m.p(16.0);
        let old = self.alert.as_ref().map(|a| a.rect);
        self.alert = Some(Alert {
            rect,
            surface: s,
            shadow: Mask::shadow(w, h, m.f(12.0), blur, 90),
            buttons,
            confirm: Cmd::Nothing,
            title: String::from(title),
            message: String::from(note),
            ok: "Unlock",
            hover: None,
            single: false,
        });
        for r in old.into_iter().chain([rect]) {
            self.add_damage(Rect::new(r.x - 2 * blur, r.y - 2 * blur, r.w + 4 * blur, r.h + 4 * blur + m.p(8.0)));
        }
    }

    fn kiosk_prompt_click(&mut self, x: i32, y: i32, now: u64) {
        let Some(a) = &self.alert else { return };
        let (ox, oy) = (a.rect.x, a.rect.y);
        let buttons = a.buttons;
        let Some(p) = self.kiosk.as_mut().and_then(|k| k.prompt.as_mut()) else { return };
        p.touched = now;
        if buttons[0].offset(ox, oy).contains(x, y) {
            self.kiosk_close_prompt("cancelled");
        } else if buttons[1].offset(ox, oy).contains(x, y) {
            self.kiosk_submit(now);
        } else if let Some(i) = p.fields.iter().position(|f| f.offset(ox, oy).contains(x, y)) {
            p.focus = i;
            self.kiosk_render_prompt();
        }
    }

    fn kiosk_submit(&mut self, now: u64) {
        let Some(p) = self.kiosk.as_mut().and_then(|k| k.prompt.as_mut()) else { return };
        let (name, password) = (p.name.clone(), p.password.clone());
        let r = sys::call(sys::WS_LOGIN, [sys::L_ESCAPE, name.as_ptr() as u64, name.len() as u64, password.as_ptr() as u64, password.len() as u64, 0]);
        if r == 0 {
            self.kiosk_leave(name, password, now);
            return;
        }
        let mut password = password;
        wipe(&mut password);
        let Some(p) = self.kiosk.as_mut().and_then(|k| k.prompt.as_mut()) else { return };
        wipe(&mut p.password);
        p.message = Some(String::from(match r {
            EAGAIN => "Wait a moment, then try again.",
            EPERM => "Only an administrator can leave kiosk mode.",
            _ => "Incorrect name or password.",
        }));
        crate::println!("kiosk: leaving kiosk mode was refused ({r})");
        self.kiosk_render_prompt();
    }

    fn kiosk_leave(&mut self, name: String, mut password: String, now: u64) {
        let Some(mut k) = self.kiosk.take() else { return };
        if let Some(mut p) = k.prompt.take() {
            wipe(&mut p.password);
        }
        if let Some((corners, active, inactive)) = k.normal.take() {
            self.corners = corners;
            self.shadow_active = active;
            self.shadow_inactive = inactive;
        }
        pointer(true);
        self.close_alert();
        crate::println!("kiosk: {name} left kiosk mode; opening the desktop");
        self.log_out();
        self.procs.retain(|p| Some(p.id) != k.bridge);
        if let Mode::Login(l) = &mut self.mode
            && let Some(i) = l.accounts.iter().position(|a| a.name == name)
        {
            l.selected = i;
            l.field.push_str(&password);
        }
        wipe(&mut password);
        self.submit_login(now);
        self.menubar_dirty = true;
        self.dock_dirty = true;
        self.full_damage();
    }
}
