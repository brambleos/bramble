//! WireGuard: the tunnel manager.
//!
//! The window lists the tunnels this machine knows, says what each one is
//! doing, and lets you turn it on or off, import a configuration, edit one,
//! delete one, or have it connect at boot. Nothing the app does is privileged:
//! every action runs one short command through `sudo` against the
//! `wireguardctl` helper, and the app then reads the plain file the helper
//! writes (/var/run/wireguard/ui). Private keys are never shown, never typed, and
//! never pass through a command line or a log.
//!
//! "WireGuard" is a registered trademark of Jason A. Donenfeld. This app is
//! not his and does not carry his mark; it has its own — a hexagon with a
//! keyhole — and it speaks the public WireGuard protocol through the
//! BSD-3-Clause boringtun crate.

use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

use bramble_draw::metrics::M;
use bramble_draw::ui::{self, Group, row};
use bramble_draw::{Face, Rect, Surface, font, rgb, theme, with_alpha};
use bramble_gui::sudo;
use bramble_gui::window::{self, BATCH_MAX, CMD, Event, FULL, Key, Menu, MenuItem, Wake, Window};

const SIDE: f32 = 220.0;
const GREEN: u32 = rgb(52, 199, 89);
const GREY: u32 = rgb(142, 142, 147);
const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];

const UI_FILE: &str = "/var/run/wireguard/ui";
const HELPER_WAYS: [&str; 3] = ["/usr/bin/wireguardctl", "/Applications/wireguardctl.app", "/System/Library/CoreServices/wireguardctl.app"];
const TRADEMARK: &str = "WireGuard® is a registered trademark of Jason A. Donenfeld.";
const ABOUT: &str = "Tunnels are carried by boringtun (BSD-3-Clause). This app is not an official WireGuard app.";

const MENU_ABOUT: u32 = 1;
const MENU_IMPORT: u32 = 2;
const MENU_NEW: u32 = 3;
const MENU_REFRESH: u32 = 4;
const MENU_QUIT: u32 = 5;
const MENU_EDIT: u32 = 6;
const MENU_DELETE: u32 = 7;
const MENU_CONNECT: u32 = 8;

/// Import rows are fields too, offset so the two sheets share one verb.
const PICKED: usize = 10000;

#[derive(Clone, PartialEq)]
struct Tunnel {
    name: String,
    running: bool,
    boot: bool,
    config_ok: bool,
    handshake: i64,
    rx: u64,
    tx: u64,
    endpoint: String,
    listen: String,
    address: String,
    allowed: usize,
}

impl Tunnel {
    fn new(name: &str) -> Tunnel {
        Tunnel {
            name: name.to_string(),
            running: false,
            boot: false,
            config_ok: true,
            handshake: -1,
            rx: 0,
            tx: 0,
            endpoint: String::new(),
            listen: String::new(),
            address: String::new(),
            allowed: 0,
        }
    }
}

#[derive(Clone, PartialEq)]
enum Act {
    Select(usize),
    Toggle(bool),
    Boot(bool),
    Import(String),
    AskImport,
    New,
    Edit,
    Delete,
    Save,
    Cancel,
    Go,
    Field(usize),
    DeleteNow,
}

struct Form {
    /// "new" or "edit", so the buttons and the verb match the sheet.
    kind: &'static str,
    name: String,
    labels: Vec<&'static str>,
    values: Vec<String>,
    cursor: usize,
    boot: bool,
}

const FORM_FIELDS: [&str; 8] =
    ["Address", "DNS", "Listen port", "Endpoint", "Peer public key", "Allowed IPs", "Keepalive", "Private key"];

impl Form {
    fn edit(name: &str, conf: &str, boot: bool) -> Form {
        let mut values = vec![String::new(); FORM_FIELDS.len()];
        values[7] = String::from("(kept)");
        for line in conf.lines() {
            let Some((key, value)) = line.trim().split_once('=') else { continue };
            let value = value.trim();
            match key.trim() {
                "Address" => values[0] = value.to_string(),
                "DNS" => values[1] = value.to_string(),
                "ListenPort" => values[2] = value.to_string(),
                "Endpoint" => values[3] = value.to_string(),
                "PublicKey" => values[4] = value.to_string(),
                "AllowedIPs" => values[5] = value.to_string(),
                "PersistentKeepalive" => values[6] = value.to_string(),
                _ => {}
            }
        }
        Form { kind: "edit", name: name.to_string(), labels: FORM_FIELDS.to_vec(), values, cursor: 0, boot }
    }

    fn new(name: &str) -> Form {
        Form {
            kind: "new",
            name: name.to_string(),
            labels: FORM_FIELDS.to_vec(),
            values: vec![
                String::from("10.8.0.2/24"),
                String::from("8.8.8.8, 8.8.4.4"),
                String::new(),
                String::new(),
                String::new(),
                String::from("0.0.0.0/0, ::/0"),
                String::from("25"),
                String::from("(generated)"),
            ],
            cursor: 3,
            boot: true,
        }
    }

    fn value(&self, label: &str) -> &str {
        self.labels.iter().position(|l| *l == label).map_or("", |i| self.values[i].as_str())
    }
}

