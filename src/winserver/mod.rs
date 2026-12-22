pub mod assoc;
mod check;
pub mod decoder;
mod display;
mod ending;
mod kiosk;
mod login;
mod picture;
mod relay;
pub mod stats;
mod status;
pub mod sysinfo;
pub mod vnc;

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::app::PERM_SERVER;
use crate::shell::{self, Action, Info};
use crate::sync::Owned;
use crate::syscall::{EBUSY, EFAULT, EINVAL, EIO, EPERM, ERANGE};
use crate::task::{Object, Task};
use crate::{console, cursor, gpu, input, println, process, timer};

pub use check::granted;
pub use display::blit;
pub use ending::Ending;

pub const ENODEV: i64 = -19;

const WS_HELLO: u64 = 1050;
const WS_DISPLAY: u64 = 1051;
const WS_CURSOR: u64 = 1052;
const WS_INPUT: u64 = 1053;
const WS_LOGIN: u64 = 1054;
const WS_RELAY: u64 = 1055;
const WS_PICTURE: u64 = 1056;
const WS_VNC: u64 = 1057;

const H_HELLO: u64 = 0;
const H_LOG: u64 = 1;
const H_POWER: u64 = 2;
const H_PREFS: u64 = 3;
const H_SET_PREFS: u64 = 4;
const H_STATUS: u64 = 5;
const H_DO: u64 = 6;
const H_FRAME: u64 = 7;
const H_REPORT: u64 = 8;
const H_PRESENT: u64 = 9;
/// The number of connected Screen Sharing viewers, for the menu-bar mark.
const H_VNC: u64 = 10;

const D_BUFFER: u64 = 0;
const D_FREE: u64 = 1;
const D_FLUSH: u64 = 2;
const D_PLANES: u64 = 3;
const D_ENGINE: u64 = 4;
const D_REASON: u64 = 5;
#[cfg(feature = "gpu-sim")]
const D_SIM_CHECK: u64 = 6;
const D_LIVE: u64 = 7;

const C_IMAGE: u64 = 0;
const C_SHOW: u64 = 1;
const C_WARP: u64 = 2;
const C_GAIN: u64 = 3;

const I_TAKE: u64 = 0;

const L_ACCOUNTS: u64 = 0;
const L_CHECK: u64 = 1;
const L_LOGOUT: u64 = 2;
const L_USER: u64 = 3;
const L_WAIT: u64 = 4;
const L_UNLOCK: u64 = 8;

const R_TAKE: u64 = 0;
const R_EVENT: u64 = 1;
const R_LAUNCH: u64 = 2;
const R_OPEN_FILE: u64 = 3;
const R_DROP: u64 = 4;
const R_DRAG_DONE: u64 = 5;
const R_QUIT: u64 = 6;
const R_CLOSE: u64 = 7;
const R_HINT: u64 = 8;
const R_MAP: u64 = 9;
const R_CLIP_SET: u64 = 10;
const R_CLIP_GET: u64 = 11;
const R_GEOMETRY: u64 = 12;

const IN_KEY: u8 = 1;
const IN_SHORTCUT: u8 = 2;
const IN_MOUSE: u8 = 3;
const IN_POWER: u8 = 4;
/// The Cmd (GUI) keys went from held to let go. Newer kernels send it; an
/// older window server skips it, having nothing it needed it for.
const IN_CMD_RELEASE: u8 = 5;
const IN_RECORD: usize = 24;
const IN_ROOM: u64 = 16 << 10;

const PAGE: u64 = 4096;
const LOG_MAX: u64 = 4096;
const NAME_MAX: u64 = 256;
const PASSWORD_MAX: u64 = 1024;
const PREFS_MAX: u64 = 64 << 10;
const VERB_MAX: u64 = 512;
const STATUS_SPARE: usize = 2048;
const CURSOR_SIDE: u64 = cursor::SIDE as u64;
const FALLBACK_US: u64 = 4_000_000;

static SERVER: AtomicU32 = AtomicU32::new(0);
static HELD: AtomicBool = AtomicBool::new(false);
/// Whether the window server may take the screen when it claims it. `init` sets
/// it on the Wyse: the text login can keep the screen until `present()`.
static PRESENTED: AtomicBool = AtomicBool::new(cfg!(not(feature = "wyse")));

