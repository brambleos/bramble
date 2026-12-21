use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "wyse")]
use core::sync::atomic::AtomicUsize;

use crate::timer;

static OFFSET: AtomicU64 = AtomicU64::new(0);
const NANOS: u64 = 1_000_000_000;

/// The Wyse wall-clock hook: one fn pointer, set once at boot by the RTC
/// module and run on every wall-clock set, so the CMOS clock follows
/// network time. No allocation, no lock: the store and the load are both
/// atomic, and a set racing the install simply misses at most one
/// write-back (the next set, or a reboot, corrects it).
#[cfg(feature = "wyse")]
static WALL_HOOK: AtomicUsize = AtomicUsize::new(0);

/// Install the callback run after every wall-clock set (Wyse only).
#[cfg(feature = "wyse")]
pub fn set_wall_hook(hook: fn(u64)) {
    WALL_HOOK.store(hook as usize, Ordering::Relaxed);
}

pub use bramble_draw::date::*;

#[cfg(feature = "virt")]
const PL031_DATA: usize = 0x0901_0000;

/// The floor of the wall clock: no day before the one this kernel was built on.
/// The Wyse has read its battery clock by now, and that value stays; setting the
/// build time over it would also write it back into the CMOS clock.
pub fn init() {
    let built: u64 = env!("BRAMBLE_BUILD_EPOCH").parse().unwrap_or(0);
    if now() < built {
        set(built);
    }
    #[cfg(feature = "virt")]
    {
        let rtc = unsafe { core::ptr::read_volatile(PL031_DATA as *const u32) } as u64;
        if rtc > built {
            set(rtc);
        }
    }
}

fn counter_nanos() -> u64 {
    (timer::now() as u128 * NANOS as u128 / timer::freq().max(1) as u128) as u64
}

/// Realtime minus monotonic, as the signed value the vDSO page publishes. The
/// kernel has always kept this as a wrapping u64 difference; reading it back as
/// a signed offset is what lets a wall-clock step go backwards as well as
/// forwards, which is what `setdate` and a network sync both do.
pub fn offset() -> i64 {
    OFFSET.load(Ordering::Relaxed) as i64
}

pub fn now() -> u64 {
    now_ns() / NANOS
}

pub fn now_ns() -> u64 {
    OFFSET.load(Ordering::Relaxed).wrapping_add(counter_nanos())
}

pub fn set(epoch: u64) {
    set_ns(epoch.saturating_mul(NANOS));
}

pub fn set_ns(ns: u64) {
    OFFSET.store(ns.wrapping_sub(counter_nanos()), Ordering::Relaxed);
    // The published page carries the offset, so a step is only visible to
    // programs that read the clock without a system call once the page says so.
    crate::vdso::publish();
    #[cfg(feature = "wyse")]
    {
        let hook = WALL_HOOK.load(Ordering::Relaxed);
        if hook != 0 {
            unsafe { (core::mem::transmute::<usize, fn(u64)>(hook))(ns / NANOS) };
        }
    }
}

pub fn parse(text: &str) -> Option<u64> {
    let text = text.trim();
    if let Some(n) = text.strip_prefix('@') {
        return n.parse().ok();
    }
    let (date, time) = match text.split_once([' ', 'T']) {
        Some((d, t)) => (d, t.trim()),
        None => (text, "00:00"),
    };
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    let mut t = time.split(':');
    let hour: u32 = t.next()?.parse().ok()?;
    let minute: u32 = t.next().unwrap_or("0").parse().ok()?;
    let second: u32 = t.next().unwrap_or("0").parse().ok()?;
    if d.next().is_some() || !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days as u64 * 86_400 + (hour * 3600 + minute * 60 + second) as u64)
}

pub struct Long(pub u64);

impl fmt::Display for Long {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let c = civil(self.0);
        write!(
            f,
            "{} {} {:>2} {:02}:{:02}:{:02} UTC {}",
            DAYS[c.weekday],
            MONTHS[(c.month - 1) as usize],
            c.day,
            c.hour,
            c.minute,
            c.second,
            c.year
        )
    }
}

pub struct Short(pub u64);

impl fmt::Display for Short {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let c = civil(crate::tz::local(self.0));
        let year_now = civil(crate::tz::local(now())).year;
        if c.year == year_now {
            write!(f, "{} {:>2} {:02}:{:02}", MONTHS[(c.month - 1) as usize], c.day, c.hour, c.minute)
        } else {
            write!(f, "{} {:>2}  {}", MONTHS[(c.month - 1) as usize], c.day, c.year)
        }
    }
}
