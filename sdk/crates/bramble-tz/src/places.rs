use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::tab;

pub const UNIVERSAL: &str = "Universal";
pub const REGIONS: [&str; 8] = ["Europe", "Americas", "Asia", "Australia and Pacific", "Africa", "Atlantic and Indian Ocean", "Antarctica", UNIVERSAL];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub id: String,
    pub city: String,
    pub country: String,
    pub detail: String,
    pub region: &'static str,
    words: String,
}

const NAMES: &[(&str, &str)] = &[
    ("America/Sao_Paulo", "São Paulo"),
    ("America/Bogota", "Bogotá"),
    ("America/St_Johns", "St. John’s"),
    ("Atlantic/Reykjavik", "Reykjavík"),
    ("America/Mexico_City", "Mexico City"),
    ("Antarctica/DumontDUrville", "Dumont d’Urville"),
];

const ALSO: &[(&str, &str)] = &[
    ("Europe/London", "GMT BST England Scotland Wales Northern Ireland Britain UK Edinburgh Manchester Birmingham Glasgow Cardiff Belfast Leeds Liverpool Bristol"),
    ("Europe/Dublin", "IST Cork Galway Eire"),
    ("Europe/Lisbon", "WET WEST Porto"),
    ("Europe/Madrid", "CET CEST Barcelona Valencia Seville Bilbao"),
    ("Europe/Paris", "CET CEST Lyon Marseille Toulouse Nice"),
    ("Europe/Brussels", "CET CEST Antwerp"),
    ("Europe/Amsterdam", "CET CEST Rotterdam The Hague Utrecht Holland"),
    ("Europe/Berlin", "CET CEST Munich Hamburg Frankfurt Cologne Stuttgart"),
    ("Europe/Zurich", "CET CEST Geneva Bern Basel"),
    ("Europe/Rome", "CET CEST Milan Naples Turin Florence Venice"),
    ("Europe/Vienna", "CET CEST Salzburg Graz"),
    ("Europe/Prague", "CET CEST Czechia Brno"),
    ("Europe/Warsaw", "CET CEST Polska Warszawa Kraków Wrocław Gdańsk Poznań Łódź Szczecin Lublin Katowice Białystok"),
    ("Europe/Budapest", "CET CEST Debrecen"),
    ("Europe/Copenhagen", "CET CEST Aarhus"),
    ("Europe/Oslo", "CET CEST Bergen"),
    ("Europe/Stockholm", "CET CEST Gothenburg Malmö"),
    ("Europe/Helsinki", "EET EEST"),
    ("Europe/Athens", "EET EEST Thessaloniki"),
    ("Europe/Bucharest", "EET EEST Cluj"),
    ("Europe/Kyiv", "EET EEST Kiev Lviv Odesa Kharkiv"),
    ("Europe/Istanbul", "Türkiye Ankara Izmir"),
    ("Europe/Moscow", "MSK Saint Petersburg St Petersburg"),
    ("Africa/Lagos", "WAT Abuja"),
    ("Africa/Johannesburg", "SAST Cape Town Pretoria Durban"),
    ("Africa/Nairobi", "EAT"),
    ("Asia/Riyadh", "Jeddah Mecca"),
    ("Asia/Tehran", "Mashhad Isfahan"),
    ("Asia/Dubai", "Abu Dhabi UAE"),
    ("Asia/Karachi", "PKT Lahore Islamabad"),
    ("Asia/Kolkata", "IST Mumbai Delhi New Delhi Calcutta Bengaluru Bangalore Chennai Hyderabad"),
    ("Asia/Dhaka", "Chittagong"),
    ("Asia/Ho_Chi_Minh", "Hanoi Saigon"),
    ("Asia/Jakarta", "WIB Surabaya Bandung"),
    ("Asia/Kuala_Lumpur", "Malaysia"),
    ("Asia/Shanghai", "CST Beijing Shenzhen Guangzhou Chengdu Wuhan"),
    ("Asia/Hong_Kong", "HKT"),
    ("Asia/Taipei", "CST Kaohsiung"),
    ("Asia/Manila", "PHT PST Cebu Quezon"),
    ("Asia/Seoul", "KST Korea Busan Incheon"),
    ("Asia/Tokyo", "JST Osaka Kyoto Yokohama Nagoya Sapporo"),
    ("Australia/Perth", "AWST"),
    ("Australia/Darwin", "ACST Alice Springs"),
    ("Australia/Adelaide", "ACST ACDT"),
    ("Australia/Brisbane", "AEST Gold Coast Cairns"),
    ("Australia/Sydney", "AEST AEDT Canberra Newcastle"),
    ("Australia/Melbourne", "AEST AEDT Geelong"),
    ("Australia/Hobart", "AEST AEDT Tasmania Launceston"),
    ("Pacific/Auckland", "NZST NZDT Wellington Christchurch"),
    ("Pacific/Honolulu", "HST Hawaii"),
    ("America/Anchorage", "AKST AKDT Alaska Fairbanks"),
    ("America/Los_Angeles", "PST PDT USA San Francisco Seattle San Diego Las Vegas Portland California"),
    ("America/Vancouver", "PST PDT"),
    ("America/Phoenix", "MST Arizona Tucson"),
    ("America/Denver", "MST MDT USA Salt Lake City Albuquerque Boise"),
    ("America/Edmonton", "MST MDT Calgary"),
    ("America/Mexico_City", "CST Guadalajara Monterrey"),
    ("America/Chicago", "CST CDT USA Dallas Houston Austin Minneapolis New Orleans Kansas City"),
    ("America/Winnipeg", "CST CDT"),
    ("America/New_York", "EST EDT USA NYC Washington Boston Philadelphia Miami Atlanta"),
    ("America/Toronto", "EST EDT Ottawa Montreal Montréal Quebec"),
    ("America/Halifax", "AST ADT Nova Scotia"),
    ("America/St_Johns", "NST NDT Newfoundland"),
    ("America/Sao_Paulo", "Rio de Janeiro Brasília"),
    ("America/Bogota", "Medellín"),
];

