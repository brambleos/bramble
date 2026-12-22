//! Disk Utility: the disks and volumes of this machine, First Aid, erase, mount and unmount.
//!
//! The window blocks until something happens: a click, or an event on `/Volumes`, which the kernel
//! posts when a disk or a volume comes, goes or changes. It only wakes on a clock while a check or
//! an erase is running. The lists are read when one of those events arrives, never to draw.

mod ctl;

use std::time::{Duration, Instant};

use bramble_draw::metrics::M;
use bramble_draw::ui::{self, Group, row};
use bramble_draw::{Face, Rect, Surface, art, font, rgb, theme, with_alpha};
use bramble_gui::sudo;
use bramble_gui::sys::{read, syscall};
use bramble_gui::window::{self, BATCH_MAX, CMD, Event, FULL, Key, Menu, MenuItem, Wake, Window};

const SIDE: f32 = 220.0;
const ROW: f32 = 26.0;
const GREEN: u32 = rgb(52, 199, 89);
const AMBER: u32 = rgb(255, 159, 10);
const RED: u32 = rgb(255, 69, 58);
const LABEL_MAX: usize = 11;

const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];

#[cfg(target_arch = "aarch64")]
const INOTIFY: (u64, u64) = (26, 27);
#[cfg(not(target_arch = "aarch64"))]
const INOTIFY: (u64, u64) = (294, 254);
const NONBLOCK_CLOEXEC: u64 = 0o2_004_000;
/// Attributes, close after a write, moves, and entries made or removed.
const WATCH: u64 = 0x4 | 0x8 | 0x40 | 0x80 | 0x100 | 0x200;

#[derive(Clone, PartialEq)]
enum Sel {
    Disk(String),
    Volume(String),
}

enum Line {
    Heading(&'static str),
    Disk(usize),
    Volume(usize),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    FirstAid,
    Erase,
    Mount,
    Cancel,
    Go,
    Name,
    Password,
}

#[derive(Clone, PartialEq)]
enum Hit {
    Pick(Sel),
    Do(Act),
}

/// The question before an erase.
struct Ask {
    disk: ctl::Disk,
    /// The names of the volumes on it.
    holds: Vec<String>,
    plan: ctl::Plan,
    label: String,
    password: sudo::Field,
    /// The password has the keyboard, not the name.
    second: bool,
}

/// An erase that has been asked for.
struct Run {
    title: String,
    job: Option<sudo::Job>,
    status: ctl::Status,
}

enum Sheet {
    Ask(Ask),
    Run(Run),
    Done { title: String, text: String },
}

struct App {
    full: bool,
    active: bool,
    /// The palette was chosen on the command line, so the desktop's is not followed.
    fixed: bool,
    admin: bool,
    /// This machine can erase disks.
    erases: bool,
    disks: Vec<ctl::Disk>,
    volumes: Vec<ctl::Volume>,
    sel: Option<Sel>,
    sheet: Option<Sheet>,
    /// What the last First Aid, mount or unmount came to.
    note: String,
    /// The volume First Aid is checking.
    aided: Option<String>,
    /// The last list came back without volumes: the file system was busy, or there are none.
    unsure: bool,
    looked: Instant,
    hits: Vec<(Rect, Hit)>,
    pressed: Option<Act>,
    said: String,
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

/// Take the desktop's accent colour, and its palette unless one was asked for. True when either
/// changed.
fn read_theme(fixed: bool) -> bool {
    let Ok(text) = std::fs::read_to_string("/proc/bramble/desktop") else { return false };
    let mut changed = false;
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        match k {
            "dark" if !fixed => changed |= theme::set_dark(v == "1"),
            "style" => changed |= theme::set_style(theme::Style::of((v.trim() == "1") as u8)),
            "accent" => {
                let c = u32::from_str_radix(v, 16).unwrap_or(0x0000_7AFF) | 0xFF00_0000;
                changed |= theme::accent() != c;
                theme::set_accent(c);
            }
            _ => {}
        }
    }
    changed
}

/// `--flag dark 1`, the way the desktop hands an app a word.
fn dark_flag() -> Option<bool> {
    let args: Vec<String> = std::env::args().collect();
    args.windows(3).find(|w| w[0] == "--flag" && w[1] == "dark").map(|w| !matches!(w[2].as_str(), "0" | "off" | "light" | "false"))
}

/// A channel that becomes ready when a disk or a volume changes.
fn watch_volumes() -> Option<i32> {
    let fd = syscall(INOTIFY.0, NONBLOCK_CLOEXEC, 0, 0, 0);
    if fd < 0 {
        return None;
    }
    let path = "/Volumes\0";
    (syscall(INOTIFY.1, fd as u64, path.as_ptr() as u64, WATCH, 0) >= 0).then_some(fd as i32)
}

fn drain(fd: i32) {
    let mut buf = [0u8; 4096];
    while read(fd, &mut buf) > 0 {}
}

fn kind_name(v: &ctl::Volume) -> String {
    match v.kind.as_str() {
        "bramblefs" => String::from("BrambleFS"),
        "vfat" => String::from("FAT"),
        "exfat" => String::from("exFAT"),
        k @ ("ext2" | "ext3" | "ext4") => String::from(k),
        k => k.to_uppercase(),
    }
}

fn place(v: &ctl::Volume) -> &str {
    if v.path.is_empty() { "/" } else { &v.path }
}

fn shown_name(v: &ctl::Volume) -> &str {
    if v.system && place(v) == "/" { "Bramble" } else { &v.name }
}

fn dot(v: &ctl::Volume) -> u32 {
    match v.health.as_str() {
        "" if v.checked.starts_with("damaged") => RED,
        "" if v.checked.starts_with("repaired") => AMBER,
        "" => GREEN,
        h if v.checking() || h.starts_with("read-only") => AMBER,
        _ => RED,
    }
}

fn label_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

/// A first capital and a full stop, for the kernel's reasons.
fn sentence(text: &str) -> String {
    let text = text.trim().trim_end_matches('.');
    let mut c = text.chars();
    c.next().map(|f| format!("{}{}.", f.to_uppercase(), c.as_str())).unwrap_or_default()
}

fn joined(names: &[String]) -> String {
    let q: Vec<String> = names.iter().map(|n| format!("“{n}”")).collect();
    match q.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}

impl App {
    fn new(full: bool, fixed: bool) -> App {
        let status = ctl::status();
        let mut app = App {
            full,
            active: true,
            fixed,
            admin: ctl::admin(),
            erases: status.is_some(),
            disks: Vec::new(),
            volumes: Vec::new(),
            sel: None,
            sheet: None,
            note: String::new(),
            aided: None,
            unsure: false,
            looked: Instant::now(),
            hits: Vec::new(),
            pressed: None,
            said: String::new(),
        };
        app.reload();
        // An erase goes on in the kernel when its window is closed, so it may be running already.
        if let Some(st) = status.filter(|s| s.job == "erase") {
            app.sheet = Some(Sheet::Run(Run { title: st.target.clone(), job: None, status: st }));
        }
        app
    }