struct Bell {
    object: Rc<Object>,
    at: u64,
    key: u64,
    seq: u32,
}

#[derive(Default)]
struct State {
    bell: Option<Bell>,
    display: display::Display,
    relay: relay::Host,
    login: login::Login,
    lost: Option<u64>,
    screen: bool,
    why: &'static str,
    started: bool,
    reported: bool,
    input_gen: Option<u64>,
    watched: (u64, u64),
    ending: bool,
    splash: bool,
}

struct Slot(Option<State>);

unsafe impl Send for Slot {}

static STATE: Owned<Slot> = Owned::new(Slot(None));

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let r = quiet(f);
    WAKE.store(true, Ordering::Release);
    r
}

fn quiet<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let mut g = STATE.take()?;
    Some(f(g.0.get_or_insert_with(State::default)))
}

const POLL_US: u64 = 20_000;
const SAVE_STEP_US: u64 = 4_000;

static WAKE: AtomicBool = AtomicBool::new(true);
static AWAY: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU64 = AtomicU64::new(0);
static SEEN: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn marks() -> [u64; 5] {
    [process::ends(), shell::file_events(), crate::smp::finished(), shell::futex_posts(), process::posts()]
}

fn due(at: u64, holder: u32, marks: &[u64; 5]) -> bool {
    let moved = |i: usize| SEEN[i].load(Ordering::Relaxed) != marks[i];
    WAKE.swap(false, Ordering::AcqRel)
        || at >= NEXT.load(Ordering::Acquire)
        || moved(0)
        || moved(1)
        || moved(3)
        || moved(4)
        || (AWAY.load(Ordering::Acquire) && moved(2))
        || (holder != 0 && (input::has_input() || input::events_waiting()))
}

const PLIST: &str = "/System/Library/LaunchDaemons/com.bramble.windowserver.plist";

pub fn installed() -> bool {
    [check::PATH, PLIST].iter().all(|p| crate::vfs::with(|fs| fs.resolve(crate::vfs::ROOT, p).is_ok()).unwrap_or(false))
}

pub fn init(info: Info) {
    // The desktop takes the screen as soon as the window server is there. With
    // `console` in `cmdline.txt` the text login keeps it until `desktop present`.
    #[cfg(feature = "wyse")]
    PRESENTED.store(!crate::arch::entry::asked(crate::arch::entry::FLAG_CONSOLE), Ordering::Release);
    with(|st| st.relay.info = Some(info));
}

pub fn owns_input() -> bool {
    HELD.load(Ordering::Acquire)
}

pub fn next_wake() -> Option<u64> {
    quiet(|st| {
        let lost = st.lost;
        let procs = if st.relay.hosting() { st.relay.next_wake() } else { None };
        [lost, procs, saving_wake()].into_iter().flatten().min()
    })
    .flatten()
}

/// While the settings are being saved, the next stage is looked for a few milliseconds on.
fn saving_wake() -> Option<u64> {
    crate::prefs::saving().then(|| timer::now().saturating_add(timer::us_to_ticks(SAVE_STEP_US)))
}

/// A viewer came or went: ring the window server's bell so it draws or
// erases its menu-bar mark without any polling of its own.
pub fn ring_server() {
    if SERVER.load(Ordering::Acquire) != 0 {
        let _ = quiet(|st| {
            ring(st);
            ()
        });
    }
}

fn ring(st: &mut State) {
    let Some(b) = &mut st.bell else { return };
    b.seq = b.seq.wrapping_add(1);
    b.object.write(0, &b.seq.to_le_bytes());
    shell::futex_post(b.key);
}

/// A turn of `poll` this long is named in the log, step by step.
const SLOW_TURN_MS: u64 = 250;

