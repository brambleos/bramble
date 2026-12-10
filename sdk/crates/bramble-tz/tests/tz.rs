use bramble_tz::{Local, Source, Tz, classify, days_from_civil, name_in, places, tab, valid_name};

fn utc(y: i64, mo: u32, d: u32, h: i64, mi: i64) -> i64 {
    days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60
}

fn tz(spec: &str) -> Tz {
    Tz::posix(spec).unwrap_or_else(|| panic!("{spec} did not parse"))
}

#[test]
fn london_rule() {
    let z = tz("GMT0BST,M3.5.0/1,M10.5.0");
    assert_eq!(z.offset(utc(2026, 3, 29, 0, 59)), 0);
    assert_eq!(z.offset(utc(2026, 3, 29, 1, 0)), 3600);
    assert_eq!(z.abbr(utc(2026, 7, 1, 12, 0)), "BST");
    assert_eq!(z.offset(utc(2026, 10, 25, 0, 59)), 3600);
    assert_eq!(z.offset(utc(2026, 10, 25, 1, 0)), 0);
    assert_eq!(z.abbr(utc(2026, 12, 9, 12, 0)), "GMT");
    assert_eq!(z.next_change(utc(2026, 12, 9, 12, 0)), Some(utc(2027, 3, 28, 1, 0)));
    assert!(z.info(utc(2026, 7, 1, 0, 0)).dst);
}

#[test]
fn americas_and_south() {
    let ny = tz("EST5EDT,M3.2.0,M11.1.0");
    assert_eq!(ny.offset(utc(2026, 3, 8, 6, 59)), -5 * 3600);
    assert_eq!(ny.offset(utc(2026, 3, 8, 7, 0)), -4 * 3600);
    assert_eq!(ny.offset(utc(2026, 11, 1, 5, 59)), -4 * 3600);
    assert_eq!(ny.offset(utc(2026, 11, 1, 6, 0)), -5 * 3600);
    let syd = tz("AEST-10AEDT,M10.1.0,M4.1.0/3");
    assert_eq!(syd.offset(utc(2026, 1, 1, 0, 0)), 11 * 3600);
    assert_eq!(syd.offset(utc(2026, 4, 4, 15, 59)), 11 * 3600);
    assert_eq!(syd.offset(utc(2026, 4, 4, 16, 0)), 10 * 3600);
    assert_eq!(syd.offset(utc(2026, 10, 3, 15, 59)), 10 * 3600);
    assert_eq!(syd.offset(utc(2026, 10, 3, 16, 0)), 11 * 3600);
    let ktm = tz("<+0545>-5:45");
    assert_eq!(ktm.offset(utc(2026, 6, 1, 0, 0)), 5 * 3600 + 45 * 60);
    assert_eq!(ktm.abbr(0), "+0545");
    assert_eq!(ktm.next_change(0), None);
    assert_eq!(tz("<-03>3<-02>,M3.5.0/-2,M10.5.0/-1").offset(utc(2026, 7, 1, 0, 0)), -2 * 3600);
}

#[test]
fn whole_year_summer() {
    let z = tz("EST5EDT,0/0,J365/25");
    for m in 1..=12 {
        assert_eq!(z.offset(utc(2026, m, 15, 12, 0)), -4 * 3600, "month {m}");
    }
    assert_eq!(z.offset(utc(2026, 1, 1, 0, 0)), -4 * 3600);
    assert_eq!(z.next_change(utc(2026, 6, 1, 0, 0)), None);
}

#[test]
fn bad_rules() {
    for spec in ["", "GM0", "GMT", "GMT0BST,M13.1.0,M10.5.0", "GMT0BST,M3.6.0,M10.5.0", "GMT0BST,J366,J1", "<+05", "GMT25"] {
        assert!(Tz::posix(spec).is_none(), "{spec:?} parsed");
    }
}

#[test]
fn local_to_utc() {
    let z = tz("GMT0BST,M3.5.0/1,M10.5.0");
    assert_eq!(z.to_utc(utc(2026, 12, 9, 12, 0)), Local::One(utc(2026, 12, 9, 12, 0)));
    assert_eq!(z.to_utc(utc(2026, 7, 1, 12, 0)), Local::One(utc(2026, 7, 1, 11, 0)));
    assert_eq!(z.to_utc(utc(2026, 3, 29, 1, 30)), Local::Gap(utc(2026, 3, 29, 1, 0)));
    assert_eq!(z.to_utc(utc(2026, 10, 25, 1, 30)), Local::Two(utc(2026, 10, 25, 0, 30), utc(2026, 10, 25, 1, 30)));
    let ktm = tz("<+0545>-5:45");
    assert_eq!(ktm.to_utc(utc(2026, 12, 9, 10, 15)), Local::One(utc(2026, 12, 9, 4, 30)));
}