    /// Read the lists again. True when something changed.
    fn reload(&mut self) -> bool {
        self.looked = Instant::now();
        let (disks, volumes) = ctl::list();
        // A file system that is busy answers with no volumes. Believe that when it says it twice.
        if volumes.is_empty() && !self.volumes.is_empty() && !self.unsure {
            self.unsure = true;
            return false;
        }
        self.unsure = false;
        if disks == self.disks && volumes == self.volumes {
            return false;
        }
        self.disks = disks;
        self.volumes = volumes;
        let there = match &self.sel {
            Some(Sel::Disk(n)) => self.disks.iter().any(|d| d.name == *n),
            Some(Sel::Volume(p)) => self.volumes.iter().any(|v| v.path == *p),
            None => false,
        };
        if !there {
            self.sel = self.sels().into_iter().next();
            self.note.clear();
        }
        if let Some(p) = &self.aided
            && let Some(v) = self.volumes.iter().find(|v| v.path == *p && !v.checking())
        {
            let (name, found) = (shown_name(v), if v.health.is_empty() { &v.checked } else { &v.health });
            self.note = format!("First Aid on “{name}”: {}", if found.is_empty() { "finished" } else { found });
            self.aided = None;
        }
        true
    }

    /// The sidebar: each disk with its volumes under it.
    fn lines(&self) -> Vec<Line> {
        let mut out = Vec::new();
        for (title, external) in [("Internal", false), ("External", true)] {
            let mut first = true;
            for (i, d) in self.disks.iter().enumerate().filter(|(_, d)| d.external() == external) {
                if std::mem::take(&mut first) {
                    out.push(Line::Heading(title));
                }
                out.push(Line::Disk(i));
                out.extend((0..self.volumes.len()).filter(|&v| self.volumes[v].device == d.name).map(Line::Volume));
            }
        }
        out
    }

    fn sel_of(&self, l: &Line) -> Option<Sel> {
        match *l {
            Line::Heading(_) => None,
            Line::Disk(i) => Some(Sel::Disk(self.disks[i].name.clone())),
            Line::Volume(i) => Some(Sel::Volume(self.volumes[i].path.clone())),
        }
    }

