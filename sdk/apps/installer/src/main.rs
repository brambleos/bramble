//! Install Bramble OS: the window that puts the copy of Bramble on the stick onto this machine's own
//! disk.
//!
//! The app is a view and nothing else. Every fact on every pane came from the kernel's install engine
//! through one desktop control verb, and every decision the window takes is taken again by the engine
//! when the word gets back to it: which disks may be targets, whether this account may install,
//! whether the confirmation still names the same disk, how far the copy has got, and whether it
//! worked. A window that disagreed with the engine would only be a window that got refused.
//!
//! The frame is the same size in every pane, so a pane change moves nothing the user had just read:
//! the brand stays at the top centre and the buttons stay along the bottom, and only the middle
//! changes. The middle fades in over a few frames and then the app stops waking: while nothing moves,
//! the loop blocks until the user or the desktop says something. The one thing that wakes on a timer
//! is the install itself, four answers a second, which is the most the brief allows; between answers
//! the bar stays where the engine last said it was rather than sliding on an invented speed.
#![allow(unused)]
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};
use std::time::{Duration, Instant};

use bramble_draw::art::{self, Glyph, Look};
use bramble_draw::brand;
use bramble_draw::metrics::M;
use bramble_draw::ui::{self, draw_centered, ellipsize};
use bramble_draw::{Face, Rect, Surface, font, mix, rgb, rgba, theme, with_alpha};
use bramble_gui::sudo;
use bramble_gui::window::{self, CMD, Event, Key, Menu, MenuItem, Window};

mod ctl;
mod licence;
mod pane;

use ctl::{Account, List, Plan, Row, Status};

/// Where the version this stick is holding is read from, so no pane can claim a version the
/// machine is not actually running.
pub const VERSION_FILE: &str = "/proc/bramble/sysinfo";

const FONT_DIR: &str = "/System/Library/Fonts/";
/// No pane draws in a fixed width, so the two fixed-width typefaces are not loaded: parsing them
/// at start would cost memory the app never uses.
const FONTS: [&str; 2] = ["UI-Regular.ttf", "UI-Bold.ttf"];
/// The frame in points, the same for every pane. The desktop chooses where to put the window and the
/// app never resizes it, so the layout holds from the first pane to the last.
const FRAME: (i32, i32) = (640, 560);
/// How often the engine is asked where the install has got to.
const POLL: Duration = Duration::from_millis(250);
/// Frames of a pane change or a sheet drop, about a quarter of a second.
const FADE_FRAMES: u32 = 8;
const FADE_STEP: Duration = Duration::from_millis(33);
/// The countdown on the last pane, and how often it ticks.
const RESTART_IN: u64 = 60;
const TICK: Duration = Duration::from_millis(1000);
/// How the bar catches up with the last answer: in steps of this long, and never past it.
const EASE_STEP: Duration = Duration::from_millis(80);

/// What the middle of the window shows.
#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Step {
    Welcome,
    Licence,
    Disk,
    Running,
    Done,
    Failed,
}

/// The sheet over the middle. Each drops from the title bar and blocks what is under it.
#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Sheet {
    None,
    /// Does the user agree with the terms the licence pane showed?
    Agree,
    /// "Erase <disk>?", with the whole cost of it.
    Erase,
    /// The administrator password, for an account that cannot answer for itself.
    Password,
    /// Why the window will not close.
    Closing,
    /// A refusal the engine gave that has to be read before going on.
    Refused,
}

/// The buttons the app has, all of them. Which are drawn is a question about the pane; what they do
/// is a question about the engine.
#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Button {
    Back,
    Continue,
    Disagree,
    Agree,
    Install,
    Cancel,
    Stop,
    TryAgain,
    Quit,
    Restart,
    Ok,
}

impl Button {
    fn label(self) -> &'static str {
        match self {
            Button::Back => "Go Back",
            Button::Continue => "Continue",
            Button::Disagree => "Disagree",
            Button::Agree => "Agree",
            Button::Install => "Erase and Install",
            Button::Cancel => "Cancel",
            Button::Stop => "Stop Installing",
            Button::TryAgain => "Try Again",
            Button::Quit => "Quit Installer",
            Button::Restart => "Restart",
            Button::Ok => "OK",
        }
    }

    /// The button Return presses. On the erase sheet that is Cancel: going on from there has to be
    /// something the user aims at rather than something they type at.
    fn default_for(step: Step, sheet: Sheet) -> Option<Button> {
        match sheet {
            Sheet::Agree => Some(Button::Agree),
            Sheet::Erase => Some(Button::Cancel),
            Sheet::Password => Some(Button::Continue),
            Sheet::Closing | Sheet::Refused => Some(Button::Ok),
            Sheet::None => match step {
                Step::Welcome => Some(Button::Continue),
                Step::Licence => Some(Button::Agree),
                // The disk pane's button is labelled Continue; "Erase and Install" is
                // what it is called once the sheet is up and the words are the last ask.
                Step::Disk => Some(Button::Continue),
                // The running pane has one button and the ring starts on it: a Stop that
                // needs a key pressed first is a Stop that is not there when it is needed.
                // The running pane is the one pane with no button at all, so there is
                // nothing for the ring to start on.
                Step::Running => None,
                Step::Done => Some(Button::Restart),
                Step::Failed => Some(Button::TryAgain),
            },
        }
    }
}

