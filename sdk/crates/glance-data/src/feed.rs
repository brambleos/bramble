use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::weather::Forecast;
use crate::{Air, Config, Event, Holiday, Place, Snapshot, SystemInfo, air, cache, calendar, civil, holiday, http, json, sky, system, units, unix_now, weather};

const WEATHER_EVERY: u64 = 15 * 60;
const AIR_EVERY: u64 = 30 * 60;
const HOLIDAY_EVERY: u64 = 24 * 3600;
const CALENDAR_EVERY: u64 = 5 * 60;
const SYSTEM_EVERY: u64 = 30;
const STALE_AFTER: i64 = 2 * WEATHER_EVERY as i64;
const FORCE_GAP: i64 = 60;
const BACKOFF: [u64; 4] = [60, 120, 300, 900];
const IDLE: Duration = Duration::from_secs(24 * 3600);

struct Control {
    config: Option<Config>,
    place: Option<Place>,
    refresh: bool,
    quit: bool,
}

struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
    snapshot: Mutex<Arc<Snapshot>>,
    generation: AtomicU64,
    busy: AtomicBool,
}

pub struct Feed {
    shared: Arc<Shared>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy)]
struct Job {
    next: Option<Instant>,
    fails: usize,
}

impl Job {
    fn idle() -> Job {
        Job { next: None, fails: 0 }
    }

    fn now() -> Job {
        Job { next: Some(Instant::now()), fails: 0 }
    }

    fn after(at: Option<i64>, every: u64) -> Job {
        let age = at.map(|t| unix_now() - t).filter(|a| *a >= 0);
        match age {
            Some(a) if (a as u64) < every => Job { next: Some(Instant::now() + Duration::from_secs(every - a as u64)), fails: 0 },
            _ => Job::now(),
        }
    }

    fn due(&self, now: Instant) -> bool {
        self.next.is_some_and(|n| n <= now)
    }

    fn done(&mut self, ok: bool, every: u64) {
        let wait = if ok {
            self.fails = 0;
            every
        } else {
            self.fails += 1;
            BACKOFF[(self.fails - 1).min(BACKOFF.len() - 1)].min(every)
        };
        self.next = Some(Instant::now() + Duration::from_secs(wait));
    }
}

struct Worker {
    config: Config,
    forecast: Option<Forecast>,
    weather_at: Option<i64>,
    weather_error: Option<String>,
    weather: Job,
    air: Option<Air>,
    air_at: Option<i64>,
    air_error: Option<String>,
    air_job: Job,
    holidays: Option<Vec<Holiday>>,
    holiday_job: Job,
    events: Vec<Event>,
    calendar_stamp: Option<u64>,
    calendar_job: Job,
    system: SystemInfo,
    system_job: Job,
    zone: bramble_tz::Cache,
}

fn key(p: &Place) -> String {
    format!("{:.4},{:.4},{}", p.lat, p.lon, p.timezone.replace(['\t', '\n'], " "))
}

fn holiday_key(p: &Place) -> String {
    format!("{},{}", holiday::country(p).unwrap_or_default(), p.region.replace(['\t', '\n'], " "))
}

fn fetch(url: &str, what: &str) -> Result<(u16, String), String> {
    let r = http::get(url).map_err(|e| format!("Could not update {what}: {e}."))?;
    Ok((r.status, r.body))
}

fn service_json(url: &str, what: &str) -> Result<(json::Value, String), String> {
    let (status, body) = fetch(url, what)?;
    let v = json::parse(&body).map_err(|_| format!("Could not update {what}: the service replied with error {status}."))?;
    if let Some(r) = weather::reason(&v) {
        return Err(format!("Could not update {what}: {r}."));
    }
    if status != 200 {
        return Err(format!("Could not update {what}: the service replied with error {status}."));
    }
    Ok((v, body))
}