    fn sels(&self) -> Vec<Sel> {
        self.lines().iter().filter_map(|l| self.sel_of(l)).collect()
    }

    fn volume(&self) -> Option<&ctl::Volume> {
        let Some(Sel::Volume(p)) = &self.sel else { return None };
        self.volumes.iter().find(|v| v.path == *p)
    }

    /// The disk that is selected, or the one the selected volume is on.
    fn disk(&self) -> Option<&ctl::Disk> {
        let name = match self.sel.as_ref()? {
            Sel::Disk(n) => n,
            Sel::Volume(_) => &self.volume()?.device,
        };
        self.disks.iter().find(|d| d.name == *name)
    }

    fn on_disk(&self) -> impl Iterator<Item = &ctl::Volume> {
        let name = self.disk().map(|d| d.name.as_str()).unwrap_or("");
        self.volumes.iter().filter(move |v| v.device == name)
    }

    /// The disk this machine runs from.
    fn own(&self) -> bool {
        self.disk().is_some_and(|d| d.system) || self.on_disk().any(|v| v.system)
    }

    fn mounted(&self) -> bool {
        self.on_disk().next().is_some()
    }

    fn can(&self, act: Act) -> bool {
        match (act, &self.sheet) {
            (Act::FirstAid, None) => self.volume().is_some_and(|v| !v.read_only && !v.checking()),
            (Act::Erase, None) => self.erases && self.disk().is_some_and(|d| !d.read_only) && !self.own(),
            (Act::Mount, None) => self.disk().is_some() && !self.own(),
            (Act::Name | Act::Password, Some(Sheet::Ask(_))) => true,
            (Act::Cancel, Some(Sheet::Ask(_))) => true,
            (Act::Cancel, Some(Sheet::Run(r))) => r.job.is_none() && r.status.can_cancel,
            (Act::Go, Some(Sheet::Ask(a))) => a.plan.refused.is_empty() && !a.label.is_empty() && (self.admin || a.password.ready()),
            (Act::Go, Some(Sheet::Done { .. })) => true,
            _ => false,
        }
    }

    /// True when the window has to be drawn again.
    fn act(&mut self, act: Act) -> bool {
        if !self.can(act) {
            return false;
        }
        println!("diskutil: {act:?}");
        match act {
            Act::FirstAid => self.first_aid(),
            Act::Erase => self.ask(),
            Act::Mount => self.mount(),
            Act::Name | Act::Password => {
                if let Some(Sheet::Ask(a)) = &mut self.sheet {
                    a.second = act == Act::Password;
                }
            }
            Act::Cancel => match &self.sheet {
                Some(Sheet::Run(_)) => ctl::cancel(),
                _ => self.sheet = None,
            },
            Act::Go => match self.sheet.take() {
                Some(Sheet::Ask(a)) => self.erase(a),
                _ => self.sheet = None,
            },
        }
        true
    }

    fn first_aid(&mut self) {
        let Some(v) = self.volume().cloned() else { return };
        let name = shown_name(&v);
        self.note = match ctl::first_aid(&v.path) {
            Ok(m) if m.contains("checking") => {
                self.aided = Some(v.path.clone());
                format!("First Aid is checking “{name}”…")
            }
            Ok(m) => format!("First Aid on “{name}”: {m}"),
            Err(e) => format!("First Aid on “{name}” could not go on: {e}"),
        };
        self.reload();
    }

    fn mount(&mut self) {
        let Some(d) = self.disk().cloned() else { return };
        let up = self.on_disk().next().map(|v| v.path.clone());
        let r = match &up {
            Some(path) => ctl::eject(path),
            None => ctl::attach(d.id),
        };
        self.note = match (r, up.is_some()) {
            (Ok(_), true) => format!("“{}” is unmounted. It is safe to take out.", d.title()),
            (Ok(_), false) => String::new(),
            (Err(e), true) => format!("“{}” could not be unmounted: {e}", d.title()),
            (Err(e), false) => format!("“{}” could not be mounted: {e}", d.title()),
        };
        let note = std::mem::take(&mut self.note);
        self.reload();
        self.note = note;
    }