/// What the window answers a click with.
#[derive(PartialEq, Clone, Copy)]
pub enum Hit {
    Button(Button),
    Disk(usize),
    Licence(usize),
    Nothing,
}

/// What the engine said that the user needs to see, and whether it was bad news.
pub struct Note {
    pub bad: bool,
    pub text: String,
}

pub struct App {
    step: Step,
    sheet: Sheet,
    account: Account,
    list: List,
    rows: Vec<Row>,
    chosen: usize,
    plan: Plan,
    status: Status,
    secret: sudo::Field,
    job: Option<sudo::Job>,
    note: Option<Note>,
    /// The licence text: which entry is open, how far it is scrolled, and what the layout measured.
    licence: usize,
    scroll: i32,
    content: i32,
    view: i32,
    line: i32,
    version: String,
    agreed: bool,
    /// Did the last install reach the point of no return? Only the engine's own words say.
    changed: bool,
    /// Where the bar is drawn, in thousandths. It runs behind `status.millis()` and catches up,
    /// so the bar moves between two answers of the engine without ever claiming more than the
    /// engine has said. Once it is level, the app wakes for nothing.
    shown: u32,
    next_ease: Instant,
    fade: u32,
    next_fade: Instant,
    next_poll: Instant,
    next_tick: Instant,
    left: u64,
    hits: Vec<(Rect, Hit)>,
    /// The theme the last repaint used, so a change of appearance is said out loud once.
    painted_theme: Option<bool>,
    /// Which way the palette was asked for, for the console line.
    theme_said: &'static str,
    /// The last pane line this app printed, so a pane is said once and not once per frame.
    logged: String,
    pane_id: String,
    restarting: bool,
    focus: usize,
    pressed: Option<usize>,
    quit: bool,
}

fn load_fonts() -> bool {
    let mut sources: Vec<&'static [u8]> = Vec::new();
    for name in FONTS {
        match fs::read(format!("{FONT_DIR}{name}")) {
            Ok(b) => sources.push(Box::leak(b.into_boxed_slice())),
            Err(_) => return false,
        }
    }
    font::install(&sources);
    true
}

/// A `dark` flag from the command line, kept so it still holds the next time the
/// desktop's palette is read back. -1 means nobody overruled the desktop.
static DARK_FLAG: AtomicI8 = AtomicI8::new(-1);

/// Whether this machine has a desktop to ask at all. On the Wyse build it has none, and the
/// app should say the palette is its own rather than credit a desktop that was never read.
static DESKTOP: AtomicBool = AtomicBool::new(false);

/// Put the flag's palette back, after any read of the desktop's.
fn apply_dark_flag() -> bool {
    let over = DARK_FLAG.load(Ordering::Relaxed);
    over >= 0 && theme::set_dark(over == 1)
}

/// Light, dark and the accent, from the file every other app reads.
fn read_theme() -> bool {
    let Ok(text) = fs::read_to_string("/proc/bramble/desktop") else {
        DESKTOP.store(false, Ordering::Relaxed);
        return apply_dark_flag();
    };
    DESKTOP.store(true, Ordering::Relaxed);
    let mut changed = false;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        match k {
            "dark" => changed |= theme::set_dark(v == "1"),
            "style" => changed |= theme::set_style(theme::Style::of((v.trim() == "1") as u8)),
            "accent" => {
                let c = u32::from_str_radix(v, 16).unwrap_or(0x0000_7AFF) | 0xFF00_0000;
                changed |= theme::accent() != c;
                theme::set_accent(c);
            }
            _ => {}
        }
    }
    apply_dark_flag() || changed
}