enum Sheet {
    None,
    Message { title: String, text: String },
    Confirm { title: String, text: String, act: Act },
    About,
    /// The command itself is kept so the Continue button can run it with the
    /// password that arrives.
    Ask { act: &'static str, command: String, field: sudo::Field },
    Run { label: String, command: String, job: sudo::Job },
    Import { files: Vec<String>, picked: Option<usize> },
    Form(Form),
}

struct App {
    /// The palette was chosen on the command line, so the desktop's is not followed.
    fixed: bool,
    active: bool,
    tunnels: Vec<Tunnel>,
    sel: Option<usize>,
    sheet: Sheet,
    pressed: Option<Act>,
    hits: Vec<(Rect, Act)>,
    looked: Instant,
    /// Sudo has answered for this process at least once.
    unlocked: bool,
}

impl App {
    fn new(fixed: bool) -> App {
        App { fixed, active: true, tunnels: Vec::new(), sel: None, sheet: Sheet::None, pressed: None, hits: Vec::new(), looked: Instant::now(), unlocked: false }
    }

    fn chosen(&self) -> Option<&Tunnel> {
        self.sel.and_then(|i| self.tunnels.get(i))
    }

    fn helper() -> &'static str {
        HELPER_WAYS.iter().find(|p| std::path::Path::new(p).exists()).map_or(HELPER_WAYS[0], |p| *p)
    }

    fn uid() -> u32 {
        std::env::var("HOME").ok().and_then(|h| std::fs::metadata(h).ok()).map(|m| m.uid()).unwrap_or(0)
    }

    /// Start `command` through sudo. The password it carries, if any, comes
    /// from an open Ask sheet's field and is wiped by the job once given.
    fn run(&mut self, label: &'static str, command: String) {
        let password = match std::mem::replace(&mut self.sheet, Sheet::None) {
            Sheet::Ask { field, .. } => field.text().to_string(),
            _ => String::new(),
        };
        let line = self.command_line(&command);
        let job = sudo::Job::start(label, &line, &password);
        self.sheet = Sheet::Run { label: String::from(label), command, job };
    }

    fn command_line(&self, args: &str) -> String {
        format!("sudo {} {args}", App::helper())
    }

    fn status(&mut self) {
        if self.busy() {
            return;
        }
        self.run("status", String::from("status"));
    }

    fn busy(&self) -> bool {
        matches!(self.sheet, Sheet::Run { .. })
    }

    fn tick_if_idle(&mut self) -> bool {
        if matches!(self.sheet, Sheet::None) {
            self.status();
            return true;
        }
        false
    }

    /// Read the file the helper writes. It is the only place the truth lives.
    fn read_status_file(&mut self) -> bool {
        let Ok(text) = std::fs::read_to_string(UI_FILE) else { return false };
        let mut list: Vec<Tunnel> = Vec::new();
        for line in text.lines() {
            let mut f = line.split('\t');
            if f.next() != Some("tunnel") {
                continue;
            }
            let Some(name) = f.next() else { continue };
            let mut t = Tunnel::new(name);
            while let (Some(k), Some(v)) = (f.next(), f.next()) {
                match k {
                    "running" => t.running = v == "1",
                    "boot" => t.boot = v == "1",
                    "config" => t.config_ok = v == "ok",
                    "handshake" => t.handshake = v.parse().unwrap_or(-1),
                    "rx" => t.rx = v.parse().unwrap_or(0),
                    "tx" => t.tx = v.parse().unwrap_or(0),
                    "endpoint" => t.endpoint = v.to_string(),
                    "listen" => t.listen = v.to_string(),
                    "address" => t.address = v.to_string(),
                    "allowed" => t.allowed = v.parse().unwrap_or(0),
                    _ => {}
                }
            }
            list.push(t);
        }
        if list == self.tunnels {
            return false;
        }
        self.tunnels = list;
        if self.sel.is_none_or(|i| i >= self.tunnels.len()) {
            self.sel = if self.tunnels.is_empty() { None } else { Some(0) };
        }
        true
    }

    /// Watch one Run sheet to its end, and carry out what it was for.
    fn follow(&mut self) -> bool {
        let Sheet::Run { label, command, job } = &mut self.sheet else { return false };
        match job.poll() {
            sudo::Where::Waiting => return false,
            sudo::Where::Ran => {}
            sudo::Where::Denied(why) => {
                let (label, command) = (label.clone(), command.clone());
                let was_probe = !self.unlocked && why.contains("password");
                self.sheet = if was_probe {
                    Sheet::Ask { act: "action", command, field: sudo::Field::new() }
                } else {
                    Sheet::Message { title: format!("“{label}” did not happen"), text: why }
                };
                return true;
            }
        }
        let (label, command) = (self.sheet_label(), self.sheet_command());
        self.sheet = Sheet::None;
        self.unlocked = true;
        let changed = self.read_status_file();
        // Some commands were only a step towards a sheet.
        let changed = match label.as_str() {
            "export" => {
                let Some(name) = command.split_whitespace().nth(1) else {
                    return true;
                };
                match std::fs::read_to_string(edit_path(name)) {
                    Ok(conf) => {
                        let boot = self.tunnels.iter().find(|t| &t.name == name).map_or(false, |t| t.boot);
                        self.sheet = Sheet::Form(Form::edit(name, &conf, boot));
                        true
                    }
                    Err(_) => {
                        self.sheet = Sheet::Message { title: String::from("Nothing to edit"), text: format!("{name} could not be read.") };
                        true
                    }
                }
            }
            "delete" | "import" | "new" => true,
            _ => changed,
        };
        changed
    }

