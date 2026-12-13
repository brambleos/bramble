use crate::http::{SCHEME, encode};
use crate::json::Value;
use crate::{Condition, Current, Day, Hour, Place, RainSoon, Units, civil, units};

const CURRENT: &str = "temperature_2m,apparent_temperature,weather_code,is_day,wind_speed_10m,wind_gusts_10m,wind_direction_10m,relative_humidity_2m,pressure_msl,uv_index,precipitation";
const HOURLY: &str = "temperature_2m,weather_code,is_day,precipitation_probability,precipitation";
const DAILY: &str = "weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,precipitation_sum,sunrise,sunset,uv_index_max";
const WET_MM: f32 = 0.1;
const LIGHT_MM: f32 = 0.5;
const HEAVY_MM: f32 = 2.5;
const RAIN_SLOTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub at: i64,
    pub mm: f32,
    pub snow_cm: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Forecast {
    pub offset: i64,
    pub current: Option<Current>,
    pub hours: Vec<Hour>,
    pub days: Vec<Day>,
    pub slots: Vec<Slot>,
}

pub fn zone(p: &Place) -> String {
    if p.timezone.is_empty() { String::from("auto") } else { encode(&p.timezone) }
}

pub fn url(p: &Place) -> String {
    format!(
        "{SCHEME}://api.open-meteo.com/v1/forecast?latitude={:.4}&longitude={:.4}&timezone={}&timeformat=unixtime&current={CURRENT}&hourly={HOURLY}&daily={DAILY}&minutely_15=precipitation,snowfall&forecast_days=8&past_days=1&forecast_hours=36&past_hours=0&forecast_minutely_15=12&past_minutely_15=0",
        p.lat,
        p.lon,
        zone(p)
    )
}

pub fn condition(code: u16) -> Condition {
    match code {
        0 => Condition::Clear,
        1 => Condition::MostlyClear,
        2 => Condition::PartlyCloudy,
        3 => Condition::Overcast,
        45 | 48 => Condition::Fog,
        51 | 53 | 55 => Condition::Drizzle,
        56 | 57 | 66 | 67 => Condition::FreezingRain,
        61 | 63 => Condition::Rain,
        65 | 82 => Condition::HeavyRain,
        68 | 69 | 83 | 84 => Condition::Sleet,
        71 | 73 | 77 => Condition::Snow,
        75 => Condition::HeavySnow,
        80 | 81 => Condition::Showers,
        85 | 86 => Condition::SnowShowers,
        95 => Condition::Thunder,
        96 | 99 => Condition::ThunderHail,
        _ => Condition::Overcast,
    }
}

fn at(obj: &Value, key: &str, i: usize) -> Option<f64> {
    obj.get(key).arr().get(i).and_then(Value::num)
}

fn f(obj: &Value, key: &str, i: usize) -> f32 {
    at(obj, key, i).unwrap_or(0.0) as f32
}

fn pct(v: f32) -> u8 {
    v.round().clamp(0.0, 100.0) as u8
}

pub fn reason(v: &Value) -> Option<String> {
    (v.get("error").bool() == Some(true)).then(|| v.get("reason").str().unwrap_or("the service refused the request").to_string())
}

