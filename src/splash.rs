use alloc::string::String;
use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use bramble_draw::splash::{BLACK, Splash};

use crate::framebuffer::Framebuffer;
use crate::gfx::{Rect, Surface};
use crate::sync::SpinLock;
use crate::{console, println, process, timer};

const OFF: u8 = 0;
const HELD: u8 = 1;
const SHOWING: u8 = 2;
const ASKED: u8 = 3;
const DONE: u8 = 4;

const KEY_ESCAPE: u8 = 0x29;
const KEY_V: u8 = 0x19;
const MOD_GUI: u8 = 0x08 | 0x80;
const SERVER: &str = "windowserver";
const ABSENT_US: u64 = 10_000_000;
const SILENT_US: u64 = 60_000_000;
const LOOK_US: u64 = 250_000;
/// A step that takes longer than this is a start that hangs.
#[cfg(feature = "wyse")]
const STEP_US: u64 = 10_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Memory,
    Storage,
    Usb,
    Network,
    Files,
    Services,
    Launchd,
    Desktop,
}

impl Step {
    #[cfg(feature = "wyse")]
    const ALL: [Step; 8] =
        [Step::Memory, Step::Storage, Step::Usb, Step::Network, Step::Files, Step::Services, Step::Launchd, Step::Desktop];

    fn at(self) -> f32 {
        match self {
            Step::Memory => 0.06,
            // The Wyse starts its USB controller first, so the two change places.
            Step::Storage => if cfg!(feature = "wyse") { 0.28 } else { 0.16 },
            Step::Usb => if cfg!(feature = "wyse") { 0.16 } else { 0.28 },
            Step::Network => 0.40,
            Step::Files => 0.50,
            Step::Services => 0.78,
            Step::Launchd => 0.88,
            Step::Desktop => 1.0,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Step::Memory => "memory",
            Step::Storage => "storage",
            Step::Usb => "usb",
            Step::Network => "network",
            Step::Files => "files",
            Step::Services => "services",
            Step::Launchd => "launchd",
            Step::Desktop => "desktop",
        }
    }
}

pub struct Screen {
    fb: Framebuffer,
    look: Splash,
    back: Surface,
    at: Rect,
    shown: Option<(String, String, f32)>,
}

impl Screen {
    pub fn new(fb: Framebuffer, clear: bool) -> Screen {
        let look = Splash::new(fb.width as i32, fb.height as i32);
        let at = look.whole().intersect(&Rect::new(0, 0, fb.width as i32, fb.height as i32));
        if clear {
            fb.fill(0);
        }
        Screen { fb, look, back: Surface::new(at.w, at.h, BLACK), at, shown: None }
    }

    pub fn bar(&self) -> Rect {
        self.look.bar
    }

    pub fn show(&mut self, title: &str, status: &str, progress: f32) {
        if self.shown.as_ref().is_some_and(|(t, s, p)| t == title && s == status && *p == progress) {
            return;
        }
        let full = self.shown.is_none();
        self.look.draw(&mut self.back, (self.at.x, self.at.y), title, status, progress, full);
        self.shown = Some((String::from(title), String::from(status), progress));
        self.present(if full { self.at } else { self.look.changing().intersect(&self.at) });
    }

    fn present(&self, r: Rect) {
        if r.is_empty() || self.at.is_empty() {
            return;
        }
        let stride = self.back.w as usize * 4;
        let origin = (self.back.px.as_ptr() as usize).wrapping_sub(self.at.y as usize * stride + self.at.x as usize * 4);
        crate::winserver::blit(origin, stride, &self.fb, r);
    }
}

struct Boot {
    fb: Framebuffer,
    screen: Option<Screen>,
    step: Step,
    status: String,
    progress: f32,
}

static STATE: AtomicU8 = AtomicU8::new(OFF);
static BOOT: SpinLock<Option<Boot>> = SpinLock::new(None);
static WATCH: AtomicU64 = AtomicU64::new(0);
static SEEN: AtomicU64 = AtomicU64::new(0);
static LOOKED: AtomicU64 = AtomicU64::new(0);
/// The step the start is in and when it began, for `check_step`.
#[cfg(feature = "wyse")]
static STEP: AtomicU8 = AtomicU8::new(Step::Memory as u8);
#[cfg(feature = "wyse")]
static STEP_SINCE: AtomicU64 = AtomicU64::new(0);