impl Worker {
    fn new(config: Config) -> Worker {
        let mut w = Worker {
            config: Config { place: None, ..config.clone() },
            forecast: None,
            weather_at: None,
            weather_error: None,
            weather: Job::idle(),
            air: None,
            air_at: None,
            air_error: None,
            air_job: Job::idle(),
            holidays: None,
            holiday_job: Job::idle(),
            events: Vec::new(),
            calendar_stamp: None,
            calendar_job: Job::now(),
            system: SystemInfo { wifi: None, ip: None, cpu_temp_c: None, uptime_secs: 0 },
            system_job: Job::now(),
            zone: bramble_tz::Cache::new(),
        };
        w.apply(config);
        w
    }

    fn load_cache(&mut self) {
        let Some(p) = self.config.place.clone() else { return };
        let k = key(&p);
        if let Some((at, body)) = cache::load("forecast", &k)
            && let Ok(f) = json::parse(&body).and_then(|v| weather::parse(&v))
        {
            self.forecast = Some(f);
            self.weather_at = Some(at);
        }
        self.weather = Job::after(self.weather_at, WEATHER_EVERY);
        if let Some((at, body)) = cache::load("air", &k)
            && let Ok(a) = json::parse(&body).and_then(|v| air::parse(&v, air::european(&p)))
        {
            self.air = Some(a);
            self.air_at = Some(at);
        }
        self.air_job = if self.config.sections.air { Job::after(self.air_at, AIR_EVERY) } else { Job::idle() };
        let mut holiday_at = None;
        if let Some((at, body)) = cache::load("holidays", &holiday_key(&p))
            && let Ok(v) = json::parse(&body)
        {
            self.holidays = Some(holiday::parse(&v, &p));
            holiday_at = Some(at);
        }
        self.holiday_job = if self.config.sections.holiday && holiday::country(&p).is_some() { Job::after(holiday_at, HOLIDAY_EVERY) } else { Job::idle() };
    }

    fn apply(&mut self, config: Config) {
        let moved = config.place != self.config.place;
        let air_on = config.sections.air && !self.config.sections.air;
        let holiday_on = config.sections.holiday && !self.config.sections.holiday;
        let calendar_on = config.sections.calendar && !self.config.sections.calendar;
        let system_on = config.sections.system && !self.config.sections.system;
        self.config = config;
        if calendar_on {
            self.calendar_job = Job::now();
        }
        if system_on {
            self.system_job = Job::now();
        }
        if moved {
            self.forecast = None;
            self.weather_at = None;
            self.weather_error = None;
            self.air = None;
            self.air_at = None;
            self.air_error = None;
            self.holidays = None;
            self.weather = Job::idle();
            self.air_job = Job::idle();
            self.holiday_job = Job::idle();
            self.load_cache();
            return;
        }
        let Some(p) = &self.config.place else { return };
        if air_on {
            self.air_job = Job::after(self.air_at, AIR_EVERY);
        }
        if holiday_on && holiday::country(p).is_some() {
            self.holiday_job = if self.holidays.is_some() { Job { next: Some(Instant::now() + Duration::from_secs(HOLIDAY_EVERY)), fails: 0 } } else { Job::now() };
        }
    }

    fn force(&mut self) {
        let Some(p) = &self.config.place else { return };
        let now = unix_now();
        let recent = |at: Option<i64>| at.is_some_and(|t| (0..FORCE_GAP).contains(&(now - t)));
        if !recent(self.weather_at) {
            self.weather = Job::now();
        }
        if self.config.sections.air && !recent(self.air_at) {
            self.air_job = Job::now();
        }
        if self.config.sections.holiday && self.holidays.is_none() && holiday::country(p).is_some() {
            self.holiday_job = Job::now();
        }
        self.calendar_job = Job::now();
        self.system_job = Job::now();
    }

    fn get_weather(&mut self, p: &Place) {
        let result = service_json(&weather::url(p), "the weather").and_then(|(v, body)| weather::parse(&v).map(|f| (f, body)).map_err(|e| format!("Could not update the weather: {e}.")));
        let ok = result.is_ok();
        match result {
            Ok((f, body)) => {
                let at = unix_now();
                cache::save("forecast", &key(p), at, &body);
                self.forecast = Some(f);
                self.weather_at = Some(at);
                self.weather_error = None;
            }
            Err(e) => self.weather_error = Some(e),
        }
        self.weather.done(ok, WEATHER_EVERY);
    }