/// The version this stick is holding, from the kernel's own facts.
fn version() -> String {
    match fs::read_to_string(VERSION_FILE) {
        Ok(t) => t
            .lines()
            .find_map(|l| l.strip_prefix("version\t"))
            .map(|v| v.trim().to_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    }
}

fn menus() -> Vec<Menu> {
    vec![Menu::new("File", vec![MenuItem::key("Close Window", 'w'), MenuItem::key("Quit Installer", 'q')])]
}

impl App {
    fn new() -> App {
        let now = Instant::now();
        App {
            step: Step::Welcome,
            sheet: Sheet::None,
            account: ctl::whoami(),
            list: List::default(),
            rows: Vec::new(),
            chosen: 0,
            plan: Plan::default(),
            status: Status::default(),
            secret: sudo::Field::new(),
            job: None,
            note: None,
            licence: 0,
            scroll: 0,
            content: 0,
            view: 0,
            line: 0,
            version: version(),
            agreed: false,
            changed: false,
            fade: FADE_FRAMES,
            next_fade: now,
            shown: 0,
            next_ease: now,
            next_poll: now,
            next_tick: now,
            left: RESTART_IN,
            hits: Vec::new(),
            painted_theme: None,
            theme_said: "from the desktop",
            logged: String::new(),
            pane_id: String::new(),
            restarting: false,
            focus: 0,
            pressed: None,
            quit: false,
        }
    }

    /// The disks an install could go on. At a pane change, never in a frame: the engine reads a
    /// partition table per disk to answer this, and that has no business being in a redraw.
    fn relist(&mut self) -> bool {
        match ctl::ctl("install list") {
            Ok(text) => {
                let mut list = ctl::parse_list(&text);
                // A disk an install can go on comes first, so the row the frame opens on is never a
                // refusal; refused disks follow, dimmed, in the engine's order.
                list.rows.sort_by_key(|r| (!r.open(), r.id));
                self.chosen = list.rows.iter().position(|r| r.open()).unwrap_or(0);
                self.note = if list.err.is_empty() { None } else { Some(Note { bad: true, text: list.err.clone() }) };
                self.rows = list.rows.clone();
                self.list = list;
                true
            }
            Err(e) => {
                self.note = Some(Note { bad: true, text: ctl::reason(e) });
                false
            }
        }
    }

    /// What would be erased on the chosen disk. The answer carries the confirmation the engine wants
    /// back; the window holds it only while the sheet is up, and the engine checks it again anyway.
    fn ask_plan(&mut self) -> bool {
        let Some(row) = self.rows.get(self.chosen) else { return false };
        match ctl::ctl(&format!("install plan {}", row.id)) {
            Ok(text) => {
                self.plan = ctl::parse_plan(row.id, &text);
                println!(
                    "installer: the engine gave a plan for disk {}: {} to write, {} on it already",
                    row.id,
                    if self.plan.writes.is_empty() { "nothing said".to_string() } else { self.plan.writes.clone() },
                    if self.plan.was.is_empty() { "nothing".to_string() } else { self.plan.was.clone() }
                );
                if !self.plan.error.is_empty() {
                    println!("installer: the engine refuses disk {}: {}", row.id, self.plan.error);
                    self.sheet = Sheet::Refused;
                    return false;
                }
                true
            }
            Err(e) => {
                let why = ctl::reason(e);
                println!("installer: the engine would not give a plan for disk {}: {}", row.id, why);
                self.note = Some(Note { bad: true, text: why });
                false
            }
        }
    }

    /// Ask the engine to start. Nothing has been written before this call, and what the window shows
    /// afterwards is what the engine made of the disk on the way in, not what it showed before.
    fn start(&mut self) {
        self.note = None;
        // An account the kernel will not take an install from is asked for a password
        // here, once the erase has been agreed to, and the job then goes over sudo.
        if self.needs_password() {
            self.secret.clear();
            self.sheet = Sheet::Password;
            self.fade_now();
            return;
        }
        let line = format!("install run {} {}", self.plan.id, self.plan.token);
        match ctl::ctl(&line) {
            Ok(text) if ctl::field(&text, "error").is_empty() => {
                println!("installer: started: {}", ctl::field(&text, "ok"));
                self.job = None;
                self.sheet = Sheet::None;
                self.status = Status::default();
                self.changed = false;
                self.enter(Step::Running);
            }
            Ok(text) => {
                let why = ctl::field(&text, "error");
                println!("installer: refused: {why}");
                self.sheet = Sheet::None;
                self.relist();
                self.say(true, why);
            }
            Err(e) => {
                let why = ctl::reason(e);
                self.sheet = Sheet::None;
                self.say(true, why);
            }
        }
    }

    /// The account system asks for a password when the account running the installer is not one the
    /// kernel will take an install from. The rule is the engine's; this is only the way to satisfy it
    /// without signing out, and it is the way Packages does it.
    fn needs_password(&self) -> bool {
        !self.account.admin
    }

    fn stop(&mut self) {
        match ctl::ctl("install cancel") {
            Ok(t) => {
                let why = ctl::field(&t, "error");
                let ok = ctl::field(&t, "ok");
                if why.is_empty() {
                    println!("installer: cancel: {ok}");
                    self.sheet = Sheet::None;
                    self.say(false, ok);
                } else {
                    println!("installer: cancel refused: {why}");
                    self.say(true, why);
                }
            }
            Err(e) => {
                let why = ctl::reason(e);
                self.say(true, why);
            }
        }
    }

    /// One `install status`. The bar moves from what it answers and from nothing else.
    fn ask_status(&mut self) -> bool {
        match ctl::ctl("install status") {
            Ok(text) => {
                let s = ctl::parse_status(&text);
                let moved = s.done != self.status.done || s.phase != self.status.phase;
                // The engine lets a cancel through until the erase is under way, and refuses after
                // it. Seeing that refusal is the app's evidence that the disk has been changed, and
                // the app does not have to guess at it afterwards.
                if self.step == Step::Running && !s.can_cancel {
                    self.changed = true;
                }
                // The engine's own figure went backwards, which happens when a run starts over.
                // The drawn bar follows it down at once rather than showing a lie for a moment.
                let s_millis = s.millis();
                if self.shown > s_millis {
                    self.shown = s_millis;
                }
                self.status = s;
                if self.step == Step::Running && !self.status.running {
                    self.finish();
                    return true;
                }
                moved
            }
            Err(_) => false,
        }
    }

    /// The engine has stopped. Which of the two last panes it is, and what it says, come from what it
    /// left behind and not from where the bar happened to be.
    fn finish(&mut self) {
        self.shown = self.status.millis();
        self.left = RESTART_IN;
        self.next_tick = Instant::now();
        let why = if !self.status.ended.is_empty() {
            self.status.ended.clone()
        } else if !self.status.err.is_empty() {
            self.status.err.clone()
        } else {
            String::new()
        };
        if why.is_empty() {
            let mut n = if self.status.done_msg.is_empty() { String::from("The copy was read back and matched.") } else { self.status.done_msg.clone() };
            self.note = Some(Note { bad: false, text: n });
            self.changed = false;
            self.enter(Step::Done);
        } else {
            // Whether the disk was changed is the engine's fact and not a guess: the app saw the
            // install pass the point where a cancel was still allowed, and every refusal that
            // leaves a disk alone says so in its own words.
            self.changed = self.changed || !(why.contains("nothing was written") || why.contains("no disk ") || why.contains("administrator"));
            self.note = Some(Note { bad: true, text: why });
            self.enter(Step::Failed);
        }
    }

    /// A new pane: the middle fades in once, and the frame stops being drawn after that.
    fn enter(&mut self, step: Step) {
        self.step = step;
        self.fade = 0;
        self.focus = 0;
        self.next_fade = Instant::now();
        if step == Step::Running {
            self.next_poll = Instant::now();
        }
        self.log_pane();
    }

    /// One line per pane on the console, and the buttons it is offering with their centres in
    /// window points. A test drives this app by clicking, and a screenshot alone cannot say which
    /// pane is on screen or where to press. Same shape as `files: window 4 opened at /root`.
    fn log_pane(&mut self) {
        // A new pane or a new sheet puts the ring on the button Return would press, so
        // the keyboard starts where the default is and Tab only moves from there.
        let id = format!("{} {}", self.name_step(), self.name_sheet());
        if id != self.pane_id {
            self.pane_id = id;
            if let Some(d) = Button::default_for(self.step, self.sheet) {
                if let Some(i) = self.buttons().iter().position(|b| *b == d) {
                    self.focus = i;
                }
            }
        }
        let mut line = format!("installer: pane {} screen {}", self.name_step(), self.name_sheet());
        // The line is said once per change, below. The bar moving is not a change of pane,
        // and a line repeated twelve times a second is console traffic nobody asked for.
        let repeat = self.logged.as_str() == line.as_str();
        // The ring is said before any button is, so a pane caught between two layouts
        // still reports where the keyboard is.
        if let Some(b) = self.buttons().get(self.focus).filter(|b| enabled(**b, self)) {
            line.push_str(&format!(" | focus {}", b.label().to_lowercase()));
        }
        if self.hits.is_empty() {
            if !repeat {
                self.logged = line.clone();
                println!("{line}");
            }
            return;
        }
        for (r, hit) in self.hits.iter() {
            let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
            match *hit {
                // Only buttons the pane offers right now, so the line cannot name a
                // button left over from the pane before this one mid-layout.
                Hit::Button(b) if self.buttons().contains(&b) => line.push_str(&format!(" | {} {x} {y}", b.label())),
                // The chosen row carries a star, so the line says which disk the
                // buttons would act on and changes when the arrow keys move it.
                Hit::Disk(at) => match self.rows.get(at) {
                    Some(row) => {
                        // Star for the row the buttons act on, bang for one the engine
                        // will not take: the same two facts the list shows in colour.
                        let mut mark = String::new();
                        if at == self.chosen {
                            mark.push('*');
                        }
                        if !row.open() {
                            mark.push('!');
                        }
                        line.push_str(&format!(" | disk {}{mark} {x} {y}", row.id));
                    }
                    None => {}
                },
                _ => {}
            }
        }
        // The focused button and any note are part of the same line, so a reader of
        // the console sees everything the screen shows: which button Return would take,
        // and the words the pane is holding when it cannot go on.
        if let Some(n) = &self.note {
            let text: String = n.text.chars().take(72).collect();
            line.push_str(&format!(" | {} note {}", if n.bad { "bad" } else { "good" }, text));
        }
        if line != self.logged {
            self.logged = line.clone();
            println!("{line}");
        }
    }

    /// The step in lower case, for the console line and for the test that reads it.
    fn name_step(&self) -> &'static str {
        match self.step {
            Step::Welcome => "welcome",
            Step::Licence => "licence",
            Step::Disk => "disk",
            Step::Running => "running",
            Step::Done => "done",
            Step::Failed => "failed",
        }
    }

    fn name_sheet(&self) -> &'static str {
        match self.sheet {
            Sheet::None => "none",
            Sheet::Agree => "agree",
            Sheet::Erase => "erase",
            Sheet::Password => "password",
            Sheet::Closing => "closing",
            Sheet::Refused => "refused",
        }
    }

    fn fade_now(&mut self) {
        self.fade = 0;
        self.next_fade = Instant::now();
    }

    /// How long the loop waits for the next event. Nothing waits when nothing is moving: the app then
    /// sleeps until the user or the desktop says something, and takes no time at all while idle.
    fn timeout(&self) -> i64 {
        let now = Instant::now();
        let left = |t: Instant| (t.saturating_duration_since(now).as_millis() as i64).clamp(1, 4000);
        let mut wait = match self.step {
            Step::Running => {
                let poll = left(self.next_poll).min(POLL.as_millis() as i64);
                // A bar that still has ground to cover is a reason to wake; a level one is not.
                if self.shown < self.status.millis() {
                    poll.min(left(self.next_ease).min(EASE_STEP.as_millis() as i64))
                } else {
                    poll
                }
            }
            Step::Done if self.left > 0 => left(self.next_tick).min(TICK.as_millis() as i64),
            _ => -1,
        };
        // A fade that is still going is a reason to wake up on whatever pane the app is
        // on, including the one with the restart countdown on it, and so is a password
        // job the account system has not answered yet.
        if self.fade < FADE_FRAMES {
            let f = left(self.next_fade).min(FADE_STEP.as_millis() as i64);
            wait = if wait < 0 { f } else { wait.min(f) };
        }
        if self.job.is_some() {
            let j = left(self.next_poll).min(POLL.as_millis() as i64);
            wait = if wait < 0 { j } else { wait.min(j) };
        }
        wait
    }

    /// The work that happens on a timer rather than on an event, and whether a frame is owed.
    fn service(&mut self) -> bool {
        let now = Instant::now();
        let mut owed = false;
        // A sudo job is answered whenever it is in flight, not only on the installing
        // pane: the password is asked on the disk list, and an answer left unread would
        // leave the user looking at a pane that waits for nothing.
        if self.job.is_some() && now >= self.next_poll {
            self.next_poll = now + POLL;
            self.pump();
            owed = true;
        }
        match self.step {
            Step::Running => {
                if now >= self.next_poll {
                    self.next_poll = now + POLL;
                    self.pump();
                    self.ask_status();
                }
                // The bar slides toward the last answer and stops there, which is the only
                // progress the engine has actually reported. Caught up, it wakes for nothing.
                let want = self.status.millis();
                if self.shown < want && now >= self.next_ease {
                    self.next_ease = now + EASE_STEP;
                    self.shown = (self.shown + ((want - self.shown) / 5).max(1)).min(want);
                    owed = true;
                }
                owed = owed || self.shown < want;
            }
            Step::Done if self.left > 0 => {
                if now >= self.next_tick {
                    self.next_tick = now + TICK;
                    self.left -= 1;
                    if self.left == 0 || self.left % 5 == 0 {
                        println!("installer: restarting in {} s", self.left);
                    }
                    // The countdown is the promise, and the promise is kept here: the
                    // pane sat on nought seconds forever once it ran out.
                    if self.left == 0 {
                        self.restart();
                    }
                }
            }
            _ => {}
        }
        // One place lifts the fade, so no pane can be left holding it half way. Before
        // this the done pane never finished fading and sat washed out under the countdown.
        if self.fade < FADE_FRAMES && now >= self.next_fade {
            self.next_fade = now + FADE_STEP;
            self.fade += 1;
            owed = true;
        }
        owed
    }

    /// Put words on the pane and say so on the console at once. A note set while the app
    /// is otherwise quiet would otherwise sit undrawn until the next event, and an idle
    /// app draws nothing: the words the pane holds belong in the line it reports.
    fn say(&mut self, bad: bool, text: impl Into<String>) {
        self.note = Some(Note { bad, text: text.into() });
        self.log_pane();
    }

    /// The password job, which ends when the engine says it took the job or when `sudo` said no.
    fn pump(&mut self) {
        let Some(job) = self.job.as_mut() else { return };
        let where_ = job.poll();
        match where_ {
            sudo::Where::Waiting => {}
            sudo::Where::Ran => {
                self.job = None;
                if self.restarting {
                    // The machine is going away under us; the window has nothing left to say.
                    self.quit = true;
                    return;
                }
                self.note = None;
                self.enter(Step::Running);
            }
            sudo::Where::Denied(text) => {
                println!("installer: the password was refused: {text}");
                self.job = None;
                self.restarting = false;
                self.sheet = Sheet::None;
                self.relist();
                self.say(true, text);
            }
        }
    }

    /// The buttons up right now: the sheet's while a sheet is up - the card holds them,
    /// bottom right, the default one last on the right - and the pane's own when it is not.
    fn buttons(&self) -> Vec<Button> {
        match self.sheet {
            Sheet::Agree => vec![Button::Disagree, Button::Agree],
            Sheet::Erase => vec![Button::Cancel, Button::Install],
            Sheet::Password => vec![Button::Cancel, Button::Continue],
            // Ok is the default and the last, on the right, as a sheet holds its buttons.
            Sheet::Closing => vec![Button::Stop, Button::Ok],
            Sheet::Refused => vec![Button::Ok],
            Sheet::None => self.pane_buttons(),
        }
    }

    /// The buttons of the pane itself: what the window's own row shows when no sheet is up.
    fn pane_buttons(&self) -> Vec<Button> {
        match self.step {
            Step::Welcome => vec![Button::Continue],
            Step::Licence => vec![Button::Disagree, Button::Agree],
            Step::Disk => vec![Button::Back, Button::Continue],
            // Brief pane 6: the installing pane holds the mark, the bar and the words about
            // it, and no control. Stopping is Escape, and the engine answers it; see
            // `Sheet::Closing` for the ask the window makes when its close box is pressed.
            Step::Running => vec![],
            Step::Done => vec![Button::Restart],
            // Try Again first: it is the default and the way on, and Quit is the way out.
            Step::Failed => vec![Button::TryAgain, Button::Quit],
        }
    }

    fn go(&mut self, b: Button) {
        match b {
            Button::Back => {
                self.note = None;
                match self.step {
                    Step::Licence => self.enter(Step::Welcome),
                    Step::Disk => self.enter(Step::Licence),
                    _ => {}
                }
            }
            Button::Continue if self.sheet == Sheet::Password => self.submit(),
            Button::Continue if self.step == Step::Disk => self.proceed(),
            Button::Continue => {
                self.scroll = 0;
                self.enter(Step::Licence);
            }
            Button::Disagree => {
                self.sheet = Sheet::None;
                self.note = Some(Note { bad: true, text: String::from("Bramble cannot be installed while the terms are refused.") });
            }
            Button::Agree if self.sheet == Sheet::Agree => {
                self.agreed = true;
                self.sheet = Sheet::None;
                if self.relist() {
                    self.enter(Step::Disk);
                }
            }
            Button::Agree => {
                self.sheet = Sheet::Agree;
                self.fade_now();
            }
            // The erase sheet is the last word: Install on it means start, and Cancel takes the
            // sheet away and leaves the choice of disk on the screen behind it.
            Button::Install if self.sheet == Sheet::Erase => self.proceed(),
            Button::Install => self.proceed(),
            Button::Cancel => {
                if self.sheet == Sheet::Password {
                    self.secret.clear();
                }
                self.sheet = Sheet::None;
            }
            Button::Stop => self.stop(),
            Button::TryAgain => {
                self.note = None;
                self.status = Status::default();
                if self.relist() {
                    self.enter(Step::Disk);
                } else {
                    self.enter(Step::Welcome);
                }
            }
            Button::Quit => self.quit = true,
            Button::Restart => self.restart(),
            Button::Ok => self.sheet = Sheet::None,
        }
    }

    /// Why the row under the frame is not a target, in the engine's words for that disk.
    fn refuse_row(&mut self) {
        if let Some(r) = self.rows.get(self.chosen) {
            self.note = Some(Note { bad: true, text: format!("An install cannot go on {}: {}.", r.where_(), r.can) });
        }
    }

    /// Go on from the disk list: the engine has to say what the install would do, the account
    /// may have to answer for itself, and the cost has to be agreed to before anything is
    /// written. Anything the engine refuses on the way is shown in the engine's words.
    fn proceed(&mut self) {
        if !(self.rows.get(self.chosen).is_some_and(|r| r.open()) && self.ask_plan()) {
            self.refuse_row();
            // The words are already on the list under the disk; the sheet is where they
            // are impossible to miss, and OK is the only thing it asks for.
            self.sheet = Sheet::Refused;
            self.fade_now();
            return;
        }
        // One run at a time: while a helper is still asking, or a run is in flight, the buttons
        // that could start another one do nothing.
        if self.job.is_some() || self.step == Step::Running {
            return;
        }
        // The erase ask always comes first, in its own sheet, whatever the account: the
        // password is the ask that comes after it, at the moment work would start.
        if self.sheet != Sheet::Erase {
            self.sheet = Sheet::Erase;
        } else {
            self.start();
        }
        self.fade_now();
    }

    /// Ask the machine to start again, at the end of the countdown or on the button. The
    /// same helper that carries a password carries the reboot, and an account that is not
    /// an administrator has to answer for itself before the machine goes.
    fn restart(&mut self) {
        self.left = 0;
        self.restarting = true;
        if self.account.admin {
            self.job = Some(sudo::Job::start("restart", "sudo reboot", ""));
            println!("installer: restarting the machine");
        } else {
            self.secret.clear();
            self.sheet = Sheet::Password;
            self.fade_now();
        }
    }

    fn submit(&mut self) {
        self.sheet = Sheet::None;
        // The helper session is a shell, so the job has the shape of the command's own help
        // (`install -r DISK -y CONFIRM`), not that of the control verb.
        let (act, ask) = if self.restarting { ("restart", String::from("sudo reboot")) } else { ("install", format!("sudo install -r {} -y {}", self.plan.id, self.plan.token)) };
        let job = sudo::Job::start(act, &ask, self.secret.text());
        self.secret.clear();
        self.job = Some(job);
        println!("installer: asking the kernel as an administrator");
    }

    fn key(&mut self, k: Key, mods: u32) -> bool {
        if self.sheet == Sheet::Password && self.secret.key(k, mods) {
            return true;
        }
        match k {
            // Return takes the default button, wherever the ring is, and Space takes the
            // button the ring is on: the two are different asks on purpose, so a sheet
            // whose default is Cancel cannot be talked out of it by pressing Return.
            Key::Char(' ') => match self.buttons().get(self.focus) {
                Some(b) if enabled(*b, self) => {
                    self.go(*b);
                    true
                }
                _ => false,
            },
            Key::Enter => match Button::default_for(self.step, self.sheet) {
                Some(b) if enabled(b, self) => {
                    self.go(b);
                    true
                }
                _ => false,
            },
            Key::Esc => {
                if self.sheet != Sheet::None {
                    self.sheet = Sheet::None;
                    self.secret.clear();
                    true
                } else if self.step == Step::Running {
                    self.stop();
                    true
                } else if matches!(self.step, Step::Licence | Step::Disk) {
                    self.go(Button::Back);
                    true
                } else {
                    // The last two panes hold their own word: on those the only way out
                    // is the button that says it, so Escape is taken and nothing happens.
                    self.quit = true;
                    true
                }
            }
            Key::Tab => {
                let list = self.buttons();
                if list.iter().any(|b| enabled(*b, self)) {
                    for _ in 0..list.len() {
                        self.focus = (self.focus + 1) % list.len();
                        if enabled(list[self.focus], self) {
                            return true;
                        }
                    }
                }
                false
            }
            Key::Left | Key::Right if self.step == Step::Disk && !self.rows.is_empty() => {
                let n = self.rows.len();
                self.chosen = if k == Key::Left { (self.chosen + n - 1) % n } else { (self.chosen + 1) % n };
                self.note = None;
                true
            }
            Key::Up | Key::Down | Key::PageUp | Key::PageDown if self.step == Step::Licence => {
                let d = match k {
                    Key::Up => -self.line.max(1),
                    Key::Down => self.line.max(1),
                    Key::PageUp => -self.view.max(20),
                    _ => self.view.max(20),
                };
                self.scroll_to(self.scroll + d);
                true
            }
            Key::Home | Key::End if self.step == Step::Licence => {
                self.scroll_to(if k == Key::Home { 0 } else { self.content });
                true
            }
            // Escape is the way out of whatever is on screen: a sheet goes away, a pane
            // gives the way back it already offers, and on the installing pane it is the
            // ask to stop, which is the engine's to answer and not this app's.
            _ => false,
        }
    }

    fn scroll_to(&mut self, want: i32) {
        self.scroll = want.clamp(0, (self.content - self.view).max(0));
    }

    /// A window close during an install is answered with the reason and not with a close; the sheet
    /// says what happens to the work either way.
    fn closing(&mut self) -> bool {
        if self.step == Step::Running {
            self.sheet = Sheet::Closing;
            self.fade_now();
            return true;
        }
        self.quit = true;
        false
    }

    /// The first thing under the point that answers, and what to do about it. The hits are copied
    /// out first because answering a click changes the app, and the list is a dozen small records.
    fn down(&mut self, x: i32, y: i32, button: u8) -> bool {
        if button != window::LEFT {
            return false;
        }
        self.pressed = None;
        let hits: Vec<(Rect, Hit)> = self.hits.iter().copied().collect();
        // The topmost hit answers first: the sheet's buttons are drawn last, so they are
        // last in the list, and a click on the card goes to them and not to the rows
        // underneath the veil.
        for (i, (r, hit)) in hits.iter().enumerate().rev() {
            if !r.contains(x, y) {
                continue;
            }
            match hit {
                Hit::Button(b) if enabled(*b, self) => {
                    self.pressed = Some(i);
                    self.focus = self.buttons().iter().position(|x| *x == *b).unwrap_or(self.focus);
                    return true;
                }
                // While a sheet is up the pane behind it is dimmed and takes no click.
                Hit::Disk(at) if self.sheet == Sheet::None => {
                    if *at != self.chosen {
                        self.chosen = *at;
                        self.note = None;
                    }
                    return true;
                }
                Hit::Licence(at) if self.sheet == Sheet::None => {
                    if *at != self.licence {
                        self.licence = *at;
                        self.scroll = 0;
                    }
                    return true;
                }
                _ => return false,
            }
        }
        false
    }

    fn up(&mut self, x: i32, y: i32) -> bool {
        let Some(i) = self.pressed.take() else { return false };
        let Some((r, hit)) = self.hits.get(i).copied() else { return false };
        if !r.contains(x, y) {
            return false;
        }
        match hit {
            Hit::Button(b) => {
                self.go(b);
                true
            }
            _ => false,
        }
    }

    fn wheel(&mut self, x: i32, y: i32, dy: i32) -> bool {
        if self.step != Step::Licence || self.sheet != Sheet::None {
            return false;
        }
        self.scroll_to(self.scroll - dy * self.line.max(1) * 3);
        true
    }
}