#[test]
fn names_and_sources() {
    assert!(valid_name("Europe/London"));
    assert!(valid_name("Etc/GMT+5"));
    assert!(!valid_name("../etc/passwd"));
    assert!(!valid_name("/etc/localtime"));
    assert!(!valid_name("Europe//London"));
    assert_eq!(name_in("/usr/share/zoneinfo/America/New_York"), Some("America/New_York"));
    assert_eq!(name_in("../zoneinfo/UTC"), Some("UTC"));
    assert_eq!(name_in("/etc/elsewhere"), None);
    assert_eq!(classify("Europe/Warsaw"), Source::Name("Europe/Warsaw"));
    assert_eq!(classify(":Europe/Warsaw"), Source::Name("Europe/Warsaw"));
    assert_eq!(classify(":/etc/localtime"), Source::Path("/etc/localtime"));
    assert!(matches!(classify("CET-1CEST,M3.5.0,M10.5.0/3"), Source::Rule(_)));
    assert!(matches!(classify(""), Source::Rule(_)));
}

#[test]
fn tables() {
    let zones = "# comment\nGB\t+513030-0000731\tEurope/London\nUS\t+404251-0740023\tAmerica/New_York\tEastern (most areas)\nXX\tbad\t../x\n";
    let list: Vec<_> = tab::zones(zones).collect();
    assert_eq!(list.len(), 2);
    assert_eq!(list[1].id, "America/New_York");
    assert_eq!(list[1].comment, "Eastern (most areas)");
    assert_eq!(list[0].countries, "GB");
    let names: Vec<_> = tab::countries("#c\nGB\tBritain (UK)\nPL\tPoland\n").collect();
    assert_eq!(names, vec![("GB", "Britain (UK)"), ("PL", "Poland")]);
}

fn tzif(times: &[i64], idx: &[u8], kinds: &[(i32, bool, u8)], abbrs: &[u8], footer: &str) -> Vec<u8> {
    let head = |v: u8| {
        let mut h = b"TZif".to_vec();
        h.push(v);
        h.extend([0u8; 15]);
        for n in [0, 0, 0, times.len(), kinds.len(), abbrs.len()] {
            h.extend((n as u32).to_be_bytes());
        }
        h
    };
    let mut d = head(b'2');
    for t in times {
        d.extend((*t as i32).to_be_bytes());
    }
    d.extend(idx);
    for (o, dst, a) in kinds {
        d.extend(o.to_be_bytes());
        d.push(*dst as u8);
        d.push(*a);
    }
    d.extend(abbrs);
    d.extend(head(b'2'));
    for t in times {
        d.extend(t.to_be_bytes());
    }
    d.extend(idx);
    for (o, dst, a) in kinds {
        d.extend(o.to_be_bytes());
        d.push(*dst as u8);
        d.push(*a);
    }
    d.extend(abbrs);
    d.push(b'\n');
    d.extend(footer.as_bytes());
    d.push(b'\n');
    d
}

#[test]
fn zone_files() {
    let t1 = utc(1990, 1, 1, 0, 0);
    let data = tzif(&[t1], &[1], &[(3600, false, 0), (0, false, 4)], b"LMT\0GMT\0BST\0", "GMT0BST,M3.5.0/1,M10.5.0");
    let z = Tz::parse(&data).expect("parses");
    assert_eq!(z.abbr(t1 - 1), "LMT");
    assert_eq!(z.offset(t1 - 1), 3600);
    assert_eq!(z.abbr(t1), "GMT");
    assert_eq!(z.offset(utc(2026, 7, 1, 0, 0)), 3600);
    assert_eq!(z.abbr(utc(2026, 7, 1, 0, 0)), "BST");
    assert_eq!(z.footer(), "GMT0BST,M3.5.0/1,M10.5.0");
    assert_eq!(z.next_change(t1 - 10), Some(t1));
    assert_eq!(z.next_change(t1), Some(utc(1990, 3, 25, 1, 0)));
    assert!(Tz::parse(&data[..data.len() - 30]).is_none());
    assert!(Tz::parse(b"TZif2").is_none());
    let mut bad = data.clone();
    bad[44 + 4 + 1] = 0;
    let _ = Tz::parse(&bad);
}

#[test]
fn every_compiled_zone() {
    let Ok(dir) = std::env::var("BRAMBLE_ZONEINFO") else { return };
    let mut n = 0;
    let mut stack = vec![std::path::PathBuf::from(&dir)];
    while let Some(p) = stack.pop() {
        for e in std::fs::read_dir(&p).unwrap().flatten() {
            let path = e.path();
            let meta = std::fs::metadata(&path).unwrap();
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            let data = std::fs::read(&path).unwrap();
            if !data.starts_with(b"TZif") {
                continue;
            }
            let z = Tz::parse(&data).unwrap_or_else(|| panic!("{} did not parse", path.display()));
            let mut t = utc(1970, 1, 1, 0, 0);
            while t < utc(2045, 1, 1, 0, 0) {
                let l = z.local(t);
                let back = z.to_utc(l);
                let ok = match back {
                    Local::One(u) => u == t,
                    Local::Two(a, b) => a == t || b == t,
                    Local::Gap(_) => false,
                };
                assert!(ok, "{}: {t} -> local {l} -> {back:?}", path.display());
                t += 86_400 * 7 + 3600;
            }
            n += 1;
        }
    }
    assert!(n > 300, "only {n} zone files in {dir}");
}