pub fn poll(now: u64) {
    crate::splash::poll(now);
    let at = timer::now();
    let holder = SERVER.load(Ordering::Acquire);
    let marks = marks();
    if !due(at, holder, &marks) {
        stats::lap(false, 0);
        return;
    }
    let check = at >= NEXT.load(Ordering::Acquire) || SEEN[0].load(Ordering::Relaxed) != marks[0];
    for (s, &m) in SEEN.iter().zip(&marks) {
        s.store(m, Ordering::Relaxed);
    }
    let ran = quiet(|st| {
        if holder != 0 && check && !process::alive(holder) {
            println!("windowserver: the window server (process {holder}) stopped");
            lose(st);
        }
        if st.lost.is_some_and(|t| now >= t) {
            fall_back(st);
        }
        if holder != 0 && st.bell.is_some() && (input::has_input() || input::events_waiting()) {
            ring(st);
        }
        // Each step is timed: the real Dell once spent 3.2 s in one of these turns while
        // Firefox started, and the counters cannot say which step it was.
        let t0 = timer::now();
        if st.relay.hosting() {
            st.relay.step(now);
        }
        let t1 = timer::now();
        let (mut t2, mut t3) = (t1, t1);
        if st.started {
            crate::prefs::autosave(now);
            t2 = timer::now();
            apply_input(st);
            let watched = (crate::prefs::generation(), crate::accounts::generation());
            if holder != 0 && watched != st.watched {
                st.watched = watched;
                ring(st);
            }
            t3 = timer::now();
            if holder != 0 && crate::winserver::decoder::tick() {
                ring(st);
            }
        }
        let t4 = timer::now();
        let ms = |a: u64, b: u64| timer::ticks_to_us(b.saturating_sub(a)) / 1000;
        if ms(t0, t4) >= SLOW_TURN_MS {
            println!(
                "windowserver: one turn on the main core took {} ms (apps {} ms, settings {} ms, input {} ms, decoder {} ms)",
                ms(t0, t4),
                ms(t0, t1),
                ms(t1, t2),
                ms(t2, t3),
                ms(t3, t4)
            );
        }
        if core::mem::take(&mut st.relay.dirty) {
            ring(st);
        }
        let procs = if st.relay.hosting() { st.relay.next_wake() } else { None };
        let saving = saving_wake();
        let next = [st.lost, procs, saving].into_iter().flatten().min().unwrap_or(u64::MAX);
        NEXT.store(next.min(timer::now().saturating_add(timer::us_to_ticks(POLL_US))), Ordering::Release);
        AWAY.store(st.relay.away() || crate::winserver::decoder::working(), Ordering::Release);
    });
    if ran.is_none() {
        WAKE.store(true, Ordering::Release);
    }
    stats::lap(true, timer::now() - at);
}

fn apply_input(st: &mut State) {
    use crate::prefs;
    let g = prefs::generation();
    if st.input_gen == Some(g) {
        return;
    }
    st.input_gen = Some(g);
    let p = prefs::get();
    let (delay, rate) = prefs::repeat(&p);
    input::set_repeat(delay, rate);
    input::set_layout(p.layout);
    cursor::set_gain(prefs::tracking_gain(&p));
}

fn start_services(st: &mut State) {
    if st.started {
        return;
    }
    st.started = true;
    crate::prefs::load();
    #[cfg(feature = "wyse")]
    crate::idle::set_deep(crate::prefs::get().deep_idle);
    #[cfg(not(feature = "wyse"))]
    crate::sound::startup();
    if let Some(info) = st.relay.info {
        crate::winserver::decoder::start(info);
    }
    apply_input(st);
}

pub fn save_prefs() {
    if with(|st| st.started).unwrap_or(false) {
        crate::prefs::save_at_exit();
    }
}

fn lose(st: &mut State) {
    SERVER.store(0, Ordering::Release);
    st.relay.disconnect();
    st.bell = None;
    st.display.orphan();
    if st.ending {
        input::set_desktop(false);
        HELD.store(false, Ordering::Release);
    } else if st.screen {
        st.lost = Some(timer::deadline_us(FALLBACK_US));
    } else {
        input::set_desktop(false);
        HELD.store(false, Ordering::Release);
    }
}

fn fall_back(st: &mut State) {
    st.lost = None;
    st.display.release();
    cursor::stop();
    gpu::stop();
    input::set_desktop(false);
    HELD.store(false, Ordering::Release);
    st.screen = false;
    // On the Wyse the console is the only way back to a shell, and the 5070
    // has no serial line: a window server that comes back after this must
    // wait for the next `desktop present` instead of covering the console.
    #[cfg(feature = "wyse")]
    PRESENTED.store(false, Ordering::Release);
    console::restore_screen();
    println!("windowserver: no window server came back; the text console has the screen");
}