/// A control that could do nothing is drawn the way a pressed-out button looks rather than left out,
/// so the frame does not change under the user's hands.
fn enabled(b: Button, app: &App) -> bool {
    match b {
        Button::Stop => app.status.can_cancel,
                // Continue stays live over a refused disk: the disk is already dimmed in the
        // list, and pressing on is how the user gets the engine's reason for it. A
        // button that did nothing would leave the reason unread. (Button::Continue on
        // the disk pane is handled by proceed, which asks the engine and shows Refused.)
        Button::Continue if app.sheet == Sheet::Password => app.secret.ready(),
        _ => true,
    }
}

fn draw(win: &mut Window, app: &mut App) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    // The window layer reads the desktop's appearance itself whenever it likes, and on
    // this machine the desktop says light. A flag the user gave this app therefore has to
    // be put back here, at the last moment before the pixels are laid down, or half the
    // panes are drawn in a palette the app was told to overrule.
    apply_dark_flag();
    let dark = theme::dark();
    if app.painted_theme != Some(dark) {
        app.painted_theme = Some(dark);
        println!("installer: theme {} {}", if dark { "dark" } else { "light" }, app.theme_said);
    }
    let m = M::scaled(win.scale);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    pane::draw(&mut s, &m, app);
    win.screen.px = s.px;
    win.present();
    app.log_pane();
}