#[cfg_attr(feature = "wyse", allow(dead_code))]
fn has_word(line: &[u8], word: &[u8]) -> bool {
    line.split(|&c| c == b' ' || c == b'\t' || c == b'\n' || c == b'\r' || c == 0).any(|w| w == word)
}

/// On the Wyse `entry` has asked already.
#[cfg(feature = "wyse")]
fn asked_verbose() -> bool {
    false
}

#[cfg(not(any(feature = "virt", feature = "wyse")))]
fn asked_verbose() -> bool {
    let mut line = [0u8; 2048];
    crate::mailbox::command_line(&mut line).is_some_and(|n| has_word(&line[..n], b"verbose"))
}

#[cfg(feature = "virt")]
fn asked_verbose() -> bool {
    true
}

pub fn begin(fb: Option<Framebuffer>) {
    let Some(fb) = fb else { return };
    if cfg!(feature = "qemu-exit") || asked_verbose() {
        console::attach_screen(fb);
        return;
    }
    console::hold_screen(fb);
    *BOOT.lock() = Some(Boot { fb, screen: None, step: Step::Memory, status: String::new(), progress: Step::Memory.at() });
    STATE.store(HELD, Ordering::Release);
}

pub fn start() {
    if STATE.load(Ordering::Acquire) != HELD {
        return;
    }
    let (logo, bar) = {
        let mut g = BOOT.lock();
        let Some(b) = g.as_mut() else { return };
        let mut screen = Screen::new(b.fb, false);
        screen.show("", "", b.progress);
        let shape = (screen.look.logo(), screen.bar());
        b.screen = Some(screen);
        shape
    };
    #[cfg(feature = "wyse")]
    STEP_SINCE.store(timer::now(), Ordering::Release);
    let _ = STATE.compare_exchange(HELD, SHOWING, Ordering::AcqRel, Ordering::Acquire);
    println!("bootsplash: the logo is on screen; boot messages go to the log (Esc or Cmd+V shows them)");
    println!("bootsplash: logo at {} {} {}x{}, bar at {} {} {}x{}", logo.x, logo.y, logo.w, logo.h, bar.x, bar.y, bar.w, bar.h);
    println!("bootsplash: {}% {}", (Step::Memory.at() * 100.0) as u32, Step::Memory.name());
}

pub fn showing() -> bool {
    matches!(STATE.load(Ordering::Acquire), HELD | SHOWING | ASKED)
}

fn draw(b: &mut Boot) {
    if let Some(s) = &mut b.screen {
        s.show("", &b.status, b.progress);
    }
}

pub fn step(step: Step) {
    if !showing() {
        return;
    }
    if let Some(b) = BOOT.lock().as_mut() {
        b.step = step;
        b.status.clear();
        b.progress = b.progress.max(step.at());
        draw(b);
    }
    if step == Step::Launchd {
        let now = timer::now();
        WATCH.store(now, Ordering::Release);
        SEEN.store(now, Ordering::Release);
    }
    println!("bootsplash: {}% {}", (step.at() * 100.0) as u32, step.name());
    #[cfg(feature = "wyse")]
    {
        STEP.store(step as u8, Ordering::Relaxed);
        STEP_SINCE.store(timer::now(), Ordering::Release);
    }
    #[cfg(feature = "wyse-savetest")]
    test_stop(step.name());
    listen();
}

/// For the test build only. The file `splash-stop` in the firmware archive says
/// where the start has to stop, and how: `hang STEP` or `panic STEP`.
#[cfg(feature = "wyse-savetest")]
fn test_stop(step: &str) {
    let mut how = None;
    crate::initrd::each(|name, data| {
        if name.ends_with("splash-stop")
            && let Ok(text) = core::str::from_utf8(data)
            && let Some((what, at)) = text.trim().split_once(' ')
            && at == step
        {
            how = Some(what == "hang");
        }
    });
    match how {
        Some(true) => {
            crate::cpu::irq_disable();
            loop {
                core::hint::spin_loop();
            }
        }
        Some(false) => panic!("the test asked for a panic at {step}"),
        None => {}
    }
}

fn listen() {
    let now = timer::now();
    crate::usb::poll_input(now);
    poll(now);
}

pub fn installing(done: usize, total: usize) {
    if !showing() || total == 0 {
        return;
    }
    if let Some(b) = BOOT.lock().as_mut() {
        let from = b.step.at().max(Step::Files.at());
        let part = done.min(total) as f32 / total as f32;
        b.progress = b.progress.max(from + (Step::Services.at() - from) * part);
        b.status = alloc::format!("Installing packages ({} of {total})", done.min(total));
        draw(b);
    }
    #[cfg(feature = "wyse")]
    STEP_SINCE.store(timer::now(), Ordering::Release);
    listen();
}

