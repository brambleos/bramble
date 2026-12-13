use crate::{Day, Moon, Sun};

const QUARTER_WIDTH: f64 = 1.0 / 29.530_589;

fn sin(deg: f64) -> f64 {
    deg.to_radians().sin()
}

pub fn phase(unix: i64) -> f64 {
    let d = unix as f64 / 86_400.0 - 10_957.5;
    let g = 357.529 + 0.985_600_28 * d;
    let sun = 280.459 + 0.985_647_36 * d + 1.915 * sin(g) + 0.020 * sin(2.0 * g);
    let l = 218.316 + 13.176_396 * d;
    let m = 134.963 + 13.064_993 * d;
    let f = 93.272 + 13.229_350 * d;
    let e = 297.850 + 12.190_749 * d;
    let moon = l + 6.289 * sin(m) + 1.274 * sin(2.0 * e - m) + 0.658 * sin(2.0 * e) + 0.214 * sin(2.0 * m) - 0.186 * sin(g) - 0.114 * sin(2.0 * f);
    (moon - sun).rem_euclid(360.0) / 360.0
}

pub fn name(p: f64) -> &'static str {
    let near = |at: f64| (p - at).abs().min(1.0 - (p - at).abs()) < QUARTER_WIDTH;
    match p {
        _ if near(0.0) => "New Moon",
        _ if near(0.25) => "First Quarter",
        _ if near(0.5) => "Full Moon",
        _ if near(0.75) => "Last Quarter",
        p if p < 0.25 => "Waxing Crescent",
        p if p < 0.5 => "Waxing Gibbous",
        p if p < 0.75 => "Waning Gibbous",
        _ => "Waning Crescent",
    }
}

pub fn moon(unix: i64) -> Moon {
    let p = phase(unix);
    let lit = (1.0 - (p * std::f64::consts::TAU).cos()) / 2.0;
    Moon { phase: p as f32, name: name(p).to_string(), illumination_pct: (lit * 100.0).round().clamp(0.0, 100.0) as u8 }
}

pub fn sun(today: &Day, yesterday: Option<&Day>) -> Option<Sun> {
    let length = |d: &Day| (d.sunrise > 0 && d.sunset > d.sunrise).then_some(d.sunset - d.sunrise);
    let daylight = length(today)?;
    Some(Sun { sunrise: today.sunrise, sunset: today.sunset, daylight_secs: daylight as u32, change_vs_yesterday_secs: yesterday.and_then(length).map_or(0, |y| (daylight - y) as i32) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Condition;

    fn utc(y: i64, mo: u32, d: u32, h: i64, mi: i64) -> i64 {
        bramble_tz::days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60
    }

    #[test]
    fn known_phases() {
        let new = [utc(2024, 4, 8, 18, 21), utc(2000, 1, 6, 18, 14), utc(2025, 9, 21, 19, 54)];
        let full = [utc(2025, 3, 14, 6, 55), utc(2024, 1, 25, 17, 54), utc(2026, 3, 3, 11, 38)];
        for t in new {
            let m = moon(t);
            assert!(m.phase < 0.01 || m.phase > 0.99, "new moon at {t}: {m:?}");
            assert_eq!(m.name, "New Moon");
            assert!(m.illumination_pct <= 1);
        }
        for t in full {
            let m = moon(t);
            assert!((m.phase - 0.5).abs() < 0.01, "full moon at {t}: {m:?}");
            assert_eq!(m.name, "Full Moon");
            assert!(m.illumination_pct >= 99);
        }
        let first = moon(utc(2025, 1, 6, 23, 56));
        assert_eq!(first.name, "First Quarter");
        assert!((first.illumination_pct as i32 - 50).abs() <= 2);
        assert_eq!(moon(utc(2025, 1, 3, 12, 0)).name, "Waxing Crescent");
        assert_eq!(moon(utc(2025, 1, 17, 12, 0)).name, "Waning Gibbous");
    }

    #[test]
    fn daylight() {
        let day = |rise: i64, set: i64| Day { date: (2026, 12, 11), min: 0.0, max: 0.0, condition: Condition::Clear, precip_prob_pct: 0, precip_mm: 0.0, sunrise: rise, sunset: set, uv_max: 0.0 };
        let s = sun(&day(1000, 30_000), Some(&day(0, 0))).unwrap();
        assert_eq!((s.daylight_secs, s.change_vs_yesterday_secs), (29_000, 0));
        let s = sun(&day(1000, 30_000), Some(&day(950, 30_080))).unwrap();
        assert_eq!(s.change_vs_yesterday_secs, -130);
        assert!(sun(&day(0, 0), None).is_none());
    }
}