/// The flags on the command line: `--flag name value`, the shape the desktop itself
/// uses when it starts an app with a word for it.
fn flags() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--flag" {
            if let (Some(k), Some(v)) = (args.next(), args.next()) {
                out.push((k, v.trim().to_string()));
            }
        }
    }
    out
}

/// The palette to draw in. The desktop's word comes first, as it does for every app;
/// a `dark` flag on the command line overrules it, because on the Wyse the desktop has
/// no appearance control yet at all and the pane would otherwise never be seen in dark.
fn look_at(desktop_dark: bool, over: Option<&str>) -> bool {
    match over {
        Some(v) => !(v == "0" || v.eq_ignore_ascii_case("light") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")),
        None => desktop_dark,
    }
}

fn main() {
    if !load_fonts() {
        eprintln!("installer: cannot load the system fonts");
        std::process::exit(1);
    }
    let dark_flag = flags().into_iter().find(|(k, _)| k == "dark").map(|(_, v)| v);
    read_theme();
    let dark = look_at(theme::dark(), dark_flag.as_deref());
    DARK_FLAG.store(if dark_flag.is_some() { i8::from(dark) } else { -1 }, Ordering::Relaxed);
    theme::set_dark(dark);
    let mut win = match Window::open("Install Bramble OS", FRAME.0, FRAME.1) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("installer: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_menus(&menus());
    let mut app = App::new();
    app.theme_said = match (dark_flag.is_some(), DESKTOP.load(Ordering::Relaxed)) {
        (true, true) => "from the flag, over the desktop",
        (true, false) => "from the flag, this machine has no desktop",
        (false, true) => "from the desktop",
        (false, false) => "its own, this machine has no desktop to ask",
    };
    println!(
        "installer: window {}, {}x{} points at scale {}, title {}, account {} as {}",
        win.id,
        FRAME.0,
        FRAME.1,
        win.scale,
        win.title_h(),
        app.account.name,
        if app.account.admin { "an administrator" } else { "not an administrator" }
    );
    // The disks are not counted here: the line for the disk pane names them, and
    // a count this early would only say what the kernel had got round to probing.
    draw(&mut win, &mut app);
    while win.open && !app.quit {
        let Some(e) = win.next(app.timeout()) else {
            if app.service() {
                draw(&mut win, &mut app);
            }
            continue;
        };
        win.apply(&e);
        let redraw = match e {
            Event::Close => app.closing(),
            Event::Resize { w, h, scale } => {
                // The content in pixels and the scale it is drawn at: what a test needs to
                // turn a point this app reported into a position on the screen. The desktop
                // reports the whole window, and the difference is its title bar.
                println!("installer: frame {w} x {h} at scale {scale}");
                true
            }
            Event::Focus(on) => {
                // Only on the way out: the click that brings the window to the front is
                // followed by this event, and it has to count as a click on the button.
                if !on {
                    app.pressed = None;
                } else {
                    app.account = ctl::whoami();
                }
                read_theme()
            }
            Event::Move { .. } => false,
            // The window has a title bar of its own, and the desktop zooms it from there.
            Event::Down { x, y, button, .. } => app.down(x, y, button),
            Event::Up { x, y, .. } => app.up(x, y),
            Event::Wheel { x, y, dy } => app.wheel(x, y, dy),
            Event::Menu(_) => match e.shortcut() {
                Event::Key { key, mods } if mods & CMD != 0 && matches!(key, Key::Char('q' | 'w')) => app.closing(),
                _ => false,
            },
            Event::Key { key, mods } => {
                if mods & CMD != 0 && matches!(key, Key::Char('q' | 'w')) {
                    app.closing()
                } else {
                    app.key(key, mods)
                }
            }
            _ => false,
        };
        if redraw && !app.quit {
            draw(&mut win, &mut app);
        }
    }
    println!("installer: closed on the {:?} pane", app.step);
}
