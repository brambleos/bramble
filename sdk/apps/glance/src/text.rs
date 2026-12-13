use bramble_draw::date::{self, DAY_NAMES, MONTH_NAMES};
use bramble_draw::{Face, Surface, font};
use glance_data::{Condition, Config, Units};

pub fn deg(v: f32) -> String {
    let n = v.round() as i32;
    if n < 0 { format!("\u{2212}{}°", -n) } else { format!("{n}°") }
}

pub fn us(c: &Config) -> bool {
    matches!(c.units, Units::Us)
}

pub fn speed_unit(c: &Config) -> &'static str {
    match c.units {
        Units::Metric => "km/h",
        _ => "mph",
    }
}

pub fn compass(deg: u16) -> &'static str {
    ["N", "NE", "E", "SE", "S", "SW", "W", "NW"][((deg as u32 * 2 + 45) / 90 % 8) as usize]
}

pub fn condition(c: &Condition) -> &'static str {
    match c {
        Condition::Clear => "Clear",
        Condition::MostlyClear => "Mostly clear",
        Condition::PartlyCloudy => "Partly cloudy",
        Condition::Overcast => "Cloudy",
        Condition::Fog => "Fog",
        Condition::Drizzle => "Drizzle",
        Condition::Rain => "Rain",
        Condition::HeavyRain => "Heavy rain",
        Condition::FreezingRain => "Freezing rain",
        Condition::Sleet => "Sleet",
        Condition::Snow => "Snow",
        Condition::HeavySnow => "Heavy snow",
        Condition::Showers => "Showers",
        Condition::SnowShowers => "Snow showers",
        Condition::Thunder => "Thunderstorms",
        Condition::ThunderHail => "Thunderstorms and hail",
    }
}

pub fn civil(local: i64) -> date::Civil {
    date::civil(local.max(0) as u64)
}

pub fn clock(local: i64, h24: bool) -> (String, Option<&'static str>) {
    let c = civil(local);
    if h24 {
        (format!("{:02}:{:02}", c.hour, c.minute), None)
    } else {
        let h = match c.hour % 12 {
            0 => 12,
            h => h,
        };
        (format!("{h}:{:02}", c.minute), Some(if c.hour < 12 { "am" } else { "pm" }))
    }
}

pub fn short_time(local: i64, h24: bool) -> String {
    let (t, suffix) = clock(local, h24);
    match suffix {
        Some(s) => format!("{t} {s}"),
        None => t,
    }
}

pub fn hour_label(local: i64, h24: bool) -> String {
    let c = civil(local);
    if h24 {
        format!("{:02}:00", c.hour)
    } else {
        let h = match c.hour % 12 {
            0 => 12,
            h => h,
        };
        format!("{h} {}", if c.hour < 12 { "am" } else { "pm" })
    }
}

pub fn long_date(local: i64, us: bool) -> String {
    let c = civil(local);
    let day = DAY_NAMES[c.weekday];
    let month = MONTH_NAMES[(c.month - 1) as usize];
    if us { format!("{day}, {month} {}", c.day) } else { format!("{day} {} {month}", c.day) }
}

pub fn weekday_of(date: (i32, u8, u8)) -> usize {
    date::days_from_civil(date.0 as i64, date.1 as u32, date.2 as u32).rem_euclid(7) as usize
}

pub fn day_number(local: i64) -> i64 {
    local.div_euclid(86_400)
}

pub fn duration(secs: i64) -> String {
    let m = secs.abs() / 60;
    if m < 60 { format!("{m} min") } else { format!("{} h {} min", m / 60, m % 60) }
}

pub fn ago(secs: i64) -> String {
    let m = secs.max(0) / 60;
    match m {
        0 => String::from("just now"),
        1..=59 => format!("{m} min ago"),
        60..=1439 => {
            let h = m / 60;
            format!("{h} hour{} ago", if h == 1 { "" } else { "s" })
        }
        _ => {
            let d = m / 1440;
            format!("{d} day{} ago", if d == 1 { "" } else { "s" })
        }
    }
}

pub fn draw(s: &mut Surface, x: i32, base: i32, face: Face, size: f32, text: &str, color: u32) -> i32 {
    let clip = s.bounds();
    font::draw(s, x as f32, base, face, size, text, color, clip) as i32
}

pub fn width(face: Face, size: f32, text: &str) -> i32 {
    font::measure(face, size, text)
}

pub fn right(s: &mut Surface, x: i32, base: i32, face: Face, size: f32, text: &str, color: u32) -> i32 {
    let w = width(face, size, text);
    draw(s, x - w, base, face, size, text, color);
    x - w
}

pub fn center(s: &mut Surface, cx: i32, base: i32, face: Face, size: f32, text: &str, color: u32) {
    let w = width(face, size, text);
    draw(s, cx - w / 2, base, face, size, text, color);
}

pub fn fit(face: Face, size: f32, text: &str, w: i32) -> String {
    bramble_draw::ui::ellipsize(face, size, text, w)
}

pub fn cap(size: f32) -> i32 {
    (size * 0.727 + 0.5) as i32
}

pub fn digit_width(face: Face, size: f32) -> i32 {
    (0..10).map(|d: u32| font::measure(face, size, &d.to_string())).max().unwrap_or(0)
}

pub fn time_width(face: Face, size: f32, text: &str) -> i32 {
    let dw = digit_width(face, size);
    text.chars().map(|c| if c.is_ascii_digit() { dw } else { colon_width(face, size) }).sum()
}

fn colon_width(face: Face, size: f32) -> i32 {
    (font::measure(face, size, ":") as f32 * 0.9) as i32
}

pub fn draw_time(s: &mut Surface, x: i32, base: i32, face: Face, size: f32, text: &str, color: u32) -> i32 {
    let dw = digit_width(face, size);
    let lift = (size * 0.085) as i32;
    let mut pen = x;
    let clip = s.bounds();
    for c in text.chars() {
        let cs = c.to_string();
        let w = font::measure(face, size, &cs);
        if c.is_ascii_digit() {
            font::draw(s, (pen + (dw - w) / 2) as f32, base, face, size, &cs, color, clip);
            pen += dw;
        } else {
            let cw = colon_width(face, size);
            font::draw(s, (pen + (cw - w) / 2) as f32, base - lift, face, size, &cs, color, clip);
            pen += cw;
        }
    }
    pen
}