    fn ask(&mut self) {
        let Some(disk) = self.disk().cloned() else { return };
        let holds: Vec<String> = self.on_disk().map(|v| shown_name(v).to_string()).collect();
        let label = holds.first().map(|n| n.to_uppercase()).filter(|n| n.len() <= LABEL_MAX && n.chars().all(label_char)).unwrap_or_else(|| String::from("UNTITLED"));
        let plan = ctl::plan(disk.id, &label);
        if !plan.refused.is_empty() {
            self.sheet = Some(Sheet::Done { title: format!("“{}” can't be erased", disk.title()), text: sentence(&plan.refused) });
            return;
        }
        self.sheet = Some(Sheet::Ask(Ask { disk, holds, plan, label, password: sudo::Field::new(), second: false }));
    }

    fn erase(&mut self, a: Ask) {
        let title = a.disk.title().to_string();
        let job = if self.admin {
            if let Err(e) = ctl::erase(a.disk.id, &a.plan.token, &a.label) {
                self.sheet = Some(Sheet::Done { title: format!("“{title}” wasn't erased"), text: sentence(&e) });
                return;
            }
            None
        } else {
            let command = format!("sudo install -e {} -y {} -f fat32 -n {}", a.disk.id, a.plan.token, a.label);
            Some(sudo::Job::start("erase", &command, a.password.text()))
        };
        self.sheet = Some(Sheet::Run(Run { title, job, status: ctl::Status::default() }));
        self.follow();
    }

    /// See how far the erase has got.
    fn follow(&mut self) -> bool {
        let Some(Sheet::Run(r)) = &mut self.sheet else { return false };
        if let Some(job) = &mut r.job {
            match job.poll() {
                sudo::Where::Waiting => return false,
                sudo::Where::Ran => r.job = None,
                sudo::Where::Denied(text) => {
                    self.sheet = Some(Sheet::Done { title: format!("“{}” wasn't erased", r.title), text });
                    return true;
                }
            }
        }
        let st = ctl::status().unwrap_or_default();
        let (title, text) = match &st.end {
            None => {
                let changed = r.status != st;
                r.status = st;
                return changed;
            }
            Some(Ok(_)) => (format!("“{}” was erased", r.title), String::from("The disk is empty and ready to use.")),
            Some(Err(e)) => (format!("“{}” wasn't erased", r.title), sentence(e)),
        };
        println!("diskutil: {title}");
        self.sheet = Some(Sheet::Done { title, text });
        self.reload();
        true
    }

    /// How long the window may sleep; `None` until something happens.
    fn pace(&self) -> Option<Duration> {
        let ms = match &self.sheet {
            Some(Sheet::Run(_)) => 200,
            _ if self.unsure => 200,
            _ if self.volumes.iter().any(ctl::Volume::checking) => 500,
            _ => return None,
        };
        Some(Duration::from_millis(ms))
    }

    fn tick(&mut self) -> bool {
        self.looked = Instant::now();
        match self.sheet {
            Some(Sheet::Run(_)) => self.follow(),
            _ => self.reload(),
        }
    }

    fn step(&mut self, by: isize) -> bool {
        let all = self.sels();
        let at = all.iter().position(|s| Some(s) == self.sel.as_ref());
        let next = at.map_or(0, |i| i.saturating_add_signed(by).min(all.len().saturating_sub(1)));
        self.pick(all.get(next).cloned())
    }

    fn pick(&mut self, sel: Option<Sel>) -> bool {
        if sel.is_none() || sel == self.sel {
            return false;
        }
        self.sel = sel;
        self.note.clear();
        true
    }

    /// `None` to quit.
    fn key(&mut self, key: Key, mods: u32) -> Option<bool> {
        if mods & CMD != 0 {
            return Some(match key {
                Key::Char('q' | 'w') => return None,
                Key::Char('a') => self.act(Act::FirstAid),
                Key::Char('e') => self.act(Act::Mount),
                Key::Char('E') => self.act(Act::Erase),
                _ => false,
            });
        }
        let admin = self.admin;
        Some(match (&mut self.sheet, key) {
            (None, Key::Up) => self.step(-1),
            (None, Key::Down) => self.step(1),
            (Some(Sheet::Done { .. }), Key::Enter | Key::Esc) => self.act(Act::Go),
            (Some(_), Key::Esc) => self.act(Act::Cancel),
            (Some(Sheet::Ask(a)), Key::Enter) if !admin && !a.second => {
                a.second = true;
                true
            }
            (Some(Sheet::Ask(_)), Key::Enter) => self.act(Act::Go),
            (Some(Sheet::Ask(a)), Key::Tab) if !admin => {
                a.second = !a.second;
                true
            }
            (Some(Sheet::Ask(a)), k) if a.second => a.password.key(k, mods),
            (Some(Sheet::Ask(a)), Key::Char(c)) if label_char(c) && a.label.len() < LABEL_MAX => {
                a.label.push(c.to_ascii_uppercase());
                true
            }
            (Some(Sheet::Ask(a)), Key::Back | Key::Delete) => a.label.pop().is_some(),
            _ => false,
        })
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h.clone())
    }