pub fn wants_key(usage: u8, mods: u8) -> bool {
    let asked = usage == KEY_ESCAPE || (usage == KEY_V && mods & MOD_GUI != 0);
    asked && STATE.compare_exchange(SHOWING, ASKED, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

pub fn poll(now: u64) {
    match STATE.load(Ordering::Acquire) {
        ASKED => asked(),
        SHOWING => watch(now),
        _ => {}
    }
}

fn watch(now: u64) {
    let since = WATCH.load(Ordering::Acquire);
    if since == 0 || now < LOOKED.load(Ordering::Relaxed) {
        return;
    }
    LOOKED.store(now + timer::us_to_ticks(LOOK_US), Ordering::Relaxed);
    if process::list().iter().any(|p| p.name == SERVER && !p.zombie) {
        SEEN.store(now, Ordering::Release);
    }
    let seen = SEEN.load(Ordering::Acquire);
    if now.saturating_sub(seen) > timer::us_to_ticks(ABSENT_US) {
        reveal("the window server is not running");
    } else if now.saturating_sub(since) > timer::us_to_ticks(SILENT_US) {
        reveal("the window server has not taken the screen");
    }
}

fn finish() -> u8 {
    let was = STATE.swap(DONE, Ordering::AcqRel);
    if matches!(was, HELD | SHOWING | ASKED) {
        *BOOT.lock() = None;
    }
    was
}

/// Whether the picture is up, so that an idle core has to look at the clock.
#[cfg(feature = "wyse")]
pub fn watching() -> bool {
    STATE.load(Ordering::Acquire) == SHOWING
}

/// The other cores come here four times a second while the picture is up. Core 0
/// draws it, so a step that hangs there can only be reported from another core.
#[cfg(feature = "wyse")]
pub fn check_step() {
    let (since, step) = (STEP_SINCE.load(Ordering::Acquire), STEP.load(Ordering::Relaxed));
    // From launchd on `watch` waits for the window server, with a limit of its
    // own. This one is for a core 0 that no longer gets there.
    let most = if step == Step::Launchd as u8 { SILENT_US + STEP_US } else { STEP_US };
    if timer::now().saturating_sub(since) < timer::us_to_ticks(most) || !watching() {
        return;
    }
    let name = Step::ALL.iter().find(|s| **s as u8 == step).map_or("?", |s| s.name());
    stopped(format_args!("{name} has taken more than {} s", most / 1_000_000));
}

/// The end of the picture when the kernel stops or hangs: the log so far, on the
/// screen. The core that holds a lock may be the one that stopped, so nothing
/// here waits for one, and the picture's memory is not given back.
pub fn stopped(why: core::fmt::Arguments) {
    if matches!(STATE.swap(DONE, Ordering::AcqRel), HELD | SHOWING | ASKED) {
        console::show_log();
        let gap = if console::log_ends_line() { "" } else { "\n" };
        console::print_unlocked(format_args!("{gap}bootsplash: showing the boot messages: {why}\n"));
    }
}

pub fn reveal(why: &str) {
    show_log(why, true);
}

fn asked() {
    show_log("a key was pressed", false);
}

fn show_log(why: &str, on_screen: bool) {
    if matches!(finish(), HELD | SHOWING | ASKED) {
        console::show_log();
        let sink = (!on_screen).then(console::to_log);
        println!("{}bootsplash: showing the boot messages: {why}", if console::log_ends_line() { "" } else { "\n" });
        if let Some(sink) = sink {
            console::restore_sink(sink);
        }
    }
}

pub fn hand_off() -> bool {
    match STATE.load(Ordering::Acquire) {
        SHOWING => {
            if let Some(b) = BOOT.lock().as_mut() {
                b.progress = Step::Desktop.at();
                draw(b);
            }
            let handed = finish() == SHOWING;
            if handed {
                println!("bootsplash: 100% desktop; the window server takes the screen from the logo");
            }
            handed
        }
        ASKED => {
            asked();
            false
        }
        HELD => {
            finish();
            false
        }
        _ => false,
    }
}

pub fn end() -> bool {
    matches!(finish(), HELD | SHOWING | ASKED)
}
