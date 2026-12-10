#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub text: String,
    pub colour: String,
    pub shown: bool,
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Doc {
    pub entries: Vec<Entry>,
    pub x: Option<(f64, f64)>,
    pub y: Option<(f64, f64)>,
    pub params: [f64; 3],
    pub grid: bool,
}

impl Default for Doc {
    fn default() -> Self {
        Doc { entries: Vec::new(), x: None, y: None, params: [1.0, 1.0, 1.0], grid: true }
    }
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect()
}

pub fn to_text(d: &Doc) -> String {
    let mut s = String::from("# Grapher document\n");
    if let (Some(x), Some(y)) = (d.x, d.y) {
        s += &format!("x = {} to {}\n", x.0, x.1);
        s += &format!("y = {} to {}\n", y.0, y.1);
    }
    for (n, v) in ["a", "b", "c"].iter().zip(d.params) {
        s += &format!("{n} = {v}\n");
    }
    s += &format!("grid = {}\n", if d.grid { "on" } else { "off" });
    for e in &d.entries {
        s += "\n[equation]\n";
        s += &format!("text = {}\n", clean(&e.text));
        s += &format!("colour = {}\n", clean(&e.colour));
        s += &format!("shown = {}\n", if e.shown { "yes" } else { "no" });
        if !e.from.trim().is_empty() || !e.to.trim().is_empty() {
            s += &format!("from = {}\n", clean(&e.from));
            s += &format!("to = {}\n", clean(&e.to));
        }
    }
    s
}

fn range(v: &str) -> Option<(f64, f64)> {
    let (a, b) = v.split_once(" to ")?;
    let (a, b) = (a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?);
    (a.is_finite() && b.is_finite() && b > a).then_some((a, b))
}

pub fn from_text(text: &str) -> Result<Doc, String> {
    let mut d = Doc::default();
    let mut cur: Option<Entry> = None;
    let mut seen = false;
    for (n, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.eq_ignore_ascii_case("[equation]") {
            if let Some(e) = cur.take() {
                d.entries.push(e);
            }
            cur = Some(Entry { text: String::new(), colour: String::new(), shown: true, from: String::new(), to: String::new() });
            seen = true;
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(format!("Line {} is not “name = value”", n + 1));
        };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match (&mut cur, k.as_str()) {
            (Some(e), "text") => e.text = v.to_string(),
            (Some(e), "colour" | "color") => e.colour = v.to_string(),
            (Some(e), "shown") => e.shown = !matches!(v.to_ascii_lowercase().as_str(), "no" | "off" | "false" | "0"),
            (Some(e), "from") => e.from = v.to_string(),
            (Some(e), "to") => e.to = v.to_string(),
            (None, "x") => d.x = range(v),
            (None, "y") => d.y = range(v),
            (None, "grid") => d.grid = !matches!(v.to_ascii_lowercase().as_str(), "no" | "off" | "false" | "0"),
            (None, p @ ("a" | "b" | "c")) => {
                if let Ok(x) = v.parse::<f64>()
                    && x.is_finite()
                {
                    d.params[(p.as_bytes()[0] - b'a') as usize] = x;
                }
            }
            _ => {}
        }
        seen = true;
    }
    if let Some(e) = cur.take() {
        d.entries.push(e);
    }
    if !seen {
        return Err(String::from("This is not a Grapher document"));
    }
    Ok(d)
}