    fn down(&mut self, win: &Window, x: i32, y: i32, clicks: u8) -> bool {
        match self.hit(x, y) {
            Some(Hit::Pick(s)) => self.pick(Some(s)),
            Some(Hit::Do(a @ (Act::Name | Act::Password))) => self.act(a),
            Some(Hit::Do(a)) => {
                self.pressed = Some(a);
                true
            }
            None => {
                if self.full && y < M::scaled(win.scale).toolbar_h {
                    if clicks >= 2 { win.zoom() } else { win.begin_move() }
                }
                false
            }
        }
    }

    fn up(&mut self, x: i32, y: i32) -> bool {
        let Some(act) = self.pressed.take() else { return false };
        if self.hit(x, y) == Some(Hit::Do(act)) {
            self.act(act);
        }
        true
    }

    /// `None` to quit, else whether to draw.
    fn event(&mut self, win: &mut Window, e: Event) -> Option<bool> {
        win.apply(&e);
        match e.shortcut() {
            Event::Close => None,
            Event::Resize { .. } => Some(true),
            Event::Focus(on) => {
                self.active = on;
                // Only on the way out: the click that brings the window to the front is
                // followed by this event, and it has to count as a click on the button.
                if !on {
                    self.pressed = None;
                    read_theme(self.fixed);
                } else {
                    read_theme(self.fixed);
                    // Free space changes without an event.
                    self.reload();
                }
                Some(true)
            }
            Event::Down { x, y, button: window::LEFT, clicks, .. } => Some(self.down(win, x, y, clicks)),
            Event::Up { x, y, button: window::LEFT, .. } => Some(self.up(x, y)),
            Event::Key { key, mods } => self.key(key, mods),
            _ => Some(false),
        }
    }

    fn menus(&self) -> Vec<Menu> {
        let mount = if self.mounted() { "Unmount" } else { "Mount" };
        vec![
            Menu::new("File", vec![MenuItem::key("Close Window", 'w')]),
            Menu::new(
                "Disk",
                vec![
                    MenuItem::key("First Aid", 'a').enabled(self.can(Act::FirstAid)),
                    MenuItem::key(mount, 'e').enabled(self.can(Act::Mount)),
                    MenuItem::separator(),
                    MenuItem::key("Erase…", 'E').enabled(self.can(Act::Erase)),
                ],
            ),
        ]
    }

    // Drawing. Every control that answers a click puts itself in `hits`.

    fn button(&mut self, s: &mut Surface, m: &M, r: Rect, text: &str, act: Act, primary: bool) {
        let on = self.can(act);
        if matches!(act, Act::Go | Act::Cancel) {
            ui::button_state(s, m, r, text, primary, self.pressed == Some(act), on);
        } else {
            ui::tool_button_state(s, m, r, text, self.pressed == Some(act), on);
        }
        if on {
            self.hits.push((r, Hit::Do(act)));
        }
    }

    fn draw(&mut self, s: &mut Surface, m: &M) {
        self.hits.clear();
        let t = theme::get();
        let b = s.bounds();
        let (side, band) = (m.p(SIDE), m.toolbar_h);
        s.fill(b, t.window);
        s.fill(Rect::new(side, band - 1, b.w - side, 1), t.line);
        let (asc, desc) = font::metrics(Face::Bold, m.f(15.0));
        font::draw(s, (side + m.p(20.0)) as f32, (band + asc - desc) / 2, Face::Bold, m.f(15.0), "Disk Utility", if self.active { t.text } else { t.dim }, b);
        let mount = if self.mounted() { "Unmount" } else { "Mount" };
        let mut right = b.w - m.p(16.0);
        for (text, act) in [(mount, Act::Mount), ("Erase…", Act::Erase), ("First Aid", Act::FirstAid)] {
            let r = ui::button_rect(m, right, 0, band, text);
            self.button(s, m, r, text, act, false);
            right = r.x - m.p(8.0);
        }
        self.sidebar(s, m, Rect::new(0, 0, side, b.h));
        self.pane(s, m, Rect::new(side, band, b.w - side, b.h - band));
        if let Some(sheet) = self.sheet.take() {
            self.hits.clear();
            s.blend_fill(b, with_alpha(0, 72));
            self.draw_sheet(s, m, &sheet);
            self.sheet = Some(sheet);
            // What the sheet can do depends on the sheet, so its buttons come after it is back.
            self.sheet_buttons(s, m);
        }
    }