    fn sheet_label(&self) -> String {
        match &self.sheet {
            Sheet::Run { label, .. } => label.clone(),
            _ => String::new(),
        }
    }

    fn sheet_command(&self) -> String {
        match &self.sheet {
            Sheet::Run { command, .. } => command.clone(),
            _ => String::new(),
        }
    }

    fn pace(&self) -> Option<Duration> {
        if self.busy() {
            return Some(Duration::from_millis(120));
        }
        if matches!(self.sheet, Sheet::None) {
            return Some(Duration::from_secs(if self.unlocked { 5 } else { 4 }));
        }
        None
    }

    fn tick(&mut self) -> bool {
        if self.busy() {
            return self.follow();
        }
        if matches!(self.sheet, Sheet::None) {
            if read_theme(self.fixed) {
                return true;
            }
            if self.unlocked {
                self.status();
                return true;
            }
            return self.read_status_file();
        }
        false
    }

    fn menus(&self) -> Vec<Menu> {
        let some = self.chosen().is_some();
        let running = self.chosen().map_or(false, |t| t.running);
        vec![
            Menu::new("WireGuard", vec![
                MenuItem::new("About WireGuard", MENU_ABOUT),
                MenuItem::separator(),
                MenuItem::new("Quit", MENU_QUIT).keys("⌘Q"),
            ]),
            Menu::new("File", vec![
                MenuItem::new("Import…", MENU_IMPORT).keys("⌘I"),
                MenuItem::new("New Tunnel…", MENU_NEW).keys("⌘N"),
            ]),
            Menu::new("Tunnel", vec![
                MenuItem::new(if running { "Disconnect" } else { "Connect" }, MENU_CONNECT).enabled(some).keys("⌘’"),
                MenuItem::new("Edit…", MENU_EDIT).enabled(some).keys("⌘E"),
                MenuItem::new("Delete", MENU_DELETE).enabled(some),
            ]),
            Menu::new("View", vec![MenuItem::new("Refresh", MENU_REFRESH).keys("⌘R")]),
        ]
    }

    fn act(&mut self, act: Act) -> bool {
        match act {
            Act::Select(i) => {
                self.sel = Some(i);
                true
            }
            Act::Cancel => {
                self.sheet = Sheet::None;
                true
            }
            Act::AskImport => {
                self.sheet = Sheet::Import { files: App::importables(), picked: None };
                true
            }
            Act::New => {
                let n = next_name(&self.tunnels);
                self.sheet = Sheet::Form(Form::new(&n));
                true
            }
            Act::Go => match std::mem::replace(&mut self.sheet, Sheet::None) {
                Sheet::Import { files, picked } => match picked.and_then(|i| files.get(i)) {
                    Some(p) => {
                        let name = import_name(p);
                        self.sheet = Sheet::None;
                        self.run("import", format!("import {} {name}", shell_word(p)));
                        true
                    }
                    None => {
                        self.sheet = Sheet::Import { files, picked };
                        true
                    }
                },
                Sheet::Confirm { act, .. } => {
                    self.sheet = Sheet::None;
                    self.act(act)
                }
                Sheet::Ask { act, command, field } => {
                    self.sheet = Sheet::Ask { act, command: command.clone(), field };
                    self.run(act, command);
                    true
                }
                Sheet::Run { .. } => true,
                Sheet::Form(f) => self.save_form(f),
                Sheet::Message { .. } | Sheet::About | Sheet::None => true,
            },
            Act::Import(p) => {
                let name = import_name(&p);
                self.run("import", format!("import {} {name}", shell_word(&p)));
                true
            }
            Act::Toggle(on) => {
                let Some(tk) = self.chosen().cloned() else { return false };
                self.run(if on { "connect" } else { "disconnect" }, format!("{} {}", if on { "up" } else { "down" }, tk.name));
                true
            }
            Act::Boot(on) => {
                let Some(tk) = self.chosen().cloned() else { return false };
                self.run("boot", format!("boot {} {}", tk.name, if on { "on" } else { "off" }));
                true
            }
            Act::Edit => {
                let Some(tk) = self.chosen().cloned() else { return false };
                self.run("export", format!("export {} {} {}", tk.name, shell_word(&edit_path(&tk.name)), App::uid()));
                true
            }
            Act::Delete => {
                let Some(tk) = self.chosen().cloned() else { return false };
                self.sheet = Sheet::Confirm {
                    title: format!("Delete “{}”?", tk.name),
                    text: String::from("Its configuration is removed from /etc/wireguard and the tunnel stops. This cannot be undone from here."),
                    act: Act::DeleteNow,
                };
                true
            }
            Act::DeleteNow => {
                let Some(i) = self.sel else { return false };
                let name = self.tunnels[i].name.clone();
                self.sheet = Sheet::None;
                self.run("delete", format!("delete {name}"));
                true
            }
            Act::Save => {
                let Sheet::Form(f) = std::mem::replace(&mut self.sheet, Sheet::None) else { return false };
                self.save_form(f)
            }
            Act::Field(i) => {
                if let Sheet::Form(f) = &mut self.sheet {
                    if i < f.values.len() {
                        f.cursor = i;
                        return true;
                    }
                }
                if let Sheet::Import { picked, .. } = &mut self.sheet {
                    if let Some(i) = i.checked_sub(PICKED) {
                        *picked = Some(i);
                        return true;
                    }
                }
                false
            }
        }
    }

