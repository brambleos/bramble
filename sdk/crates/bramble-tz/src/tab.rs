#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub countries: &'a str,
    pub id: &'a str,
    pub comment: &'a str,
}

fn rows(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.is_empty() && !l.starts_with('#'))
}

pub fn zones(text: &str) -> impl Iterator<Item = Entry<'_>> {
    rows(text).filter_map(|l| {
        let mut f = l.split('\t');
        let countries = f.next()?;
        f.next()?;
        let id = f.next().filter(|id| crate::valid_name(id))?;
        Some(Entry { countries, id, comment: f.next().unwrap_or("") })
    })
}

pub fn countries(text: &str) -> impl Iterator<Item = (&str, &str)> {
    rows(text).filter_map(|l| l.split_once('\t'))
}