    fn sidebar(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        s.fill(r, if self.active { t.sidebar } else { t.sidebar_off });
        s.fill(Rect::new(r.right() - 1, 0, 1, r.h), t.divider);
        let (asc, desc) = font::metrics(Face::Regular, m.font);
        let icon = m.p(18.0);
        let mut y = if self.full { m.toolbar_h } else { m.p(10.0) };
        for l in self.lines() {
            let (label, indent, external, dot) = match l {
                Line::Heading(h) => {
                    ui::sidebar_header(s, m, m.p(16.0), y + m.p(16.0), h);
                    y += m.p(24.0);
                    continue;
                }
                Line::Disk(i) => (self.disks[i].title(), 0, self.disks[i].external(), None),
                Line::Volume(i) => {
                    let v = &self.volumes[i];
                    (shown_name(v), m.p(16.0), self.disks.iter().any(|d| d.name == v.device && d.external()), Some(dot(v)))
                }
            };
            let rr = Rect::new(m.p(10.0), y, r.w - m.p(20.0), m.p(ROW));
            let sel = self.sel_of(&l);
            let picked = sel == self.sel;
            if picked {
                ui::sidebar_pill(s, m, rr, self.active);
            }
            let ink = if picked { ui::picked_ink(self.active) } else { t.text };
            let ix = rr.x + m.p(6.0) + indent;
            s.blit(&art::drive_icon(icon, external), ix, rr.y + (rr.h - icon) / 2, r);
            let tx = ix + icon + m.p(7.0);
            let end = rr.right() - m.p(if dot.is_some() { 20.0 } else { 8.0 });
            font::draw(s, tx as f32, rr.y + (rr.h + asc - desc) / 2, Face::Regular, m.font, &ui::ellipsize(Face::Regular, m.font, label, end - tx), ink, r);
            if let Some(c) = dot {
                s.circle((rr.right() - m.p(11.0)) as f32, (rr.y + rr.h / 2) as f32, m.f(3.5), c);
            }
            if let Some(sel) = sel {
                self.hits.push((rr, Hit::Pick(sel)));
            }
            y += m.p(ROW);
        }
    }

    fn pane(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        let clip = s.bounds();
        let (title, sub, external, usage, mut rows) = if let Some(v) = self.volume() {
            let status = if !v.health.is_empty() {
                v.health.clone()
            } else if v.checked.is_empty() {
                String::from("OK")
            } else {
                v.checked.clone()
            };
            let rows = vec![
                row("Mount point", place(v)),
                row("Format", kind_name(v)),
                row("Capacity", ui::human(v.total)),
                row("Device", v.device.as_str()),
                row("Access", if v.read_only { "read-only" } else { "read and write" }),
                (String::from("Status"), status, Some(dot(v))),
            ];
            (shown_name(v).to_string(), format!("{} volume · {}", kind_name(v), ui::human(v.total)), self.disk().is_some_and(ctl::Disk::external), Some((v.total.saturating_sub(v.free), v.total)), rows)
        } else if let Some(d) = self.disk() {
            let kind = if d.external() { "External disk" } else { "Internal disk" };
            let rows = vec![
                row("Device", d.name.as_str()),
                row("Capacity", ui::human(d.bytes())),
                row("Block size", format!("{} bytes", d.block_size)),
                row("Volumes", self.on_disk().count().to_string()),
                row("Removable", if d.removable { "yes" } else { "no" }),
                row("Access", if d.read_only { "read-only" } else { "read and write" }),
            ];
            (d.title().to_string(), format!("{kind} · {}", ui::human(d.bytes())), d.external(), None, rows)
        } else {
            ui::draw_centered(s, r.x + r.w / 2, r.y + r.h / 2, Face::Regular, m.font, "No disks", t.dim, clip);
            return;
        };
        let (x, w) = (r.x + m.p(20.0), r.w - m.p(40.0));
        let icon = m.p(52.0);
        let mut y = r.y + m.p(18.0);
        s.blit(&art::drive_icon(icon, external), x, y, clip);
        let tx = x + icon + m.p(14.0);
        let tw = x + w - tx;
        font::draw(s, tx as f32, y + m.p(23.0), Face::Bold, m.f(17.0), &ui::ellipsize(Face::Bold, m.f(17.0), &title, tw), t.text, clip);
        font::draw(s, tx as f32, y + m.p(42.0), Face::Regular, m.small, &ui::ellipsize(Face::Regular, m.small, &sub, tw), t.dim, clip);
        y += icon + m.p(16.0);
        if let Some((used, total)) = usage {
            meter(s, m, Rect::new(x, y, w, m.p(14.0)), used, total);
            let text = format!("{} used · {} free", ui::human(used), ui::human(total.saturating_sub(used)));
            font::draw(s, x as f32, y + m.p(30.0), Face::Regular, m.small, &text, t.dim, clip);
            y += m.p(44.0);
        }
        let foot = r.bottom() - m.p(if self.note.is_empty() { 14.0 } else { 48.0 });
        rows.truncate(((foot - y) / m.p(36.0)).max(0) as usize);
        // A long status would run into its label.
        for (label, value, _) in &mut rows {
            *value = ui::ellipsize(Face::Regular, m.font, value, w - m.p(60.0) - font::measure(Face::Regular, m.font, label));
        }
        if !rows.is_empty() {
            Group { s, m, x, w, y }.rows(&rows);
        }
        for (i, l) in ui::wrap(&self.note, Face::Regular, m.small, w).iter().take(2).enumerate() {
            font::draw(s, x as f32, r.bottom() - m.p(28.0) + i as i32 * m.p(15.0), Face::Regular, m.small, l, t.dim, clip);
        }
    }

