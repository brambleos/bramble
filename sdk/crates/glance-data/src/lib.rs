mod air;
mod cache;
mod calendar;
mod config;
mod feed;
mod holiday;
mod http;
mod json;
mod places;
mod sky;
mod system;
mod units;
mod weather;

pub use config::{load_config, save_config};
pub use feed::Feed;
pub use places::search_places;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Units {
    Metric,
    Uk,
    Us,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub name: String,
    pub region: String,
    pub country_code: String,
    pub lat: f64,
    pub lon: f64,
    pub timezone: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub place: Option<Place>,
    pub units: Units,
    pub clock_24h: bool,
    pub seconds: bool,
    pub sections: Sections,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sections {
    pub hourly: bool,
    pub daily: bool,
    pub air: bool,
    pub sun_moon: bool,
    pub calendar: bool,
    pub system: bool,
    pub holiday: bool,
    pub rain_soon: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Clear,
    MostlyClear,
    PartlyCloudy,
    Overcast,
    Fog,
    Drizzle,
    Rain,
    HeavyRain,
    FreezingRain,
    Sleet,
    Snow,
    HeavySnow,
    Showers,
    SnowShowers,
    Thunder,
    ThunderHail,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Current {
    pub temp: f32,
    pub feels: f32,
    pub condition: Condition,
    pub is_day: bool,
    pub wind: f32,
    pub gust: f32,
    pub wind_dir_deg: u16,
    pub humidity_pct: u8,
    pub pressure_hpa: f32,
    pub uv: f32,
    pub precip_mm: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hour {
    pub at: i64,
    pub temp: f32,
    pub condition: Condition,
    pub is_day: bool,
    pub precip_prob_pct: u8,
    pub precip_mm: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Day {
    pub date: (i32, u8, u8),
    pub min: f32,
    pub max: f32,
    pub condition: Condition,
    pub precip_prob_pct: u8,
    pub precip_mm: f32,
    pub sunrise: i64,
    pub sunset: i64,
    pub uv_max: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RainSoon {
    pub summary: String,
    pub mm_per_15min: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Air {
    pub index: u16,
    pub label: String,
    pub pm2_5: f32,
    pub pm10: f32,
    pub pollen: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sun {
    pub sunrise: i64,
    pub sunset: i64,
    pub daylight_secs: u32,
    pub change_vs_yesterday_secs: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Moon {
    pub phase: f32,
    pub name: String,
    pub illumination_pct: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SystemInfo {
    pub wifi: Option<(String, u8)>,
    pub ip: Option<String>,
    pub cpu_temp_c: Option<f32>,
    pub uptime_secs: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Holiday {
    pub date: (i32, u8, u8),
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub place: Option<Place>,
    pub updated: Option<i64>,
    pub stale: bool,
    pub error: Option<String>,
    pub now: Option<Current>,
    pub hours: Vec<Hour>,
    pub days: Vec<Day>,
    pub rain_soon: Option<RainSoon>,
    pub air: Option<Air>,
    pub sun: Option<Sun>,
    pub moon: Moon,
    pub events: Vec<Event>,
    pub system: SystemInfo,
    pub holiday: Option<Holiday>,
}

pub(crate) fn civil(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    ((yoe + era * 400 + i64::from(month <= 2)) as i32, month, day)
}

pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl Default for Sections {
    fn default() -> Self {
        Sections { hourly: true, daily: true, air: true, sun_moon: true, calendar: true, system: true, holiday: true, rain_soon: true }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config { place: None, units: Units::Metric, clock_24h: true, seconds: false, sections: Sections::default() }
    }
}