    fn save_form(&mut self, f: Form) -> bool {
        if f.value("Peer public key").len() < 40 && f.kind == "new" {
            self.sheet = Sheet::Message { title: String::from("Not yet"), text: String::from("Fill in the peer's public key, the endpoint, and your address.") };
            return true;
        }
        let path = edit_path(&f.name);
        let _ = std::fs::create_dir_all(parent_of(&path));
        if std::fs::write(&path, form_conf(&f)).is_err() {
            self.sheet = Sheet::Message { title: String::from("Nothing was saved"), text: format!("{path} could not be written.") };
            return true;
        }
        // The folder this file lives in belongs to the user alone;
        // the musl subset of `std` here offers no mode bits to set.
        let boot = if f.boot { " boot" } else { "" };
        let command = if f.kind == "new" {
            format!(
                "new {} {} {} {} {} {}",
                f.name,
                shell_word(f.value("Address")),
                shell_word(f.value("Endpoint")),
                shell_word(f.value("Peer public key")),
                shell_word(f.value("Allowed IPs")),
                shell_word(or(f.value("Keepalive"), "25"))
            )
        } else {
            format!("import {} {}{boot}", shell_word(&path), f.name)
        };
        self.run(if f.kind == "new" { "new" } else { "save" }, command);
        true
    }