    /// The card of a sheet, as high as what it holds.
    fn card(&self, m: &M, b: Rect, sheet: &Sheet) -> Rect {
        let w = m.p(420.0).min(b.w - m.p(20.0));
        let lines = ui::wrap(&words(sheet), Face::Regular, m.small, w - m.p(40.0)).len() as i32;
        let more = match sheet {
            Sheet::Ask(_) => m.p(if self.admin { 72.0 } else { 108.0 }),
            Sheet::Run(_) => m.p(24.0),
            Sheet::Done { .. } => 0,
        };
        let h = m.p(44.0) + lines * m.p(15.0) + more + m.p(54.0);
        Rect::new((b.w - w) / 2, (b.h - h) / 2, w, h)
    }

    /// The line `i` of the form of an erase.
    fn form(&self, m: &M, c: Rect, i: i32) -> Rect {
        let n = if self.admin { 2 } else { 3 };
        Rect::new(c.x + m.p(110.0), c.bottom() - m.p(54.0) - (n - i) * m.p(36.0) + m.p(4.0), c.w - m.p(130.0), m.p(26.0))
    }

    fn draw_sheet(&mut self, s: &mut Surface, m: &M, sheet: &Sheet) {
        let t = theme::get();
        let clip = s.bounds();
        let c = self.card(m, clip, sheet);
        s.rounded(c, m.radius, t.window);
        s.rounded_border(c, m.radius, 1.0, t.card_border);
        let x = c.x + m.p(20.0);
        let w = c.w - m.p(40.0);
        let title = match sheet {
            Sheet::Ask(a) => format!("Erase “{}”?", a.disk.title()),
            Sheet::Run(r) => format!("Erasing “{}”", r.title),
            Sheet::Done { title, .. } => title.clone(),
        };
        font::draw(s, x as f32, c.y + m.p(28.0), Face::Bold, m.font, &ui::ellipsize(Face::Bold, m.font, &title, w), t.text, clip);
        let mut y = c.y + m.p(48.0);
        for l in ui::wrap(&words(sheet), Face::Regular, m.small, w) {
            font::draw(s, x as f32, y, Face::Regular, m.small, &l, t.dim, clip);
            y += m.p(15.0);
        }
        match sheet {
            Sheet::Ask(a) => {
                let (asc, desc) = font::metrics(Face::Regular, m.font);
                let base = |r: Rect| r.y + (r.h + asc - desc) / 2;
                let mut label = |r: Rect, text: &str| {
                    let tw = font::measure(Face::Regular, m.font, text);
                    font::draw(s, (r.x - m.p(10.0) - tw) as f32, base(r), Face::Regular, m.font, text, t.text, clip);
                };
                let (name, format, pass) = (self.form(m, c, 0), self.form(m, c, 1), self.form(m, c, 2));
                label(name, "Name:");
                label(format, "Format:");
                if !self.admin {
                    label(pass, "Password:");
                }
                ui::text_field(s, m, name, &a.label, "Name", !a.second, false);
                font::draw(s, format.x as f32, base(format), Face::Regular, m.font, "MS-DOS (FAT32)", t.dim, clip);
                self.hits.push((name, Hit::Do(Act::Name)));
                if !self.admin {
                    ui::text_field(s, m, pass, a.password.text(), "An administrator's password", a.second, true);
                    self.hits.push((pass, Hit::Do(Act::Password)));
                }
            }
            Sheet::Run(r) => meter(s, m, Rect::new(x, y - m.p(4.0), w, m.p(6.0)), r.status.done, r.status.total),
            Sheet::Done { .. } => {}
        }
    }

