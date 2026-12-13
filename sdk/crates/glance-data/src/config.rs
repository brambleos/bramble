use std::fs;
use std::path::PathBuf;

use crate::{Config, Place, Sections, Units, units};

const PREFS: &str = "Library/Preferences/Glance.conf";
const BRITISH_ZONES: [&str; 6] = ["Europe/London", "Europe/Belfast", "Europe/Jersey", "Europe/Guernsey", "Europe/Isle_of_Man", "GB"];

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| String::from("/")))
}

fn path() -> PathBuf {
    home().join(PREFS)
}

pub fn default_units(desktop: &str) -> Units {
    let british = desktop.lines().any(|l| match l.split_once('=') {
        Some(("layout", v)) => v.starts_with("british"),
        Some(("tz_name", v)) => BRITISH_ZONES.contains(&v),
        _ => false,
    });
    if british { Units::Uk } else { Units::Metric }
}

fn on(b: bool) -> u8 {
    u8::from(b)
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

pub fn to_text(c: &Config) -> String {
    let s = &c.sections;
    let mut out = format!(
        "units={}\nclock_24h={}\nseconds={}\nhourly={}\ndaily={}\nair={}\nsun_moon={}\ncalendar={}\nsystem={}\nholiday={}\nrain_soon={}\n",
        units::name(c.units),
        on(c.clock_24h),
        on(c.seconds),
        on(s.hourly),
        on(s.daily),
        on(s.air),
        on(s.sun_moon),
        on(s.calendar),
        on(s.system),
        on(s.holiday),
        on(s.rain_soon)
    );
    if let Some(p) = &c.place {
        out.push_str(&format!("place={}\nregion={}\ncountry={}\nlat={}\nlon={}\ntimezone={}\n", clean(&p.name), clean(&p.region), clean(&p.country_code), p.lat, p.lon, clean(&p.timezone)));
    }
    out
}

pub fn from_text(text: &str, units: Units) -> Config {
    let mut c = Config { units, ..Config::default() };
    let mut p = Place { name: String::new(), region: String::new(), country_code: String::new(), lat: f64::NAN, lon: f64::NAN, timezone: String::new() };
    let s: &mut Sections = &mut c.sections;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        let b = v == "1";
        match k {
            "units" => c.units = units::from_name(v).unwrap_or(c.units),
            "clock_24h" => c.clock_24h = b,
            "seconds" => c.seconds = b,
            "hourly" => s.hourly = b,
            "daily" => s.daily = b,
            "air" => s.air = b,
            "sun_moon" => s.sun_moon = b,
            "calendar" => s.calendar = b,
            "system" => s.system = b,
            "holiday" => s.holiday = b,
            "rain_soon" => s.rain_soon = b,
            "place" => p.name = v.to_string(),
            "region" => p.region = v.to_string(),
            "country" => p.country_code = v.to_string(),
            "lat" => p.lat = v.parse().unwrap_or(f64::NAN),
            "lon" => p.lon = v.parse().unwrap_or(f64::NAN),
            "timezone" => p.timezone = v.to_string(),
            _ => {}
        }
    }
    if !p.name.is_empty() && (-90.0..=90.0).contains(&p.lat) && (-180.0..=180.0).contains(&p.lon) {
        c.place = Some(p);
    }
    c
}

pub fn load_config() -> Config {
    let units = default_units(&fs::read_to_string("/proc/bramble/desktop").unwrap_or_default());
    from_text(&fs::read_to_string(path()).unwrap_or_default(), units)
}

pub fn save_config(config: &Config) -> Result<(), String> {
    let path = path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    }
    let part = path.with_extension("conf.new");
    fs::write(&part, to_text(config)).and_then(|_| fs::rename(&part, &path)).map_err(|e| format!("Could not save {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let place = Place { name: String::from("London"), region: String::from("England"), country_code: String::from("GB"), lat: 51.5072, lon: -0.1276, timezone: String::from("Europe/London") };
        let c = Config { place: Some(place), units: Units::Us, seconds: true, sections: Sections { air: false, ..Sections::default() }, ..Config::default() };
        assert_eq!(from_text(&to_text(&c), Units::Metric), c);
        let fresh = from_text("", Units::Uk);
        assert_eq!(fresh, Config { units: Units::Uk, ..Config::default() });
        assert!(fresh.sections.hourly && fresh.clock_24h && !fresh.seconds && fresh.place.is_none());
        assert_eq!(default_units("dark=0\nlayout=british-pc\n"), Units::Uk);
        assert_eq!(default_units("layout=us\ntz_name=Europe/London\n"), Units::Uk);
        assert_eq!(default_units("layout=polish\ntz_name=Europe/Warsaw\n"), Units::Metric);
    }
}
