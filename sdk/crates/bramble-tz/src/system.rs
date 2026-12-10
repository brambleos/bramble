use std::fs;
use std::string::String;

use crate::{LOCALTIME, Source, Tz, ZONEINFO, classify, name_in, valid_name};

pub fn load(spec: &str) -> Option<Tz> {
    match classify(spec) {
        Source::Rule(tz) => Some(tz),
        Source::Path(path) => fs::read(path).ok().and_then(|d| Tz::parse(&d)),
        Source::Name(name) if valid_name(name) => fs::read(std::format!("{ZONEINFO}/{name}")).ok().and_then(|d| Tz::parse(&d)),
        Source::Name(_) => None,
    }
}

pub struct Cache {
    link: Option<String>,
    name: String,
    tz: Tz,
}

impl Default for Cache {
    fn default() -> Self {
        Self::new()
    }
}

impl Cache {
    pub fn new() -> Cache {
        let mut c = Cache { link: Some(String::new()), name: String::from("UTC"), tz: Tz::utc() };
        c.refresh();
        c
    }

    pub fn refresh(&mut self) -> bool {
        let link = fs::read_link(LOCALTIME).ok().map(|p| p.to_string_lossy().into_owned());
        if link == self.link {
            return false;
        }
        let read = fs::read(LOCALTIME).ok().and_then(|d| Tz::parse(&d));
        let (name, tz) = match read {
            Some(tz) => (link.as_deref().and_then(name_in).unwrap_or("localtime").into(), tz),
            None => match std::env::var("TZ").ok().and_then(|v| load(&v).map(|tz| (v, tz))) {
                Some((v, tz)) => (v, tz),
                None => (String::from("UTC"), Tz::utc()),
            },
        };
        let changed = name != self.name || tz != self.tz;
        self.link = link;
        self.name = name;
        self.tz = tz;
        changed
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn tz(&self) -> &Tz {
        &self.tz
    }
}