    /// Configurations the user may have downloaded or saved.
    fn importables() -> Vec<String> {
        let home = std::env::var("HOME").unwrap_or_else(|_| String::from("/home/user"));
        let mut found: Vec<(std::time::SystemTime, String)> = Vec::new();
        for dir in [format!("{home}/Downloads"), format!("{home}/Desktop"), home.clone()] {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for e in entries.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.contains(char::is_control) || !name.ends_with(".conf") && !name.ends_with(".wireguard") {
                        continue;
                    }
                    let path = format!("{dir}/{name}");
                    let when = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                    found.push((when, path));
                }
            }
        }
        found.sort_by(|a, b| b.0.cmp(&a.0));
        found.dedup_by(|a, b| a.1 == b.1);
        found.into_iter().take(20).map(|(_, p)| p).collect()
    }

    fn step(&mut self, by: i32) -> bool {
        if self.tunnels.is_empty() {
            return false;
        }
        let at = self.sel.unwrap_or(0);
        self.sel = Some((at as i32 + by).clamp(0, self.tunnels.len() as i32 - 1) as usize);
        true
    }

    fn key(&mut self, key: Key, mods: u32) -> bool {
        let cmd = mods & CMD != 0;
        if cmd {
            return match key {
                Key::Char('n') | Key::Char('N') if matches!(self.sheet, Sheet::None) => self.act(Act::New),
                Key::Char('i') | Key::Char('I') if matches!(self.sheet, Sheet::None) => self.act(Act::AskImport),
                Key::Char('r') | Key::Char('R') if matches!(self.sheet, Sheet::None) => self.tick_if_idle(),
                Key::Char('e') | Key::Char('E') if matches!(self.sheet, Sheet::None) => self.act(Act::Edit),
                Key::Char('v') if matches!(&self.sheet, Sheet::Form(_)) => {
                    let text = window::clipboard();
                    if let Sheet::Form(f) = &mut self.sheet {
                        for c in text.chars().filter(|c| !c.is_control() && !matches!(c, '"' | '\'' | '`' | ';' | '|' | '&' | '<' | '>' | '$')) {
                            if f.values[f.cursor].len() < 128 {
                                f.values[f.cursor].push(c);
                            }
                        }
                    }
                    true
                }
                _ => false,
            };
        }
        match &mut self.sheet {
            Sheet::Form(f) => match key {
                Key::Char(c) if f.values[f.cursor].len() < 128 && !matches!(c, '"' | '\'' | '`' | ';' | '|' | '&' | '<' | '>' | '$') => {
                    f.values[f.cursor].push(c);
                    true
                }
                Key::Back | Key::Delete => f.values[f.cursor].pop().is_some(),
                Key::Tab | Key::Down if key == Key::Tab => {
                    f.cursor = (f.cursor + 1) % f.values.len();
                    true
                }
                Key::Up => {
                    f.cursor = (f.cursor + f.values.len() - 1) % f.values.len();
                    true
                }
                Key::Enter => self.act(Act::Save),
                Key::Esc => self.act(Act::Cancel),
                _ => false,
            },
            Sheet::Ask { field, .. } => match key {
                Key::Enter => self.act(Act::Go),
                Key::Esc => self.act(Act::Cancel),
                k => field.key(k, mods),
            },
            _ => match (key, &self.sheet) {
                (Key::Up, Sheet::None) => self.step(-1),
                (Key::Down, Sheet::None) => self.step(1),
                (Key::Enter, Sheet::Message { .. } | Sheet::About | Sheet::Confirm { .. }) => self.act(Act::Go),
                (Key::Esc, _) => self.act(Act::Cancel),
                _ => false,
            },
        }
    }

    fn hit(&self, x: i32, y: i32) -> Option<&Act> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, a)| a)
    }

    fn down(&mut self, win: &Window, x: i32, y: i32, clicks: u8) -> bool {
        match self.hit(x, y) {
            Some(a @ (Act::Field(_) | Act::Select(_) | Act::Cancel | Act::Go | Act::AskImport | Act::New)) => {
                let a = a.clone();
                self.act(a)
            }
            Some(a) => {
                self.pressed = Some(a.clone());
                true
            }
            None => {
                if win.full() && y < M::scaled(win.scale).toolbar_h {
                    if clicks >= 2 {
                        win.zoom();
                    } else {
                        win.begin_move();
                    }
                }
                false
            }
        }
    }

    fn up(&mut self, x: i32, y: i32) -> bool {
        let Some(act) = self.pressed.take() else { return false };
        if self.hit(x, y) == Some(&act) {
            self.act(act);
        }
        true
    }

    fn event(&mut self, win: &mut Window, e: Event) -> Option<bool> {
        Some(match e {
            Event::Close => return None,
            Event::Resize { .. } => true,
            Event::Move { .. } => win.full(),
            Event::Focus(on) => {
                self.active = on;
                if !on {
                    self.pressed = None;
                }
                false
            }
            Event::Down { x, y, button, clicks, .. } if button == 1 => self.down(win, x, y, clicks),
            Event::Up { x, y, button, .. } if button == 1 => self.up(x, y),
            Event::Key { key, mods } => self.key(key, mods),
            Event::Menu(MENU_ABOUT) => {
                self.sheet = Sheet::About;
                true
            }
            Event::Menu(MENU_IMPORT) => self.act(Act::AskImport),
            Event::Menu(MENU_NEW) => self.act(Act::New),
            Event::Menu(MENU_REFRESH) => self.tick_if_idle(),
            Event::Menu(MENU_CONNECT) => self.act(Act::Toggle(!self.chosen().map_or(false, |t| t.running))),
            Event::Menu(MENU_EDIT) => self.act(Act::Edit),
            Event::Menu(MENU_DELETE) => self.act(Act::Delete),
            Event::Menu(MENU_QUIT) => return None,
            Event::Open => {
                let mut got = None;
                while let Some(p) = window::opened() {
                    got = Some(p);
                }
                match got {
                    Some(p) => self.act(Act::Import(p)),
                    None => false,
                }
            }
            Event::Drop { .. } => self.event(win, Event::Open).unwrap_or(false),
            _ => false,
        })
    }

    fn draw(&mut self, s: &mut Surface, m: &M, b: Rect) {
        self.hits.clear();
        let t = theme::get();
        let (side, band) = (m.p(SIDE), m.p(52.0));
        s.fill(b, t.window);
        s.fill(Rect::new(0, 0, side, b.h), if self.active { t.sidebar } else { t.sidebar_off });
        s.fill(Rect::new(side, 0, 1, b.h), t.divider);
        s.fill(Rect::new(side, band - 1, b.w - side, 1), t.line);

        // The list of tunnels, each with a light that is green while it runs.
        ui::sidebar_header(s, m, m.p(14.0), m.p(38.0), "Tunnels");
        let (row_h, gap) = (m.p(30.0), m.p(4.0));
        let mut y = m.p(48.0);
        for (i, tk) in self.tunnels.iter().enumerate() {
            let r = Rect::new(m.p(10.0), y, side - m.p(20.0), row_h);
            if self.sel == Some(i) {
                ui::sidebar_pill(s, m, r, true);
            }
            s.circle((r.x + m.p(12.0)) as f32, (r.y + r.h / 2) as f32, m.f(4.0), if tk.running { GREEN } else { GREY });
            let label = ui::ellipsize(Face::Regular, m.font, &tk.name, r.w - m.p(34.0));
            font::draw(s, (r.x + m.p(24.0)) as f32, r.y + (r.h + m.p(4.0)) / 2, Face::Regular, m.font, &label, t.text, b);
            self.hits.push((r, Act::Select(i)));
            y += row_h + gap;
        }
        if self.tunnels.is_empty() {
            font::draw(s, m.p(14.0) as f32, m.p(72.0), Face::Regular, m.small, "No tunnels yet", t.dim, b);
        }
        let foot_y = b.h - m.p(30.0);
        s.fill(Rect::new(0, foot_y, side, 1), t.divider);
        let plus = Rect::new(m.p(8.0), foot_y + m.p(3.0), m.p(26.0), m.p(24.0));
        ui::button(s, m, plus, "+", false);
        self.hits.push((plus, Act::New));
        let minus = Rect::new(m.p(38.0), foot_y + m.p(3.0), m.p(26.0), m.p(24.0));
        ui::button(s, m, minus, "–", false);
        if self.chosen().is_some() {
            self.hits.push((minus, Act::Delete));
        }

        match self.chosen().cloned() {
            None => {
                ui::draw_centered(s, (side + b.w) / 2, b.h / 2, Face::Regular, m.font, "Import a .conf file, or add a tunnel of your own", t.dim, b);
            }
            Some(tk) => {
                let dx = side + m.p(20.0);
                let dw = b.w - side - m.p(40.0);
                font::draw(s, dx as f32, m.p(34.0), Face::Bold, m.f(19.0), &tk.name, t.text, b);
                let status = match (tk.running, tk.boot) {
                    (true, _) => format!("Active · {}", handshake(&tk)),
                    (false, true) => String::from("Off · connects at boot"),
                    (false, false) => String::from("Off"),
                };
                font::draw(s, dx as f32, m.p(51.0), Face::Regular, m.small, &status, t.dim, b);
                let sw = ui::toggle_rect(m, Rect::new(b.right() - m.p(80.0), m.p(24.0), m.p(52.0), m.p(30.0)));
                ui::toggle(s, m, sw, tk.running, true);
                self.hits.push((sw, Act::Toggle(!tk.running)));

                let boot_sw;
                {
                    let mut g = Group { s, m, x: dx, w: dw, y: m.p(66.0) };
                    g.heading("Status");
                    let rows = vec![
                        row("Handshake", handshake(&tk)),
                        row("Traffic", format!("{} received, {} sent", ui::human(tk.rx), ui::human(tk.tx))),
                        row("Endpoint", or(&tk.endpoint, "—")),
                        row("Addresses", or(&tk.address, "—")),
                        row("Listen port", or(&tk.listen, "—")),
                        row("Allowed IPs", if tk.allowed == 0 { String::from("—") } else { format!("{} route{}", tk.allowed, if tk.allowed == 1 { "" } else { "s" }) }),
                    ];
                    g.rows(&rows);
                    g.heading("Tunnel");
                    let boxes = g.card_rows(&[m.p(28.0), m.p(28.0)]);
                    g.label(boxes[0], "Connect at boot", true);
                    boot_sw = ui::toggle_rect(m, boxes[0]);
                    g.value(boxes[1], &format!("/etc/wireguard/{}.conf", tk.name));
                    if !tk.config_ok {
                        g.note("Careful: this configuration file can be read by more than its owner.");
                    }
                }
                ui::toggle(s, m, boot_sw, tk.boot, true);
                self.hits.push((boot_sw, Act::Boot(!tk.boot)));

                let (mut right, top) = (b.right() - m.p(20.0), b.bottom() - m.p(38.0));
                for (text, a, primary) in [("Edit…", Act::Edit, false), ("Import…", Act::AskImport, false)] {
                    let r = ui::button_rect(m, right, top, m.p(30.0), text);
                    ui::button_state(s, m, r, text, primary, self.pressed == Some(a.clone()), true);
                    self.hits.push((r, a));
                    right = r.x - m.p(8.0);
                }
            }
        }

        if !matches!(self.sheet, Sheet::None) {
            s.blend_fill(b, with_alpha(0, 72));
            let sheet = std::mem::replace(&mut self.sheet, Sheet::None);
            self.draw_sheet(s, m, &sheet, b);
            self.sheet = sheet;
            self.sheet_buttons(s, m, b);
        }
    }

    fn sheet_card(&self, m: &M, b: Rect) -> Rect {
        let w = m.p(440.0).min(b.w - m.p(20.0));
        let lines = match &self.sheet {
            Sheet::About => ui::wrap(&format!("Version 1.0. — {ABOUT} {TRADEMARK}"), Face::Regular, m.small, w - m.p(40.0)).len() as i32,
            Sheet::Message { text, .. } | Sheet::Confirm { text, .. } => ui::wrap(text, Face::Regular, m.small, w - m.p(40.0)).len() as i32,
            Sheet::Form(f) => f.labels.len() as i32,
            Sheet::Import { files, .. } => files.len().max(1) as i32 + 1,
            Sheet::Ask { .. } => 2,
            Sheet::Run { .. } => 1,
            Sheet::None => 0,
        };
        let h = (m.p(58.0) + lines * m.p(24.0) + m.p(64.0)).min(b.h - m.p(20.0));
        Rect::new((b.w - w) / 2, (b.h - h) / 2, w, h)
    }

    fn draw_sheet(&mut self, s: &mut Surface, m: &M, sheet: &Sheet, b: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let c = self.sheet_card(m, b);
        s.rounded(c, m.radius, t.window);
        s.rounded_border(c, m.radius, 1.0, t.card_border);
        let x = c.x + m.p(20.0);
        let w = c.w - m.p(40.0);
        let title = match sheet {
            Sheet::Message { title, .. } => title.clone(),
            Sheet::Confirm { title, .. } => title.clone(),
            Sheet::About => String::from("About WireGuard"),
            Sheet::Ask { .. } => String::from("This needs an administrator"),
            Sheet::Run { label, .. } => format!("Working — {label}"),
            Sheet::Import { .. } => String::from("Import a configuration"),
            Sheet::Form(f) if f.kind == "new" => format!("New tunnel “{}”", f.name),
            Sheet::Form(f) => format!("Edit “{}”", f.name),
            Sheet::None => String::new(),
        };
        font::draw(s, x as f32, c.y + m.p(30.0), Face::Bold, m.font, &ui::ellipsize(Face::Bold, m.font, &title, w), t.text, clip);
        let mut y = c.y + m.p(50.0);
        match sheet {
            Sheet::Message { text, .. } | Sheet::Confirm { text, .. } => {
                for l in ui::wrap(text, Face::Regular, m.small, w) {
                    font::draw(s, x as f32, y, Face::Regular, m.small, &l, t.dim, clip);
                    y += m.p(15.0);
                }
            }
            Sheet::About => {
                for l in ui::wrap(&format!("Version 1.0. — {ABOUT} {TRADEMARK}"), Face::Regular, m.small, w) {
                    font::draw(s, x as f32, y, Face::Regular, m.small, &l, t.dim, clip);
                    y += m.p(15.0);
                }
            }
            Sheet::Ask { field, .. } => {
                font::draw(s, x as f32, y, Face::Regular, m.small, "Type the administrator's password for this account to go on.", t.dim, clip);
                ui::text_field(s, m, Rect::new(x, y + m.p(18.0), w, m.p(28.0)), field.text(), "Password", true, true);
            }
            Sheet::Run { .. } => {
                font::draw(s, x as f32, y, Face::Regular, m.small, "The command runs as the administrator…", t.dim, clip);
            }
            Sheet::Import { files, picked } => {
                font::draw(s, x as f32, y, Face::Regular, m.small, "Choose a configuration you saved:", t.dim, clip);
                y += m.p(20.0);
                if files.is_empty() {
                    font::draw(s, x as f32, y, Face::Regular, m.small, "(none — save one to Downloads first)", t.faint, clip);
                }
                for (i, f) in files.iter().enumerate() {
                    let r = Rect::new(x, y + i as i32 * m.p(24.0), w, m.p(22.0));
                    if *picked == Some(i) {
                        s.rounded(r, m.f(5.0), with_alpha(theme::accent(), 46));
                    }
                    font::draw(s, (r.x + m.p(8.0)) as f32, r.y + m.p(15.0), Face::Regular, m.small, &ui::ellipsize(Face::Regular, m.small, &file_name(f), w - m.p(10.0)), t.text, clip);
                    self.hits.push((r, Act::Field(PICKED + i)));
                }
            }
            Sheet::Form(f) => {
                for (i, label) in f.labels.iter().enumerate() {
                    let r = Rect::new(x, y + i as i32 * m.p(28.0) - m.p(4.0), w, m.p(24.0));
                    font::draw(s, (r.x + m.p(2.0)) as f32, r.y + m.p(16.0), Face::Regular, m.small, &format!("{label}:"), t.dim, clip);
                    let tw = font::measure(Face::Regular, m.small, &format!("{label}:"));
                    let field = Rect::new(r.x + tw + m.p(12.0), r.y, r.w - tw - m.p(12.0), r.h);
                    let hidden = *label == "Private key";
                    let shown = if hidden && f.kind == "edit" { "••••••••••" } else { f.value(label) };
                    ui::text_field(s, m, field, if hidden && f.kind == "new" { "" } else { shown }, if hidden && f.kind == "new" { "(generated for you)" } else { "" }, f.cursor == i, false);
                    if !hidden || f.kind == "new" {
                        self.hits.push((field, Act::Field(i)));
                    }
                }
            }
            Sheet::None => {}
        }
    }

    fn sheet_buttons(&mut self, s: &mut Surface, m: &M, b: Rect) {
        let c = self.sheet_card(m, b);
        let (mut right, top, h) = (c.right() - m.p(20.0), c.bottom() - m.p(48.0), m.p(30.0));
        let (go, cancel) = match &self.sheet {
            Sheet::Message { .. } | Sheet::About => (Some("OK"), false),
            Sheet::Confirm { .. } => (Some("Delete"), true),
            Sheet::Ask { .. } => (Some("Continue"), true),
            Sheet::Run { .. } => (None, false),
            Sheet::Import { .. } => (Some("Import"), true),
            Sheet::Form(f) => (Some(if f.kind == "new" { "Create" } else { "Save" }), true),
            Sheet::None => (None, false),
        };
        if let Some(text) = go {
            let r = ui::button_rect(m, right, top, h, text);
            ui::button_state(s, m, r, text, true, self.pressed == Some(Act::Go), true);
            self.hits.push((r, Act::Go));
            right = r.x - m.p(8.0);
        }
        if cancel {
            let r = ui::button_rect(m, right, top, h, "Cancel");
            ui::button_state(s, m, r, "Cancel", false, self.pressed == Some(Act::Cancel), true);
            self.hits.push((r, Act::Cancel));
        }
    }
}