pub fn parse(v: &Value) -> Result<Forecast, String> {
    if let Some(r) = reason(v) {
        return Err(r);
    }
    let offset = v.get("utc_offset_seconds").num().unwrap_or(0.0) as i64;
    let c = v.get("current");
    let current = c.get("time").num().map(|_| {
        let n = |k: &str| c.get(k).num().unwrap_or(0.0) as f32;
        Current {
            temp: n("temperature_2m"),
            feels: n("apparent_temperature"),
            condition: condition(n("weather_code") as u16),
            is_day: n("is_day") != 0.0,
            wind: n("wind_speed_10m"),
            gust: n("wind_gusts_10m"),
            wind_dir_deg: (n("wind_direction_10m").round() as i32).rem_euclid(360) as u16,
            humidity_pct: pct(n("relative_humidity_2m")),
            pressure_hpa: n("pressure_msl"),
            uv: n("uv_index"),
            precip_mm: n("precipitation"),
        }
    });
    let h = v.get("hourly");
    let hours = (0..h.get("time").arr().len())
        .filter_map(|i| {
            Some(Hour {
                at: at(h, "time", i)? as i64,
                temp: f(h, "temperature_2m", i),
                condition: condition(f(h, "weather_code", i) as u16),
                is_day: f(h, "is_day", i) != 0.0,
                precip_prob_pct: pct(f(h, "precipitation_probability", i)),
                precip_mm: f(h, "precipitation", i),
            })
        })
        .collect();
    let d = v.get("daily");
    let days = (0..d.get("time").arr().len())
        .filter_map(|i| {
            let t = at(d, "time", i)? as i64;
            Some(Day {
                date: civil((t + offset + 43_200).div_euclid(86_400)),
                min: f(d, "temperature_2m_min", i),
                max: f(d, "temperature_2m_max", i),
                condition: condition(f(d, "weather_code", i) as u16),
                precip_prob_pct: pct(f(d, "precipitation_probability_max", i)),
                precip_mm: f(d, "precipitation_sum", i),
                sunrise: at(d, "sunrise", i).unwrap_or(0.0) as i64,
                sunset: at(d, "sunset", i).unwrap_or(0.0) as i64,
                uv_max: f(d, "uv_index_max", i),
            })
        })
        .collect();
    let m = v.get("minutely_15");
    let slots = (0..m.get("time").arr().len()).filter_map(|i| Some(Slot { at: at(m, "time", i)? as i64, mm: f(m, "precipitation", i), snow_cm: f(m, "snowfall", i) })).collect();
    Ok(Forecast { offset, current, hours, days, slots })
}

fn kind(mm: &[f32], snow_cm: &[f32]) -> &'static str {
    let water: f32 = mm.iter().sum();
    let snow_water: f32 = snow_cm.iter().sum::<f32>() * 10.0 / 7.0;
    let peak = mm.iter().fold(0.0f32, |a, b| a.max(*b));
    match (snow_water * 2.0 >= water, peak) {
        (false, p) if p < LIGHT_MM => "Light rain",
        (false, p) if p >= HEAVY_MM => "Heavy rain",
        (false, _) => "Rain",
        (true, p) if p < LIGHT_MM => "Light snow",
        (true, p) if p >= HEAVY_MM => "Heavy snow",
        (true, _) => "Snow",
    }
}

fn span(minutes: usize) -> String {
    match minutes {
        60 => String::from("hour"),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} min"),
    }
}

pub fn summary(mm: &[f32], snow_cm: &[f32]) -> String {
    let wet: Vec<bool> = mm.iter().map(|m| *m >= WET_MM).collect();
    let all = span(mm.len() * 15);
    match wet.iter().position(|w| *w) {
        None => format!("Dry for the next {all}"),
        Some(0) => match wet.iter().position(|w| !*w) {
            None => format!("{} for the next {all}", kind(mm, snow_cm)),
            Some(i) => format!("{} stopping in about {} min", kind(&mm[..i], &snow_cm[..i]), i * 15),
        },
        Some(i) => {
            let end = wet[i..].iter().position(|w| !*w).map_or(mm.len(), |j| i + j);
            format!("{} starting in about {} min", kind(&mm[i..end], &snow_cm[i..end]), i * 15)
        }
    }
}

