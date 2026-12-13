use crate::http::SCHEME;
use crate::json::Value;
use crate::weather::{reason, zone};
use crate::{Air, Place};

const EUROPE: [&str; 52] = [
    "AD", "AL", "AT", "AX", "BA", "BE", "BG", "BY", "CH", "CY", "CZ", "DE", "DK", "EE", "ES", "FI", "FO", "FR", "GB", "GG", "GI", "GR", "HR", "HU", "IE", "IM", "IS", "IT", "JE", "LI", "LT", "LU",
    "LV", "MC", "MD", "ME", "MK", "MT", "NL", "NO", "PL", "PT", "RO", "RS", "SE", "SI", "SJ", "SK", "SM", "UA", "VA", "XK",
];
const POLLEN: [(&str, &str, [f64; 3]); 6] = [
    ("grass_pollen", "Grass", [30.0, 50.0, 150.0]),
    ("birch_pollen", "Birch", [40.0, 80.0, 200.0]),
    ("alder_pollen", "Alder", [10.0, 50.0, 100.0]),
    ("olive_pollen", "Olive", [50.0, 200.0, 400.0]),
    ("mugwort_pollen", "Mugwort", [10.0, 30.0, 50.0]),
    ("ragweed_pollen", "Ragweed", [10.0, 30.0, 50.0]),
];
const LEVELS: [&str; 4] = ["low", "moderate", "high", "very high"];

pub fn european(p: &Place) -> bool {
    if p.country_code.is_empty() {
        return (34.0..72.0).contains(&p.lat) && (-25.0..45.0).contains(&p.lon);
    }
    EUROPE.contains(&p.country_code.to_ascii_uppercase().as_str())
}

pub fn url(p: &Place) -> String {
    let pollen: Vec<&str> = POLLEN.iter().map(|(k, _, _)| *k).collect();
    format!(
        "{SCHEME}://air-quality-api.open-meteo.com/v1/air-quality?latitude={:.4}&longitude={:.4}&timezone={}&timeformat=unixtime&current=european_aqi,us_aqi,pm2_5,pm10,{}",
        p.lat,
        p.lon,
        zone(p),
        pollen.join(",")
    )
}

fn eu_label(i: f64) -> &'static str {
    match i {
        i if i <= 20.0 => "Good",
        i if i <= 40.0 => "Fair",
        i if i <= 60.0 => "Moderate",
        i if i <= 80.0 => "Poor",
        i if i <= 100.0 => "Very poor",
        _ => "Extremely poor",
    }
}

fn us_label(i: f64) -> &'static str {
    match i {
        i if i <= 50.0 => "Good",
        i if i <= 100.0 => "Moderate",
        i if i <= 150.0 => "Unhealthy for sensitive groups",
        i if i <= 200.0 => "Unhealthy",
        i if i <= 300.0 => "Very unhealthy",
        _ => "Hazardous",
    }
}

fn pollen(c: &Value) -> Option<String> {
    let mut best: Option<(usize, f64, &str)> = None;
    for (key, name, steps) in POLLEN {
        let Some(v) = c.get(key).num().filter(|v| *v >= 1.0) else { continue };
        let level = steps.iter().filter(|s| v >= **s).count();
        let score = v / steps[0];
        if best.is_none_or(|(l, s, _)| level > l || level == l && score > s) {
            best = Some((level, score, name));
        }
    }
    best.map(|(level, _, name)| format!("{name} pollen {}", LEVELS[level]))
}

pub fn parse(v: &Value, european: bool) -> Result<Air, String> {
    if let Some(r) = reason(v) {
        return Err(r);
    }
    let c = v.get("current");
    let (key, label): (&str, fn(f64) -> &'static str) = if european { ("european_aqi", eu_label) } else { ("us_aqi", us_label) };
    let index = c.get(key).num().ok_or_else(|| String::from("no air quality index for this place"))?;
    Ok(Air {
        index: index.round().clamp(0.0, 999.0) as u16,
        label: label(index).to_string(),
        pm2_5: c.get("pm2_5").num().unwrap_or(0.0) as f32,
        pm10: c.get("pm10").num().unwrap_or(0.0) as f32,
        pollen: pollen(c),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    #[test]
    fn samples() {
        let london = parse(&json::parse(include_str!("../tests/data/air.json")).unwrap(), true).unwrap();
        assert_eq!(london, Air { index: 36, label: String::from("Fair"), pm2_5: 3.9, pm10: 7.0, pollen: None });
        let nyc = parse(&json::parse(include_str!("../tests/data/air-nyc.json")).unwrap(), false).unwrap();
        assert_eq!((nyc.index, nyc.label.as_str(), nyc.pollen), (71, "Moderate", None));
        let spring = json::parse(r#"{"current":{"european_aqi":18,"grass_pollen":62.0,"birch_pollen":45.0,"alder_pollen":null}}"#).unwrap();
        assert_eq!(parse(&spring, true).unwrap().pollen.as_deref(), Some("Grass pollen high"));
        let place = |cc: &str, lat: f64, lon: f64| Place { name: String::new(), region: String::new(), country_code: cc.to_string(), lat, lon, timezone: String::new() };
        assert!(european(&place("gb", 51.5, -0.1)));
        assert!(!european(&place("US", 40.7, -74.0)));
        assert!(european(&place("", 52.2, 21.0)));
    }
}