fn or<'a>(text: &'a str, blank: &'a str) -> &'a str {
    if text.is_empty() { blank } else { text }
}

fn handshake(tk: &Tunnel) -> String {
    if !tk.running || tk.handshake < 0 {
        return String::from("never");
    }
    let s = tk.handshake;
    if s < 90 {
        format!("{s} seconds ago")
    } else if s < 5400 {
        format!("{} minutes ago", s / 60)
    } else {
        format!("{} hours ago", s / 3600)
    }
}

/// The tunnel name an imported file gets: its own, cleaned to what a kernel
/// interface may be called.
fn import_name(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    let stem = base.trim_end_matches(".conf").trim_end_matches(".wireguard").trim_end_matches(".txt");
    let clean: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
    let clean = clean.trim_matches(|c| c == '-' || c == '.').to_string();
    if clean.is_empty() {
        String::from("wg0")
    } else if clean.len() > 15 {
        clean.chars().take(15).collect()
    } else {
        clean
    }
}

fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

fn parent_of(path: &str) -> String {
    path.rsplit_once('/').map(|(d, _)| if d.is_empty() { "/" } else { d }).unwrap_or("/").to_string()
}

/// Where an edited copy lives: the user's own folder, mode 600, read by them
/// and the helper and nobody else, and removed by the import.
fn edit_path(name: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| String::from("/home/user"));
    format!("{home}/.wireguard/{name}.edit.conf")
}