pub fn syscall(task: &mut Task, permissions: u32, n: u64, a: [u64; 6]) -> i64 {
    let sink = console::to_log();
    let r = call(task, permissions, n, a);
    console::restore_sink(sink);
    r
}

fn call(task: &mut Task, permissions: u32, n: u64, a: [u64; 6]) -> i64 {
    let caller = process::current();
    let permitted = permissions & PERM_SERVER != 0;
    if n == WS_HELLO && a[0] == H_HELLO {
        return hello(task, caller, permitted, a[1], a[2]);
    }
    // The screen-sharing daemon: its own door, its own grant, never the
    // window server's. The clipboard ops ride on the relay, so they take the
    // state lock like everything else; the rest do not.
    if n == WS_VNC {
        if a[0] == vnc::I_CLIP_GET || a[0] == vnc::I_CLIP_SET {
            return with(|st| vnc::clip(task, caller, permissions, a, &mut st.relay)).unwrap_or(EBUSY);
        }
        return vnc::op(task, caller, permissions, a);
    }
    if !check::allowed(SERVER.load(Ordering::Acquire), caller, permitted) {
        return EPERM;
    }
    let done = with(|st| {
        let r = match n {
            WS_HELLO => {
                let began = timer::now();
                let r = hello_op(st, task, a);
                stats::hello(a[0], timer::now() - began);
                r
            }
            WS_DISPLAY => display_op(st, task, a),
            WS_CURSOR => cursor_op(task, a),
            WS_INPUT if a[0] == I_TAKE => take_input(task, a[1], a[2]),
            WS_LOGIN => login_op(st, task, a),
            WS_RELAY => relay_op(st, task, a),
            WS_PICTURE => picture::op(task, a),
            _ => EINVAL,
        };
        if core::mem::take(&mut st.relay.dirty) {
            ring(st);
        }
        r
    });
    done.unwrap_or(EBUSY)
}

fn hello(task: &mut Task, caller: u32, permitted: bool, info_at: u64, info_len: u64) -> i64 {
    let holder = SERVER.load(Ordering::Acquire);
    if !permitted {
        println!("windowserver: process {caller} may not serve windows ({:?})", check::Denied::NotServer);
        return EPERM;
    }
    if with(|st| st.ending).unwrap_or(true) {
        return EBUSY;
    }
    if holder == 0 && input::desktop_active() && !owns_input() {
        println!("windowserver: process {caller} may not serve windows (the kernel desktop has the screen)");
        return EBUSY;
    }
    if let Err(why) = check::claim(holder, holder != 0 && process::alive(holder), caller, permitted) {
        println!("windowserver: process {caller} may not serve windows ({why:?})");
        return if why == check::Denied::Busy { EBUSY } else { EPERM };
    }
    with(|st| {
        if holder != caller || st.bell.is_none() {
            if holder != 0 {
                lose(st);
            }
            let object = Object::new(PAGE);
            object.pin(true);
            object.write(0, &0u32.to_le_bytes());
            let Ok(at) = task.map_object(0, PAGE, 1, 1, (object.clone(), 0, false)) else { return crate::syscall::ENOMEM };
            let Some(key) = task.futex_key(at) else { return EFAULT };
            st.bell = Some(Bell { object, at, key, seq: 0 });
            SERVER.store(caller, Ordering::Release);
            st.lost = None;
            st.splash = crate::splash::hand_off();
            if PRESENTED.load(Ordering::Acquire) {
                take_screen(st);
            }
            st.relay.connect();
            start_services(st);
            println!("windowserver: process {caller} is serving windows");
        }
        let text = info_text(st);
        if info_len > 0 && !task.write(info_at, &text.as_bytes()[..text.len().min(info_len as usize)]) {
            return EFAULT;
        }
        st.bell.as_ref().map_or(EIO, |b| b.at as i64)
    })
    .unwrap_or(EBUSY)
}

/// One display buffer's object, for a screen-sharing daemon that maps it.
pub fn display_buffer(id: u32) -> Option<(check::Buffer, Rc<crate::task::Object>)> {
    with(|st| st.display.buffer_object(id)).unwrap_or(None)
}

