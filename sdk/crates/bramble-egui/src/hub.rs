//! Waiting. One thread owns the windows; it sleeps in the kernel until an event for one of them,
//! a wake from another thread or a set time, so an idle program uses no processor at all.

use bramble_gui::window::{self, Event as Ev, Wake};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

static WAKE: OnceLock<i32> = OnceLock::new();
static RUNG: AtomicBool = AtomicBool::new(false);
static OWNER: OnceLock<std::thread::ThreadId> = OnceLock::new();

thread_local! {
    /// Events of other windows that came while a dialog was up.
    static KEPT: RefCell<VecDeque<(u32, Ev)>> = const { RefCell::new(VecDeque::new()) };
}

fn wake_fd() -> i32 {
    #[cfg(target_os = "linux")]
    let make = || unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    // Other systems only run this crate's tests, which open no window.
    #[cfg(not(target_os = "linux"))]
    let make = || -1;
    *WAKE.get_or_init(make)
}

/// Ends the wait of the thread that owns the windows. Any thread may call it; calls before the
/// wait has ended cost nothing more.
pub fn wake() {
    if !RUNG.swap(true, Ordering::AcqRel) {
        let one = 1u64;
        unsafe { libc::write(wake_fd(), (&raw const one).cast(), 8) };
    }
}

/// True on the thread that owns the windows.
pub fn on_owner() -> bool {
    OWNER.get() == Some(&std::thread::current().id())
}

pub fn has_owner() -> bool {
    OWNER.get().is_some()
}

pub enum Next {
    Event(u32, Ev),
    Woken,
    Time,
}

/// The thread that owns the windows makes one and waits with it.
pub struct Hub(());

impl Hub {
    pub fn new() -> Hub {
        let _ = OWNER.set(std::thread::current().id());
        wake_fd();
        Hub(())
    }

    /// The next event, at once if one waits. None as the time waits as long as it takes.
    pub fn next(&self, until: Option<Instant>) -> Next {
        if let Some((id, e)) = KEPT.with_borrow_mut(VecDeque::pop_front) {
            return Next::Event(id, e);
        }
        self.wait(until)
    }

    fn wait(&self, until: Option<Instant>) -> Next {
        let fd = wake_fd();
        loop {
            let ms = match until {
                None => -1,
                Some(t) => {
                    let left = t.saturating_duration_since(Instant::now());
                    left.as_micros().div_ceil(1000).min(60_000) as i64
                }
            };
            match window::wait(ms, &[fd]) {
                Wake::Event(id, e) => return Next::Event(id, e),
                Wake::Ready => {
                    RUNG.store(false, Ordering::Release);
                    let mut count = 0u64;
                    unsafe { libc::read(fd, (&raw mut count).cast(), 8) };
                    return Next::Woken;
                }
                Wake::Idle => {
                    if until.is_some_and(|t| Instant::now() >= t) {
                        return Next::Time;
                    }
                }
            }
        }
    }

    /// The same for a dialog: events of other windows are kept for later, except mouse and
    /// keys, which a window under a dialog does not take.
    pub(crate) fn next_for(&self, id: u32, until: Option<Instant>) -> Next {
        loop {
            match self.wait(until) {
                Next::Event(at, e) if at != id => {
                    if !matches!(e, Ev::Move { .. } | Ev::Down { .. } | Ev::Up { .. } | Ev::Wheel { .. } | Ev::Key { .. }) {
                        KEPT.with_borrow_mut(|k| k.push_back((at, e)));
                    }
                }
                n => return n,
            }
        }
    }
}

impl Default for Hub {
    fn default() -> Self {
        Hub::new()
    }
}

/// Opens a file or an address with the program Bramble has for it.
pub fn open_url(url: &str) {
    const DESK_OPEN: u64 = 1038;
    let target = match url.strip_prefix("file://") {
        Some(path) => format!("open:{path}"),
        None if url.starts_with("open:") || url.starts_with("app:") || url.starts_with("settings:") => url.to_owned(),
        None => {
            log::warn!("Bramble opens files, not web addresses: {url}");
            return;
        }
    };
    bramble_gui::sys::syscall(DESK_OPEN, target.as_ptr() as u64, target.len() as u64, 0, 0);
}