const ZONE_TAB: &str = "# c\nGB\t+513030-0000731\tEurope/London\nPL\t+5215+02100\tEurope/Warsaw\nUS\t+404251-0740023\tAmerica/New_York\tEastern (most areas)\nUS\t+415100-0873900\tAmerica/Chicago\tCentral (most areas)\nIN\t+2232+08822\tAsia/Kolkata\nBR\t-2332-04637\tAmerica/Sao_Paulo\tBrazil (southeast)\nCA\t+4734-05243\tAmerica/St_Johns\tNewfoundland\nNP\t+2743+08519\tAsia/Kathmandu\nAU\t-3352+15113\tAustralia/Sydney\tNew South Wales\n";
const ISO: &str = "#c\nAU\tAustralia\nBR\tBrazil\nCA\tCanada\nGB\tBritain (UK)\nIN\tIndia\nNP\tNepal\nPL\tPoland\nUS\tUnited States\n";

#[test]
fn place_search() {
    let list = places::catalog(ZONE_TAB, ISO);
    let first = |q: &str| places::search(&list, q).first().map(|p| p.id.clone());
    assert_eq!(first("lon").as_deref(), Some("Europe/London"));
    assert_eq!(first("krakow").as_deref(), Some("Europe/Warsaw"));
    assert_eq!(first("Łódź").as_deref(), Some("Europe/Warsaw"));
    assert_eq!(first("poland").as_deref(), Some("Europe/Warsaw"));
    assert_eq!(first("new york").as_deref(), Some("America/New_York"));
    assert_eq!(first("delhi").as_deref(), Some("Asia/Kolkata"));
    assert_eq!(first("sao paulo").as_deref(), Some("America/Sao_Paulo"));
    assert_eq!(first("St. John's").as_deref(), Some("America/St_Johns"));
    assert_eq!(first("kathm").as_deref(), Some("Asia/Kathmandu"));
    assert_eq!(first("utc+5").as_deref(), Some("Etc/GMT-5"));
    assert!(places::search(&list, "zzzz").is_empty());
    assert_eq!(places::search(&list, "").len(), list.len());
    assert_eq!(list.len(), 9 + 27);
    let order: Vec<usize> = list.iter().map(|p| places::REGIONS.iter().position(|r| *r == p.region).unwrap()).collect();
    assert!(order.windows(2).all(|w| w[0] <= w[1]));
    let ny = places::find(&list, "America/New_York").unwrap();
    assert_eq!((ny.city.as_str(), ny.country.as_str(), ny.detail.as_str()), ("New York", "United States", "Eastern (most areas)"));
    assert_eq!(ny.label(), "New York, United States");
    assert_eq!(places::find(&list, "America/Sao_Paulo").unwrap().city, "São Paulo");
    let fixed = places::find(&list, "Etc/GMT+5").unwrap();
    assert!(fixed.fixed());
    assert_eq!(fixed.label(), "UTC−05:00");
    assert_eq!(places::fixed_label(5 * 3600 + 45 * 60), "UTC+05:45");
    let empty = places::catalog("", "");
    assert_eq!(empty.first().map(|p| p.id.as_str()), Some("UTC"));
}

#[test]
fn compiled_catalog() {
    let Ok(dir) = std::env::var("BRAMBLE_ZONEINFO") else { return };
    let read = |f: &str| std::fs::read_to_string(format!("{dir}/{f}")).unwrap();
    let list = places::catalog(&read("zone.tab"), &read("iso3166.tab"));
    assert!(list.len() > 400, "{} places", list.len());
    for p in &list {
        let data = std::fs::read(format!("{dir}/{}", p.id)).unwrap_or_else(|e| panic!("{}: {e}", p.id));
        assert!(Tz::parse(&data).is_some(), "{} did not parse", p.id);
        assert!(!p.country.is_empty() && p.country.len() > 2 || p.fixed(), "{} has no country name", p.id);
    }
    let first = |q: &str| places::search(&list, q).first().map(|p| p.id.clone());
    assert_eq!(first("london").as_deref(), Some("Europe/London"));
    assert_eq!(first("warsaw").as_deref(), Some("Europe/Warsaw"));
    assert_eq!(first("kathmandu").as_deref(), Some("Asia/Kathmandu"));
}