/// The screen handover: the console gives the framebuffer and the keyboard to
/// the desktop. This runs at the claim, or at `desktop present` on a Wyse that
/// was started with `console`.
fn take_screen(st: &mut State) {
    if let Some(fb) = gpu::framebuffer() {
        if !st.screen {
            console::detach_screen();
            st.screen = true;
        }
        if !cursor::active() {
            cursor::start(fb, 1.0);
        }
    }
    // A key pressed for the console may have set the input-pending marker;
    // drain it here so the desktop's first frame does not report that key's
    // age (about the boot time) as a desktop input latency.
    stats::idle();
    // The present-side marker is drained here too: it is consumed only by
    // present(), and a console key must not ride into the first desktop
    // present.
    input::take_present();
    input::set_desktop(true);
    HELD.store(true, Ordering::Release);
}

/// Hand the screen and the keyboard to the desktop (the `desktop` command).
/// Wyse only: the Pi presents at the claim.
#[cfg(feature = "wyse")]
pub fn present() -> bool {
    let first = !PRESENTED.swap(true, Ordering::AcqRel);
    let took = with(|st| {
        if st.ending {
            return false;
        }
        if st.screen {
            return true;
        }
        take_screen(st);
        ring(st);
        crate::winserver::decoder::resume();
        true
    })
    .unwrap_or(false);
    if first && took {
        println!("windowserver: the desktop has the screen");
    }
    took
}

/// When a frame last reached the screen, in ticks; 0 until the first
/// present. One relaxed atomic load - the deep-idle picker's draw gate.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn last_present() -> u64 {
    stats::last_present()
}

fn info_text(st: &State) -> String {
    let fb = gpu::framebuffer();
    let (board, ram, boot) = st.relay.info.map_or(("", 0, 0), |i| (i.board, i.ram_bytes, i.boot));
    let mut t = format!(
        "width={}\nheight={}\nengine={}\nsim={}\nqemu={}\nboard={board}\nram={ram}\nboot={}\nsplash={}\ncores={}\n",
        fb.map_or(0, |f| f.width),
        fb.map_or(0, |f| f.height),
        gpu::engine().unwrap_or(""),
        u8::from(cfg!(feature = "gpu-sim")),
        u8::from(cfg!(feature = "qemu")),
        timer::ticks_to_us(boot),
        u8::from(st.splash),
        crate::smp::runners(),
    );
    t.push_str(&format!("presented={}\n", u8::from(PRESENTED.load(Ordering::Acquire))));
    if let Some(u) = st.relay.user {
        t.push_str(&format!("user={}\n", u.name));
    }
    t
}

fn read_text(task: &Task, at: u64, len: u64, most: u64) -> Option<String> {
    if len > most {
        return None;
    }
    task.read(at, len).map(|raw| String::from_utf8_lossy(&raw).into_owned())
}

fn put(task: &mut Task, at: u64, len: u64, text: &str) -> i64 {
    let n = text.len().min(len as usize);
    if n > 0 && !task.write(at, &text.as_bytes()[..n]) {
        return EFAULT;
    }
    text.len() as i64
}