fn next_name(list: &[Tunnel]) -> String {
    for i in 0..100 {
        let n = format!("wg{i}");
        if !list.iter().any(|t| t.name == n) {
            return n;
        }
    }
    String::from("wg-new")
}

/// One word for the command line, whatever it holds: a downloaded file may be called
/// `a;reboot.conf`. Control characters would end the line and are dropped.
fn shell_word(text: &str) -> String {
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    format!("'{}'", clean.replace('\'', "'\\''"))
}

/// Rebuild a configuration from the form. For an edit, the helper keeps the
/// private key that is already in the file; this app never sees it.
fn form_conf(f: &Form) -> String {
    let mut out = String::from("[Interface]\n");
    if !f.value("Address").is_empty() {
        out += &format!("Address = {}\n", f.value("Address"));
    }
    if !f.value("DNS").is_empty() {
        out += &format!("DNS = {}\n", f.value("DNS"));
    }
    if !f.value("Listen port").is_empty() {
        out += &format!("ListenPort = {}\n", f.value("Listen port"));
    }
    out += "MTU = 1420\n\n[Peer]\n";
    out += &format!("PublicKey = {}\n", f.value("Peer public key"));
    if !f.value("Endpoint").is_empty() {
        out += &format!("Endpoint = {}\n", f.value("Endpoint"));
    }
    out += &format!("AllowedIPs = {}\n", f.value("Allowed IPs"));
    if !f.value("Keepalive").is_empty() {
        out += &format!("PersistentKeepalive = {}\n", f.value("Keepalive"));
    }
    out
}