pub fn rain_soon(slots: &[Slot], now: i64, u: Units) -> Option<RainSoon> {
    let next: Vec<&Slot> = slots.iter().filter(|s| s.at > now).take(RAIN_SLOTS).collect();
    if next.len() < 4 {
        return None;
    }
    let mm: Vec<f32> = next.iter().map(|s| s.mm).collect();
    let snow: Vec<f32> = next.iter().map(|s| s.snow_cm).collect();
    Some(RainSoon { summary: summary(&mm, &snow), mm_per_15min: mm.iter().map(|m| units::rain(*m, u)).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    #[test]
    fn london_sample() {
        let v = json::parse(include_str!("../tests/data/forecast.json")).unwrap();
        let f = parse(&v).unwrap();
        assert_eq!(f.offset, 0);
        let c = f.current.as_ref().unwrap();
        assert_eq!(c.temp, 6.7);
        assert_eq!(c.feels, 3.0);
        assert_eq!(c.condition, Condition::Clear);
        assert!(c.is_day);
        assert_eq!(c.wind_dir_deg, 338);
        assert_eq!(c.humidity_pct, 59);
        assert_eq!(c.pressure_hpa, 1020.8);
        assert_eq!(f.hours.len(), 36);
        assert_eq!(f.hours[0].at, 1_796_997_600);
        assert_eq!(f.hours[1].at - f.hours[0].at, 3600);
        assert_eq!(f.days.len(), 9);
        assert_eq!(f.days[0].date, (2026, 12, 10));
        assert_eq!(f.days[1].date, (2026, 12, 11));
        assert_eq!(f.days[0].sunrise, 1_796_889_288);
        assert!(f.days.iter().all(|d| d.sunset > d.sunrise && d.max >= d.min));
        assert_eq!(f.slots.len(), 12);
        assert_eq!(f.slots[1].at - f.slots[0].at, 900);
        assert!(parse(&json::parse(r#"{"error":true,"reason":"Latitude must be in range"}"#).unwrap()).is_err());
    }

    #[test]
    fn wmo_codes() {
        let want = [
            (0, Condition::Clear),
            (1, Condition::MostlyClear),
            (2, Condition::PartlyCloudy),
            (3, Condition::Overcast),
            (45, Condition::Fog),
            (48, Condition::Fog),
            (51, Condition::Drizzle),
            (55, Condition::Drizzle),
            (56, Condition::FreezingRain),
            (61, Condition::Rain),
            (63, Condition::Rain),
            (65, Condition::HeavyRain),
            (67, Condition::FreezingRain),
            (71, Condition::Snow),
            (75, Condition::HeavySnow),
            (77, Condition::Snow),
            (80, Condition::Showers),
            (82, Condition::HeavyRain),
            (83, Condition::Sleet),
            (85, Condition::SnowShowers),
            (95, Condition::Thunder),
            (96, Condition::ThunderHail),
            (99, Condition::ThunderHail),
            (200, Condition::Overcast),
        ];
        for (code, c) in want {
            assert_eq!(condition(code), c, "code {code}");
        }
    }

    #[test]
    fn rain_summaries() {
        let dry = [0.0; 8];
        assert_eq!(summary(&dry, &dry), "Dry for the next 2 hours");
        assert_eq!(summary(&[0.0, 0.0, 0.8, 1.0, 0.4, 0.0, 0.0, 0.0], &dry), "Rain starting in about 30 min");
        assert_eq!(summary(&[0.0, 0.2, 0.3, 0.0, 0.0, 0.0, 0.0, 0.0], &dry), "Light rain starting in about 15 min");
        assert_eq!(summary(&[1.0, 3.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0], &dry), "Heavy rain stopping in about 45 min");
        assert_eq!(summary(&[0.6; 8], &dry), "Rain for the next 2 hours");
        assert_eq!(summary(&[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.7], &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.49]), "Snow starting in about 105 min");
        assert_eq!(summary(&[0.0, 0.0, 0.0, 0.0], &[0.0; 4]), "Dry for the next hour");
        let slots: Vec<Slot> = (0..12).map(|i| Slot { at: 1000 + i * 900, mm: if i >= 3 { 1.27 } else { 0.0 }, snow_cm: 0.0 }).collect();
        let r = rain_soon(&slots, 1000, Units::Us).unwrap();
        assert_eq!(r.summary, "Rain starting in about 30 min");
        assert_eq!(r.mm_per_15min.len(), 8);
        assert!((r.mm_per_15min[7] - 0.05).abs() < 0.001);
        assert!(rain_soon(&slots, 1000 + 9 * 900, Units::Metric).is_none());
    }
}