fn hello_op(st: &mut State, task: &mut Task, a: [u64; 6]) -> i64 {
    use crate::prefs;
    match a[0] {
        H_LOG => {
            let Some(text) = read_text(task, a[1], a[2], LOG_MAX) else { return EFAULT };
            for line in text.lines() {
                println!("{line}");
            }
            0
        }
        H_POWER => {
            let action = match a[1] {
                1 => Action::Reboot,
                2 => Action::PowerOff,
                _ => return EINVAL,
            };
            shell::request_action(&action);
            0
        }
        H_PREFS => {
            if a[1] == 0 {
                return prefs::generation() as i64;
            }
            let now = crate::clock::now();
            let mut text = prefs::to_text(&prefs::get(), now);
            text.push_str(&format!("local offset = {}\nlocal abbr = {}\n", crate::tz::offset(now), crate::tz::abbr(now)));
            put(task, a[1], a[2], &text)
        }
        H_SET_PREFS => {
            let Some(text) = read_text(task, a[1], a[2], PREFS_MAX) else { return EFAULT };
            let (p, _) = prefs::from_text(&text);
            prefs::update(|q| *q = p);
            prefs::generation() as i64
        }
        H_STATUS => {
            let uid = st.relay.user.map(|u| u.uid);
            if a[3] != 0 {
                let need = STATUS_SPARE;
                if (a[2] as usize) < need {
                    return need as i64;
                }
            }
            put(task, a[1], a[2], &status::text(uid, a[3]))
        }
        H_DO => {
            let Some(verb) = read_text(task, a[1], a[2], VERB_MAX) else { return EFAULT };
            match status::act(st.relay.user.map(|u| u.uid), &verb) {
                Ok(()) => 0,
                Err(why) => {
                    put(task, a[3], a[4], &why);
                    EIO
                }
            }
        }
        H_FRAME => {
            let end = timer::now();
            if a[2] != 0 {
                crate::winserver::stats::frame(end.saturating_sub(timer::us_to_ticks(a[1].min(10_000_000))), end);
            } else {
                crate::winserver::stats::idle();
            }
            0
        }
        H_REPORT => {
            let ram = st.relay.info.map_or(0, |i| i.ram_bytes);
            put(task, a[1], a[2], &crate::winserver::stats::report(ram))
        }
        H_PRESENT => PRESENTED.load(Ordering::Acquire) as i64,
        H_VNC => vnc::viewers() as i64,
        _ => EINVAL,
    }
}

fn display_op(st: &mut State, task: &mut Task, a: [u64; 6]) -> i64 {
    match a[0] {
        D_BUFFER => st.display.create(task, a[1], a[2], a[3]),
        D_FREE => st.display.free(a[1] as u32),
        D_FLUSH => st.display.flush(task, a[1] as u32, a[2], a[3]),
        D_PLANES => st.display.show(task, a[1], a[2]),
        D_ENGINE => match a[1] {
            0 => {
                let r = match gpu::start() {
                    Ok(()) => 0,
                    Err(why) => {
                        st.why = why;
                        ENODEV
                    }
                };
                if !core::mem::replace(&mut st.reported, true) {
                    save_gpu_report();
                }
                r
            }
            1 => match gpu::health() {
                Ok(()) => 0,
                Err(why) => {
                    st.why = why;
                    EIO
                }
            },
            2 => {
                st.display.release();
                gpu::fail(if st.why.is_empty() { "the window server turned the display engine off" } else { st.why });
                0
            }
            _ => EINVAL,
        },
        D_REASON => {
            let text = if gpu::active() { String::new() } else { String::from(st.why) };
            let n = text.len().min(a[2] as usize);
            if n > 0 && !task.write(a[1], &text.as_bytes()[..n]) {
                return EFAULT;
            }
            text.len() as i64
        }
        #[cfg(feature = "gpu-sim")]
        D_SIM_CHECK => st.display.sim_check(a[1] as u32),
        D_LIVE => st.display.live(),
        _ => EINVAL,
    }
}

#[cfg(feature = "qemu")]
fn save_gpu_report() {}

#[cfg(not(feature = "qemu"))]
fn save_gpu_report() {
    let mut text = gpu::report();
    text.push_str("\nboot log:\n");
    text.push_str(&String::from_utf8_lossy(&console::log_text()));
    match crate::vfs::with(|v| v.save("gpu.txt", text.as_bytes())) {
        Some(Ok(())) => println!("windowserver: display engine report saved to bramble/gpu.txt"),
        _ => println!("windowserver: could not save the display engine report"),
    }
}

pub fn ending(s: &crate::shutdown::Shutdown) -> Option<Ending> {
    let fb = gpu::framebuffer()?;
    let booting = crate::splash::end();
    let (screen, holder) = with(|st| {
        st.ending = true;
        st.lost = None;
        (st.screen, SERVER.load(Ordering::Acquire))
    })?;
    if !(screen || booting) || !crate::gfx::font::available() {
        return None;
    }
    if holder != 0 {
        println!("windowserver: the kernel draws the shutdown screen");
    }
    with(|st| st.display.release());
    cursor::stop();
    crate::winserver::decoder::stop();
    gpu::stop();
    Some(ending::Ending::new(fb, s))
}