fn load_fonts() -> bool {
    let mut sources: Vec<&'static [u8]> = Vec::new();
    for name in FONTS {
        match std::fs::read(format!("{FONT_DIR}{name}")) {
            Ok(b) => sources.push(Box::leak(b.into_boxed_slice())),
            Err(_) => return false,
        }
    }
    font::install(&sources);
    true
}

/// Take the desktop's palette and accent. True when either changed.
fn read_theme(fixed: bool) -> bool {
    let Ok(text) = std::fs::read_to_string("/proc/bramble/desktop") else { return false };
    let mut changed = false;
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        match k {
            "dark" if !fixed => changed |= theme::set_dark(v == "1"),
            "style" => changed |= theme::set_style(theme::Style::of((v.trim() == "1") as u8)),
            "accent" => {
                if let Ok(c) = u32::from_str_radix(v.trim_start_matches('#'), 16) {
                    let c = with_alpha(c, 255);
                    changed |= theme::accent() != c;
                    theme::set_accent(c);
                }
            }
            _ => {}
        }
    }
    changed
}

fn dark_flag() -> Option<bool> {
    let args: Vec<String> = std::env::args().collect();
    args.windows(3).find(|w| w[0] == "--flag" && w[1] == "dark").map(|w| !matches!(w[2].as_str(), "0" | "off" | "light" | "false"))
}

fn main() {
    if !load_fonts() {
        eprintln!("wireguard: cannot load the system fonts");
        std::process::exit(1);
    }
    let dark = dark_flag();
    read_theme(dark.is_some());
    if let Some(on) = dark {
        theme::set_dark(on);
    }
    let mut win = match Window::open("WireGuard", 720, 470) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("wireguard: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_style(FULL);
    let mut app = App::new(dark.is_some());
    app.status();
    draw(&mut win, &mut app);
    'run: loop {
        let left = app.pace().map(|p| p.saturating_sub(app.looked.elapsed()));
        let mut wake = window::wait(left.map_or(-1, |d| d.as_millis() as i64), &[]);
        let mut dirty = false;
        for _ in 0..BATCH_MAX {
            match wake {
                Wake::Event(_, e) => match app.event(&mut win, e) {
                    Some(d) => dirty |= d,
                    None => break 'run,
                },
                Wake::Ready => {}
                Wake::Idle => break,
            }
            wake = window::wait(0, &[]);
        }
        if app.pace().is_some_and(|p| app.looked.elapsed() >= p) {
            dirty |= app.tick();
        }
        if dirty {
            draw(&mut win, &mut app);
        }
    }
    win.close();
}

fn draw(win: &mut Window, app: &mut App) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    app.looked = Instant::now();
    let m = M::scaled(win.scale);
    let b = Rect::new(0, 0, win.screen.w, win.screen.h);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    app.draw(&mut s, &m, b);
    win.screen.px = s.px;
    win.present();
    win.set_menus(&app.menus());
}
