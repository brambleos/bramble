use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::timer;

static OFFSET: AtomicU64 = AtomicU64::new(0);

pub const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
pub const DAY_NAMES: [&str; 7] = ["Thursday", "Friday", "Saturday", "Sunday", "Monday", "Tuesday", "Wednesday"];
pub const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
pub const MONTH_NAMES: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];

#[cfg(feature = "virt")]
const PL031_DATA: usize = 0x0901_0000;

pub fn init() {
    let built: u64 = env!("BRAMBLE_BUILD_EPOCH").parse().unwrap_or(0);
    set(built);
    #[cfg(feature = "virt")]
    {
        let rtc = unsafe { core::ptr::read_volatile(PL031_DATA as *const u32) } as u64;
        if rtc > built {
            set(rtc);
        }
    }
}

pub fn day_of_year(epoch: u64) -> u32 {
    let c = civil(epoch);
    (epoch / 86_400 - days_from_civil(c.year, 1, 1) as u64) as u32 + 1
}

fn counter_seconds() -> u64 {
    timer::now() / timer::freq().max(1)
}

pub fn now() -> u64 {
    OFFSET.load(Ordering::Relaxed) + counter_seconds()
}

pub fn offset() -> u64 {
    OFFSET.load(Ordering::Relaxed)
}

pub fn set(epoch: u64) {
    OFFSET.store(epoch.saturating_sub(counter_seconds()), Ordering::Relaxed);
}

pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub weekday: usize,
}

pub fn civil(epoch: u64) -> Civil {
    let days = (epoch / 86_400) as i64;
    let secs = (epoch % 86_400) as u32;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    Civil {
        year,
        month,
        day,
        hour: secs / 3600,
        minute: secs / 60 % 60,
        second: secs % 60,
        weekday: (days.rem_euclid(7)) as usize,
    }
}

pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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
        let c = civil(self.0);
        let year_now = civil(now()).year;
        if c.year == year_now {
            write!(f, "{} {:>2} {:02}:{:02}", MONTHS[(c.month - 1) as usize], c.day, c.hour, c.minute)
        } else {
            write!(f, "{} {:>2}  {}", MONTHS[(c.month - 1) as usize], c.day, c.year)
        }
    }
}