fn cursor_op(task: &mut Task, a: [u64; 6]) -> i64 {
    if !cursor::active() {
        return ENODEV;
    }
    match a[0] {
        C_IMAGE => {
            let (w, h) = (a[3] >> 16 & 0xFFFF, a[3] & 0xFFFF);
            if w == 0 || h == 0 || w >= CURSOR_SIDE || h >= CURSOR_SIDE {
                return EINVAL;
            }
            let Some(raw) = task.read(a[2], w * h * 4) else { return EFAULT };
            let px: Vec<u32> = raw.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
            let hot = ((a[4] >> 16 & 0xFFFF) as i32, (a[4] & 0xFFFF) as i32);
            if cursor::set_image(a[1], &px, w as i32, h as i32, hot) { 0 } else { EINVAL }
        }
        C_SHOW => {
            cursor::show(a[1] != 0);
            0
        }
        C_WARP => {
            cursor::warp(a[1] as i32, a[2] as i32);
            0
        }
        C_GAIN => {
            let (gain, scale) = (f32::from_bits(a[1] as u32), f32::from_bits(a[2] as u32));
            if !(0.1..=10.0).contains(&gain) || !(0.5..=4.0).contains(&scale) {
                return EINVAL;
            }
            cursor::set_gain(gain);
            cursor::set_scale(scale);
            0
        }
        _ => EINVAL,
    }
}

fn record(out: &mut Vec<u8>, kind: u8, a: u8, mods: u8, v: [i32; 5]) {
    out.extend_from_slice(&[kind, a, mods, 0]);
    for x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
}

fn take_input(task: &mut Task, at: u64, len: u64) -> i64 {
    if len < IN_ROOM {
        return ERANGE;
    }
    let mut out = Vec::with_capacity(4096);
    let mut keys = Vec::new();
    input::take_shortcuts_marked(&mut keys);
    let mut mice = Vec::new();
    input::take_mouse_marked(&mut mice);
    let mut releases = Vec::new();
    input::take_releases_marked(&mut releases);
    let (mut k, mut m, mut r) = (0, 0, 0);
    let mut events_before = |out: &mut Vec<u8>, upto: u64| {
        loop {
            let key = keys.get(k).filter(|s| s.0 <= upto);
            let mouse = mice.get(m).filter(|e| e.0 <= upto);
            // A release carries the pushed count it happened at, the same
            // counting as the shortcuts, so it clears a barrier the same way
            // they do: out before the byte that came next, after the one
            // before, and never ahead of its own key.
            let rel = releases.get(r).filter(|e| e.0 <= upto);
            // The smallest count goes first; on a tie the order is shortcut,
            // release, mouse - whoever shares a count with a release was
            // pressed while it was still held.
            let (_, rank) = match (key, rel, mouse) {
                (None, None, None) => break,
                (a, b, c) => {
                    let mut best: (u64, u8) = (u64::MAX, 3);
                    if let Some(s) = a {
                        best = (s.0, 0);
                    }
                    if let Some(e) = b {
                        if e.0 < best.0 {
                            best = (e.0, 1);
                        }
                    }
                    if let Some(e) = c {
                        if e.0 < best.0 {
                            best = (e.0, 2);
                        }
                    }
                    best
                }
            };
            match rank {
                0 => {
                    let s = keys[k];
                    k += 1;
                    record(out, IN_SHORTCUT, s.1, s.2, [0; 5]);
                }
                1 => {
                    let e = releases[r];
                    r += 1;
                    record(out, IN_CMD_RELEASE, 0, e.1, [e.0 as i32, 0, 0, 0, 0]);
                }
                _ => {
                    let e = mice[m];
                    m += 1;
                    record(out, IN_MOUSE, e.1.buttons, e.1.mods, [e.1.dx, e.1.dy, e.1.wheel, e.1.x, e.1.y]);
                }
            }
        }
    };
    while let Some((seq, b, mods)) = input::read_byte_marked() {
        events_before(&mut out, seq);
        record(&mut out, IN_KEY, b, mods, [0; 5]);
    }
    events_before(&mut out, u64::MAX);
    if input::take_power_key() {
        record(&mut out, IN_POWER, 0, input::modifiers(), [0; 5]);
    }
    if !out.is_empty() && !task.write(at, &out) {
        return EFAULT;
    }
    (out.len() / IN_RECORD) as i64
}