pub fn fixed_label(seconds: i32) -> String {
    let m = seconds.unsigned_abs() / 60;
    format!("UTC{}{:02}:{:02}", if seconds < 0 { '−' } else { '+' }, m / 60, m % 60)
}

fn region(id: &str) -> &'static str {
    match id.split('/').next().unwrap_or("") {
        "Europe" => REGIONS[0],
        "America" => REGIONS[1],
        "Asia" => REGIONS[2],
        "Australia" | "Pacific" => REGIONS[3],
        "Africa" => REGIONS[4],
        "Atlantic" | "Indian" => REGIONS[5],
        "Antarctica" | "Arctic" => REGIONS[6],
        _ => UNIVERSAL,
    }
}

fn fold(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ą' => 'a',
        'ć' | 'ç' | 'č' => 'c',
        'é' | 'è' | 'ê' | 'ë' | 'ę' | 'ě' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ł' => 'l',
        'ń' | 'ñ' => 'n',
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' => 'o',
        'ś' | 'š' => 's',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ź' | 'ż' | 'ž' => 'z',
        '’' | '\'' => '\0',
        _ => c,
    }
}

fn folded(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).map(fold).filter(|c| *c != '\0').collect()
}

fn split(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty())
}

impl Place {
    fn new(id: &str, city: String, country: String, detail: String, region: &'static str, extra: &str) -> Place {
        let also = ALSO.iter().find(|(i, _)| *i == id).map_or("", |a| a.1);
        let words = folded(&format!("{city} {country} {detail} {region} {} {also} {extra}", id.replace(['/', '_'], " ")));
        Place { id: id.to_string(), city, country, detail, region, words }
    }

    pub fn label(&self) -> String {
        if self.region == UNIVERSAL || self.country.is_empty() || self.city == self.country { self.city.clone() } else { format!("{}, {}", self.city, self.country) }
    }

    pub fn fixed(&self) -> bool {
        self.region == UNIVERSAL
    }
}

fn universal() -> Vec<Place> {
    let mut list = alloc::vec![Place::new("UTC", String::from("UTC"), String::from("Coordinated Universal Time"), String::new(), UNIVERSAL, "GMT Universal Zulu")];
    for hours in (-14i32..=12).rev() {
        if hours == 0 {
            continue;
        }
        let id = format!("Etc/GMT{:+}", hours);
        let label = fixed_label(-hours * 3600);
        let extra = format!("utc gmt {} {}", hours.unsigned_abs(), if hours < 0 { "plus" } else { "minus" });
        list.push(Place::new(&id, label, String::from("Fixed offset, no summer time"), String::new(), UNIVERSAL, &extra));
    }
    list
}

pub fn catalog(zone_tab: &str, iso3166: &str) -> Vec<Place> {
    let names: Vec<(&str, &str)> = tab::countries(iso3166).collect();
    let mut list: Vec<Place> = Vec::new();
    for e in tab::zones(zone_tab) {
        if list.iter().any(|p| p.id == e.id) {
            continue;
        }
        let code = e.countries.split(',').next().unwrap_or("");
        let country = names.iter().find(|(c, _)| *c == code).map_or(code, |n| n.1).to_string();
        let city = NAMES.iter().find(|(i, _)| *i == e.id).map_or_else(|| e.id.rsplit('/').next().unwrap_or(e.id).replace('_', " "), |n| n.1.to_string());
        list.push(Place::new(e.id, city, country, e.comment.to_string(), region(e.id), code));
    }
    list.sort_by_cached_key(|p| (REGIONS.iter().position(|r| *r == p.region), folded(&p.city)));
    list.extend(universal());
    list
}

pub fn find<'a>(places: &'a [Place], id: &str) -> Option<&'a Place> {
    places.iter().find(|p| p.id == id)
}

fn signs(query: &str) -> String {
    let mut out = String::new();
    let mut it = query.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '+' if it.peek().is_some_and(char::is_ascii_digit) => out.push_str(" plus "),
            '-' | '−' if it.peek().is_some_and(char::is_ascii_digit) => out.push_str(" minus "),
            c => out.push(c),
        }
    }
    out
}

pub fn search<'a>(places: &'a [Place], query: &str) -> Vec<&'a Place> {
    let query = folded(&signs(query));
    let words: Vec<&str> = split(&query).collect();
    if words.is_empty() {
        return places.iter().collect();
    }
    let mut hits: Vec<(u8, &Place)> = Vec::new();
    for p in places {
        if words.iter().all(|w| split(&p.words).any(|part| part.starts_with(w))) {
            let city = folded(&p.city);
            let rank = if city.starts_with(words[0]) {
                0
            } else if folded(&p.country).starts_with(words[0]) {
                1
            } else {
                2
            };
            hits.push((rank, p));
        }
    }
    hits.sort_by_key(|h| h.0);
    hits.into_iter().map(|h| h.1).collect()
}
