use crate::http::SCHEME;
use crate::json::Value;
use crate::{Holiday, Place};

const ENGLISH: [&str; 10] = ["AU", "CA", "GB", "IE", "IM", "JE", "GG", "NZ", "US", "ZA"];
const GB_REGIONS: [(&str, &str); 4] = [("England", "GB-ENG"), ("Scotland", "GB-SCT"), ("Wales", "GB-WLS"), ("Northern Ireland", "GB-NIR")];

pub fn country(p: &Place) -> Option<String> {
    let cc = p.country_code.trim().to_ascii_uppercase();
    (cc.len() == 2 && cc.bytes().all(|b| b.is_ascii_uppercase())).then_some(cc)
}

pub fn url(cc: &str) -> String {
    format!("{SCHEME}://date.nager.at/api/v3/NextPublicHolidays/{cc}")
}

fn date(s: &str) -> Option<(i32, u8, u8)> {
    let mut it = s.splitn(3, '-');
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

fn applies(h: &Value, cc: &str, region: &str) -> bool {
    if h.get("global").bool() != Some(false) {
        return true;
    }
    let code = match cc {
        "GB" => GB_REGIONS.iter().find(|(n, _)| n.eq_ignore_ascii_case(region)).map(|(_, c)| *c),
        _ => None,
    };
    code.is_some_and(|c| h.get("counties").arr().iter().any(|v| v.str() == Some(c)))
}

pub fn parse(v: &Value, p: &Place) -> Vec<Holiday> {
    let cc = country(p).unwrap_or_default();
    let english = ENGLISH.contains(&cc.as_str());
    let mut out: Vec<Holiday> = v
        .arr()
        .iter()
        .filter(|h| h.get("types").arr().iter().any(|t| matches!(t.str(), Some("Public" | "Bank"))))
        .filter(|h| applies(h, &cc, &p.region))
        .filter_map(|h| {
            let local = h.get("localName").str().filter(|s| english && !s.is_empty());
            Some(Holiday { date: date(h.get("date").str()?)?, name: local.or(h.get("name").str())?.to_string() })
        })
        .collect();
    out.sort_by_key(|h| h.date);
    out.dedup_by(|a, b| a.date == b.date);
    out
}

pub fn next(list: &[Holiday], today: (i32, u8, u8)) -> Option<Holiday> {
    list.iter().find(|h| h.date >= today).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    fn place(region: &str) -> Place {
        Place { name: String::from("X"), region: region.to_string(), country_code: String::from("gb"), lat: 0.0, lon: 0.0, timezone: String::new() }
    }

    #[test]
    fn uk_sample() {
        let v = json::parse(include_str!("../tests/data/holidays.json")).unwrap();
        let england = parse(&v, &place("England"));
        assert_eq!(england[0], Holiday { date: (2026, 12, 25), name: String::from("Christmas Day") });
        assert_eq!(england[1].name, "Boxing Day");
        assert!(england.iter().any(|h| h.date == (2027, 1, 1)));
        assert!(!england.iter().any(|h| h.date == (2027, 1, 2)));
        assert!(parse(&v, &place("Scotland")).iter().any(|h| h.date == (2027, 1, 2)));
        assert_eq!(next(&england, (2026, 12, 26)).unwrap().name, "Boxing Day");
        assert_eq!(next(&england, (2030, 1, 1)), None);
    }
}