fn login_op(st: &mut State, task: &mut Task, a: [u64; 6]) -> i64 {
    match a[0] {
        L_ACCOUNTS => {
            let text = login::list();
            let n = text.len().min(a[2] as usize);
            if n > 0 && !task.write(a[1], &text.as_bytes()[..n]) {
                return EFAULT;
            }
            text.len() as i64
        }
        L_CHECK => {
            if st.relay.user.is_some() {
                return EBUSY;
            }
            let Some(name) = read_text(task, a[1], a[2], NAME_MAX) else { return EFAULT };
            if a[4] > PASSWORD_MAX {
                return EINVAL;
            }
            let Some(mut password) = task.read(a[3], a[4]) else { return EFAULT };
            let result = st.login.check(&name, &password);
            password.iter_mut().for_each(|b| *b = 0);
            match result {
                Ok(user) => {
                    st.relay.user = Some(user);
                    login::begin(user);
                    if let (Some(info), Some(fb)) = (st.relay.info, gpu::framebuffer()) {
                        let sys = crate::winserver::sysinfo::SysInfo { board: info.board, ram: info.ram_bytes, boot: info.boot, width: fb.width, height: fb.height };
                        crate::winserver::sysinfo::set_context(&sys, user.name);
                    }
                    user.uid as i64
                }
                Err(e) => e,
            }
        }
        L_LOGOUT => {
            if let Some(user) = st.relay.user.take() {
                st.relay.kill_all();
                login::end(user);
            }
            0
        }
        L_USER => {
            let Some(u) = st.relay.user else { return 0 };
            let text = format!("{}\t{}\t{}\t{}\n", u.name, u.uid, u.gid, u.home);
            let n = text.len().min(a[2] as usize);
            if n > 0 && !task.write(a[1], &text.as_bytes()[..n]) {
                return EFAULT;
            }
            text.len() as i64
        }
        L_WAIT => st.login.wait_us() as i64,
        L_UNLOCK => {
            let Some(current) = st.relay.user else { return EINVAL };
            let Some(name) = read_text(task, a[1], a[2], NAME_MAX) else { return EFAULT };
            if name != current.name {
                return EBUSY;
            }
            if a[4] > PASSWORD_MAX {
                return EINVAL;
            }
            let Some(mut password) = task.read(a[3], a[4]) else { return EFAULT };
            let result = st.login.check(&name, &password);
            password.iter_mut().for_each(|b| *b = 0);
            match result {
                Ok(user) => user.uid as i64,
                Err(e) => e,
            }
        }
        kiosk::L_KIOSK..=kiosk::L_ESCAPE => kiosk::op(st, task, a),
        _ => EINVAL,
    }
}

fn relay_op(st: &mut State, task: &mut Task, a: [u64; 6]) -> i64 {
    let r = &mut st.relay;
    match a[0] {
        R_TAKE => r.take(task, a[1], a[2]),
        R_EVENT => r.event(task, a[1] as u32, a[2]),
        R_LAUNCH => r.launch(task, a[1], a[2], a[3], a[4]),
        R_OPEN_FILE => r.open_file(task, a[1] as u32, a[2], a[3]),
        R_DROP => r.drop_in(task, a[1] as u32, a[2] as u32, ((a[3] >> 32) as i32, a[3] as i32), (a[4], a[5])),
        R_DRAG_DONE => r.drag_done(a[1] as u32),
        R_QUIT => r.quit(a[1] as u32, a[2] != 0),
        R_CLOSE => r.close_window(a[1] as u32),
        R_HINT => r.hint(a[1] as u32, a[2], a[3], a[4]),
        R_MAP => r.map(task, a[1] as u32, a[2] as u32),
        R_CLIP_SET => r.clip_set_from(task, a[1], a[2]),
        R_CLIP_GET => r.clip_get_into(task, a[1], a[2]),
        R_GEOMETRY => r.geometry(f32::from_bits(a[1] as u32), ((a[2] >> 32) as i32, a[2] as i32, (a[3] >> 32) as i32, a[3] as i32)),
        _ => EINVAL,
    }
}