    fn get_air(&mut self, p: &Place) {
        let result =
            service_json(&air::url(p), "the air quality").and_then(|(v, body)| air::parse(&v, air::european(p)).map(|a| (a, body)).map_err(|e| format!("Could not update the air quality: {e}.")));
        let ok = result.is_ok();
        match result {
            Ok((a, body)) => {
                let at = unix_now();
                cache::save("air", &key(p), at, &body);
                self.air = Some(a);
                self.air_at = Some(at);
                self.air_error = None;
            }
            Err(e) => self.air_error = Some(e),
        }
        self.air_job.done(ok, AIR_EVERY);
    }

    fn get_holidays(&mut self, p: &Place) {
        let Some(cc) = holiday::country(p) else {
            self.holiday_job = Job::idle();
            return;
        };
        let ok = match fetch(&holiday::url(&cc), "the holidays") {
            Ok((200, body)) => match json::parse(&body) {
                Ok(v) => {
                    cache::save("holidays", &holiday_key(p), unix_now(), &body);
                    self.holidays = Some(holiday::parse(&v, p));
                    true
                }
                Err(_) => false,
            },
            Ok((204 | 404, _)) => {
                cache::save("holidays", &holiday_key(p), unix_now(), "[]");
                self.holidays = Some(Vec::new());
                true
            }
            _ => false,
        };
        self.holiday_job.done(ok, HOLIDAY_EVERY);
    }

    fn work(&mut self) -> bool {
        let now = Instant::now();
        let s = self.config.sections;
        let mut changed = false;
        if self.system_job.due(now) {
            if s.system {
                self.system = system::read();
            }
            self.zone.refresh();
            if s.calendar {
                let stamp = calendar::stamp();
                if self.calendar_stamp != Some(stamp) {
                    self.calendar_stamp = Some(stamp);
                    self.calendar_job = Job::now();
                }
            }
            self.system_job.done(true, SYSTEM_EVERY);
            changed = true;
        }
        if self.calendar_job.due(now) {
            self.events = if s.calendar { calendar::read(unix_now(), self.zone.tz()) } else { Vec::new() };
            self.calendar_job.done(true, CALENDAR_EVERY);
            changed = true;
        }
        let Some(p) = self.config.place.clone() else { return changed };
        let mut offline = false;
        if self.weather.due(now) {
            self.get_weather(&p);
            offline = self.weather_error.as_deref().is_some_and(http::unreachable);
            changed = true;
        }
        if self.air_job.due(now) {
            if offline {
                self.air_job.done(false, AIR_EVERY);
            } else if s.air {
                self.get_air(&p);
            } else {
                self.air_job = Job::idle();
            }
            changed = true;
        }
        if self.holiday_job.due(now) {
            if offline {
                self.holiday_job.done(false, HOLIDAY_EVERY);
            } else if s.holiday {
                self.get_holidays(&p);
            } else {
                self.holiday_job = Job::idle();
            }
            changed = true;
        }
        changed
    }

    fn next_due(&self) -> Instant {
        let mut jobs = vec![self.weather, self.air_job, self.holiday_job];
        if self.config.sections.system || self.config.sections.calendar {
            jobs.push(self.system_job);
        }
        if self.config.sections.calendar {
            jobs.push(self.calendar_job);
        }
        jobs.iter().filter_map(|j| j.next).min().unwrap_or_else(|| Instant::now() + IDLE)
    }