    fn sheet_buttons(&mut self, s: &mut Surface, m: &M) {
        let Some(sheet) = &self.sheet else { return };
        let c = self.card(m, s.bounds(), sheet);
        let (right, top, h) = (c.right() - m.p(20.0), c.bottom() - m.p(46.0), m.p(30.0));
        let (go, cancel) = match sheet {
            Sheet::Ask(_) => (Some("Erase"), true),
            Sheet::Run(_) => (None, true),
            Sheet::Done { .. } => (Some("Done"), false),
        };
        let mut right = right;
        if let Some(text) = go {
            let r = ui::button_rect(m, right, top, h, text);
            self.button(s, m, r, text, Act::Go, true);
            right = r.x - m.p(8.0);
        }
        if cancel {
            let r = ui::button_rect(m, right, top, h, "Cancel");
            self.button(s, m, r, "Cancel", Act::Cancel, false);
        }
    }

    /// Say where the controls are, for a test that has to click them, when that has changed.
    fn announce(&mut self) {
        let mut text = String::new();
        for (r, h) in &self.hits {
            let name = match h {
                Hit::Pick(Sel::Disk(n) | Sel::Volume(n)) => n.clone(),
                Hit::Do(a) => format!("{a:?}"),
            };
            text.push_str(&format!(" {name}@{},{}", r.x + r.w / 2, r.y + r.h / 2));
        }
        if text != self.said {
            println!("diskutil: controls{text}");
            self.said = text;
        }
    }
}

/// The small text of a sheet.
fn words(sheet: &Sheet) -> String {
    match sheet {
        Sheet::Ask(a) => {
            let all = if a.holds.is_empty() { String::new() } else { format!(", with {}", joined(&a.holds)) };
            format!("This deletes everything on the disk{all}. You can't undo it. On it now: {}.", if a.plan.was.is_empty() { "nothing this machine can read" } else { &a.plan.was })
        }
        Sheet::Run(r) if r.job.is_some() => String::from("Asking for an administrator…"),
        Sheet::Run(r) => format!("{}…", sentence(&r.status.phase).trim_end_matches('.')),
        Sheet::Done { text, .. } => text.clone(),
    }
}

fn meter(s: &mut Surface, m: &M, r: Rect, part: u64, whole: u64) {
    let round = m.f(4.0).min(r.h as f32 / 2.0);
    s.rounded(r, round, theme::get().track);
    if part > 0 && whole > 0 {
        let w = (r.w as u128 * part.min(whole) as u128 / whole as u128) as i32;
        s.rounded(Rect::new(r.x, r.y, w.clamp(r.h.min(r.w), r.w), r.h), round, theme::accent());
    }
}

fn draw(win: &mut Window, app: &mut App) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    app.draw(&mut s, &m);
    win.screen.px = s.px;
    win.present();
    win.set_menus(&app.menus());
    app.announce();
}

fn main() {
    if !load_fonts() {
        eprintln!("diskutil: cannot load the system fonts");
        std::process::exit(1);
    }
    let dark = dark_flag();
    read_theme(dark.is_some());
    if let Some(on) = dark {
        theme::set_dark(on);
    }
    let mut win = match Window::open("Disk Utility", 800, 500) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("diskutil: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_style(FULL);
    // Watch first and read after, so nothing that happens in between is missed.
    let volumes = watch_volumes();
    let mut app = App::new(win.full(), dark.is_some());
    println!("diskutil: window {}, {} palette", win.id, if theme::dark() { "dark" } else { "light" });
    let fds: Vec<i32> = volumes.into_iter().collect();
    draw(&mut win, &mut app);
    'run: loop {
        let left = app.pace().map(|p| p.saturating_sub(app.looked.elapsed()));
        let mut wake = window::wait(left.map_or(-1, |d| d.as_millis() as i64), &fds);
        let mut dirty = false;
        for _ in 0..BATCH_MAX {
            match wake {
                Wake::Event(_, e) => match app.event(&mut win, e) {
                    Some(d) => dirty |= d,
                    None => break 'run,
                },
                Wake::Ready => {
                    fds.iter().for_each(|&f| drain(f));
                    dirty |= app.reload();
                }
                Wake::Idle => break,
            }
            wake = window::wait(0, &fds);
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
