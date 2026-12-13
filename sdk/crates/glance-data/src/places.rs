use crate::Place;
use crate::http::{self, SCHEME, encode};
use crate::json::{self, Value};
use crate::weather::reason;

const MAX_QUERY: usize = 100;

pub fn url(query: &str) -> String {
    format!("{SCHEME}://geocoding-api.open-meteo.com/v1/search?name={}&count=10&language=en&format=json", encode(query))
}

pub fn parse(v: &Value) -> Result<Vec<Place>, String> {
    if let Some(r) = reason(v) {
        return Err(r);
    }
    Ok(v.get("results")
        .arr()
        .iter()
        .filter_map(|r| {
            let s = |k: &str| r.get(k).str().unwrap_or("").to_string();
            let region = [s("admin1"), s("country")].into_iter().find(|t| !t.is_empty()).unwrap_or_default();
            Some(Place { name: r.get("name").str()?.to_string(), region, country_code: s("country_code"), lat: r.get("latitude").num()?, lon: r.get("longitude").num()?, timezone: s("timezone") })
        })
        .collect())
}

pub fn search_places(query: &str) -> Result<Vec<Place>, String> {
    let q: String = query.trim().chars().take(MAX_QUERY).collect();
    if q.chars().count() < 2 {
        return Ok(Vec::new());
    }
    let reply = http::get(&url(&q)).map_err(|e| format!("The place search failed: {e}."))?;
    match json::parse(&reply.body) {
        Ok(v) if reply.status == 200 || reason(&v).is_some() => parse(&v).map_err(|r| format!("The place search failed: {r}.")),
        _ => Err(format!("The place search replied with error {}.", reply.status)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn london_sample() {
        let found = parse(&json::parse(include_str!("../tests/data/places.json")).unwrap()).unwrap();
        assert!(found.len() >= 3);
        assert_eq!(
            found[0],
            Place { name: String::from("London"), region: String::from("England"), country_code: String::from("GB"), lat: 51.50853, lon: -0.12574, timezone: String::from("Europe/London") }
        );
        assert_eq!(found[1].country_code, "CA");
        assert!(parse(&json::parse(r#"{"generationtime_ms":0.1}"#).unwrap()).unwrap().is_empty());
    }
}
