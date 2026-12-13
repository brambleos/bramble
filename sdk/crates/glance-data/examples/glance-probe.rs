use std::time::{Duration, Instant};

use glance_data::{Config, Feed, Place, Units, search_places};

fn main() {
    let refresh = std::env::args().any(|a| a == "--refresh");
    let query = std::env::args().skip(1).find(|a| a != "--refresh");
    let place = match query.as_deref() {
        Some(q) => match search_places(q) {
            Ok(found) => {
                println!("glance-probe: {} places for {q:?}, first {:?}", found.len(), found.first().map(|p| (&p.name, &p.region, &p.country_code)));
                found.into_iter().next()
            }
            Err(e) => {
                println!("glance-probe: place search failed: {e}");
                None
            }
        },
        None => None,
    };
    let place =
        place.unwrap_or(Place { name: String::from("London"), region: String::from("England"), country_code: String::from("GB"), lat: 51.5072, lon: -0.1276, timezone: String::from("Europe/London") });
    let started = Instant::now();
    let feed = Feed::start(Config { place: Some(place), units: Units::Uk, ..Config::default() });
    let mut seen = feed.generation();
    if refresh {
        std::thread::sleep(Duration::from_millis(1500));
        seen = feed.generation();
        feed.refresh();
        println!("glance-probe: refresh asked, busy {}", feed.busy());
    }
    while started.elapsed() < Duration::from_secs(45) {
        std::thread::sleep(Duration::from_millis(250));
        let g = feed.generation();
        if g == seen {
            continue;
        }
        seen = g;
        let s = feed.latest();
        if s.now.is_some() && s.air.is_some() && s.holiday.is_some() && !feed.busy() {
            break;
        }
        if s.error.is_some() && !feed.busy() {
            break;
        }
    }
    println!("glance-probe: after {} ms, generation {}, busy {}", started.elapsed().as_millis(), feed.generation(), feed.busy());
    println!("{:#?}", feed.latest());
    let s = feed.latest();
    println!("glance-probe: {}, stale {}, error {:?}", if s.now.is_some() && s.error.is_none() { "fetch ok" } else { "fetch failed" }, s.stale, s.error);
}