    fn build(&self) -> Snapshot {
        let now = unix_now();
        let u = self.config.units;
        let s = self.config.sections;
        let f = self.forecast.as_ref();
        let offset = f.map_or_else(|| self.zone.tz().offset(now) as i64, |f| f.offset);
        let today = civil((now + offset).div_euclid(86_400));
        let all_days = f.map_or(&[][..], |f| &f.days[..]);
        let first = all_days.iter().position(|d| d.date >= today).unwrap_or(all_days.len());
        let sun = all_days.get(first).filter(|d| d.date == today).and_then(|d| sky::sun(d, first.checked_sub(1).and_then(|i| all_days.get(i))));
        let has_place = self.config.place.is_some();
        Snapshot {
            place: self.config.place.clone(),
            updated: self.weather_at,
            stale: f.is_some() && (self.weather_error.is_some() || self.weather_at.is_none_or(|t| now - t > STALE_AFTER)),
            error: if has_place { self.weather_error.clone().or_else(|| if s.air { self.air_error.clone() } else { None }) } else { None },
            now: f.and_then(|f| f.current.as_ref()).map(|c| units::current(c, u)),
            hours: f.map_or_else(Vec::new, |f| f.hours.iter().filter(|h| h.at + 3600 > now).take(24).map(|h| units::hour(h, u)).collect()),
            days: all_days[first..].iter().take(7).map(|d| units::day(d, u)).collect(),
            rain_soon: f.and_then(|f| weather::rain_soon(&f.slots, now, u)),
            air: if s.air { self.air.clone() } else { None },
            sun,
            moon: sky::moon(now),
            events: if s.calendar { self.events.clone() } else { Vec::new() },
            system: if s.system { self.system.clone() } else { SystemInfo { wifi: None, ip: None, cpu_temp_c: None, uptime_secs: 0 } },
            holiday: if s.holiday { self.holidays.as_deref().and_then(|l| holiday::next(l, today)) } else { None },
        }
    }

    fn publish(&self, shared: &Shared) {
        let snap = self.build();
        let mut cur = lock(&shared.snapshot);
        if **cur != snap {
            *cur = Arc::new(snap);
            shared.generation.fetch_add(1, Ordering::Release);
        }
    }

    fn run(mut self, shared: Arc<Shared>) {
        loop {
            if self.work() {
                self.publish(&shared);
            }
            let (config, refresh) = {
                let mut c = lock(&shared.control);
                loop {
                    if c.quit {
                        return;
                    }
                    if c.config.is_some() || c.refresh {
                        break;
                    }
                    shared.busy.store(false, Ordering::Release);
                    let now = Instant::now();
                    let next = self.next_due();
                    if next <= now {
                        break;
                    }
                    c = shared.wake.wait_timeout(c, next - now).unwrap_or_else(PoisonError::into_inner).0;
                }
                (c.config.take(), std::mem::take(&mut c.refresh))
            };
            if let Some(config) = config {
                self.apply(config);
                self.publish(&shared);
            }
            if refresh {
                self.force();
            }
        }
    }
}

impl Feed {
    pub fn start(config: Config) -> Feed {
        let place = config.place.clone();
        let worker = Worker::new(config);
        let shared = Arc::new(Shared {
            control: Mutex::new(Control { config: None, place: place.clone(), refresh: false, quit: false }),
            wake: Condvar::new(),
            snapshot: Mutex::new(Arc::new(worker.build())),
            generation: AtomicU64::new(1),
            busy: AtomicBool::new(place.is_some() && worker.forecast.is_none()),
        });
        let s = shared.clone();
        if thread::Builder::new().name(String::from("glance-data")).spawn(move || worker.run(s)).is_err() {
            shared.busy.store(false, Ordering::Release);
        }
        Feed { shared }
    }

    pub fn latest(&self) -> Arc<Snapshot> {
        lock(&self.shared.snapshot).clone()
    }

    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    pub fn busy(&self) -> bool {
        self.shared.busy.load(Ordering::Acquire)
    }

    pub fn set_config(&self, config: Config) {
        let mut c = lock(&self.shared.control);
        if config.place.is_some() && config.place != c.place {
            self.shared.busy.store(true, Ordering::Release);
        }
        c.place = config.place.clone();
        c.config = Some(config);
        self.shared.wake.notify_one();
    }

    pub fn refresh(&self) {
        let mut c = lock(&self.shared.control);
        if c.place.is_some() {
            self.shared.busy.store(true, Ordering::Release);
        }
        c.refresh = true;
        self.shared.wake.notify_one();
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        lock(&self.shared.control).quit = true;
        self.shared.wake.notify_one();
    }
}
