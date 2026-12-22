mod names;
mod ttf;

use std::collections::BTreeMap;
use std::fs;
use std::rc::Rc;

use bramble_draw::metrics::M;
use bramble_draw::{Face, Mask, Rect, Surface, art, fill_polygon, font, rgb, theme, ui, with_alpha};
use bramble_gui::font::Face as Typeface;
use bramble_gui::sys::monotonic_us;
use bramble_gui::window::{CMD, Event, Key, Menu, MenuItem, Window, clipboard, set_clipboard};

const SYSTEM_FONTS: &str = "/System/Library/Fonts";
const UI_FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];
const TOOLBAR: f32 = 52.0;
const SIDEBAR: f32 = 196.0;
const DETAIL: f32 = 264.0;
const RECENTS: f32 = 56.0;
const HEADER: f32 = 50.0;
const ZOOMS: [(f32, f32); 4] = [(42.0, 22.0), (54.0, 30.0), (68.0, 40.0), (88.0, 54.0)];
const SIZES: [f32; 16] = [9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 16.0, 18.0, 20.0, 24.0, 28.0, 32.0, 36.0, 48.0, 64.0, 72.0];
const MAX_RECENTS: usize = 24;
const INK_BUDGET: usize = 20 << 20;
const COPIED_US: u64 = 1_400_000;
const SAMPLE: &str = "The quick brown fox jumps over the lazy dog. Pack my box with five dozen liquor jugs! 0123456789 (&@$%?)";
const MENU_CLEAR: u32 = 1;
const MENU_CODE: u32 = 2;
const MENU_RELOAD: u32 = 3;
const WHITE: u32 = rgb(255, 255, 255);

struct Cat {
    title: &'static str,
    ranges: &'static [(u32, u32)],
}

const CATS: [Cat; 11] = [
    Cat { title: "All Characters", ranges: &[] },
    Cat { title: "Arrows", ranges: &[(0x2190, 0x21FF), (0x2794, 0x2794), (0x2798, 0x27AF), (0x27B1, 0x27BE), (0x27F0, 0x27FF), (0x2900, 0x297F), (0x2B00, 0x2B11), (0x2B60, 0x2BB8), (0x1F800, 0x1F8FF)] },
    Cat {
        title: "Bullets/Stars",
        ranges: &[(0x2022, 0x2023), (0x2043, 0x2043), (0x204C, 0x204D), (0x2219, 0x2219), (0x25A0, 0x25FF), (0x2605, 0x2606), (0x2713, 0x2718), (0x2726, 0x274B), (0x2B1B, 0x2B2F), (0x2B50, 0x2B59)],
    },
    Cat {
        title: "Currency",
        ranges: &[(0x24, 0x24), (0xA2, 0xA5), (0x58F, 0x58F), (0x60B, 0x60B), (0x9F2, 0x9F3), (0xE3F, 0xE3F), (0x17DB, 0x17DB), (0x20A0, 0x20CF), (0xFDFC, 0xFDFC), (0xFE69, 0xFE69), (0xFF04, 0xFF04), (0xFFE0, 0xFFE1), (0xFFE5, 0xFFE6)],
    },
    Cat {
        title: "Latin",
        ranges: &[(0x30, 0x39), (0x41, 0x5A), (0x61, 0x7A), (0xAA, 0xAA), (0xBA, 0xBA), (0xC0, 0xD6), (0xD8, 0xF6), (0xF8, 0x24F), (0x1E00, 0x1EFF), (0x2C60, 0x2C7F), (0xA720, 0xA7FF), (0xFB00, 0xFB06)],
    },
    Cat { title: "Greek", ranges: &[(0x370, 0x3FF), (0x1F00, 0x1FFF)] },
    Cat { title: "Cyrillic", ranges: &[(0x400, 0x52F), (0x1C80, 0x1C8F), (0x2DE0, 0x2DFF), (0xA640, 0xA69F)] },
    Cat {
        title: "Math",
        ranges: &[
            (0x2B, 0x2B),
            (0x3C, 0x3E),
            (0xAC, 0xAC),
            (0xB0, 0xB3),
            (0xB5, 0xB5),
            (0xB9, 0xB9),
            (0xBC, 0xBE),
            (0xD7, 0xD7),
            (0xF7, 0xF7),
            (0x2032, 0x2037),
            (0x2044, 0x2044),
            (0x2070, 0x209F),
            (0x2102, 0x2102),
            (0x2107, 0x2107),
            (0x210A, 0x2113),
            (0x2115, 0x2115),
            (0x2118, 0x211D),
            (0x2124, 0x2124),
            (0x2128, 0x2128),
            (0x212C, 0x212D),
            (0x212F, 0x2131),
            (0x2133, 0x2138),
            (0x2150, 0x218F),
            (0x2200, 0x22FF),
            (0x2308, 0x230B),
            (0x2320, 0x2321),
            (0x239B, 0x23B3),
            (0x27C0, 0x27EF),
            (0x2980, 0x2AFF),
            (0x1D400, 0x1D7FF),
        ],
    },
    Cat {
        title: "Punctuation",
        ranges: &[
            (0x21, 0x23),
            (0x25, 0x2A),
            (0x2C, 0x2F),
            (0x3A, 0x3B),
            (0x3F, 0x40),
            (0x5B, 0x60),
            (0x7B, 0x7E),
            (0xA1, 0xA1),
            (0xA6, 0xA9),
            (0xAB, 0xAB),
            (0xAE, 0xAF),
            (0xB4, 0xB4),
            (0xB6, 0xB8),
            (0xBB, 0xBB),
            (0xBF, 0xBF),
            (0x2010, 0x2027),
            (0x2030, 0x205E),
            (0x2E00, 0x2E7F),
            (0x3001, 0x303F),
        ],
    },
    Cat { title: "Box Drawing", ranges: &[(0x2500, 0x259F)] },
    Cat {
        title: "Emoji",
        ranges: &[
            (0x231A, 0x231B),
            (0x23E9, 0x23FA),
            (0x2600, 0x26FF),
            (0x2705, 0x2705),
            (0x270A, 0x270D),
            (0x2728, 0x2728),
            (0x274C, 0x274C),
            (0x274E, 0x274E),
            (0x2753, 0x2757),
            (0x2763, 0x2764),
            (0x2795, 0x2797),
            (0x27B0, 0x27B0),
            (0x27BF, 0x27BF),
            (0x1F000, 0x1F02F),
            (0x1F0A0, 0x1F0FF),
            (0x1F170, 0x1F251),
            (0x1F300, 0x1F64F),
            (0x1F680, 0x1F6FF),
            (0x1F900, 0x1F9FF),
            (0x1FA70, 0x1FAFF),
        ],
    },
];
const EMOJI: usize = 10;
const COLLECTIONS: [(&str, &str); 3] = [("All Fonts", "All Fonts"), ("System", "System Fonts"), ("User", "User Fonts")];

fn invisible(cp: u32) -> bool {
    matches!(cp, 0..=0x20 | 0x7F..=0xA0 | 0xAD | 0x34F | 0x115F | 0x1160 | 0x17B4 | 0x17B5 | 0x180B..=0x180E | 0x2000..=0x200F | 0x2028..=0x202F | 0x205F..=0x206F | 0x3000 | 0x3164 | 0xFE00..=0xFE0F | 0xFEFF | 0xFFA0 | 0xFFF0..=0xFFFB | 0xE0000..=0xE0FFF)
}

struct FontFile {
    file: String,
    family: String,
    style: String,
    weight: u16,
    user: bool,
    bytes: u64,
    chars: Vec<u32>,
    face: Typeface,
}

impl FontFile {
    fn has(&self, cp: u32) -> bool {
        self.chars.binary_search(&cp).is_ok()
    }

    fn label(&self) -> String {
        if self.family.is_empty() { self.file.clone() } else { format!("{} {}", self.family, self.style) }
    }

    fn bold(&self) -> bool {
        self.weight >= 550 || self.style.contains("Bold")
    }
}

struct Ch {
    cp: u32,
    font: usize,
    count: usize,
    name: String,
    key: String,
    cats: u16,
}

struct Ink {
    left: i32,
    top: i32,
    adv: i32,
    mask: Mask,
}

#[derive(Default)]
struct Inks {
    map: BTreeMap<(usize, u32, String), Rc<Ink>>,
    bytes: usize,
}

impl Inks {
    fn get(&mut self, fonts: &mut [FontFile], f: usize, size: f32, text: &str) -> Rc<Ink> {
        let key = (f, (size * 4.0).round() as u32, text.to_string());
        if let Some(i) = self.map.get(&key) {
            return i.clone();
        }
        let ink = Rc::new(render(&mut fonts[f].face, size, text));
        let cost = ink.mask.a.len() + 96 + text.len();
        if self.bytes + cost > INK_BUDGET {
            self.map.clear();
            self.bytes = 0;
        }
        self.bytes += cost;
        self.map.insert(key, ink.clone());
        ink
    }
}

fn render(face: &mut Typeface, size: f32, text: &str) -> Ink {
    let (asc, desc) = face.metrics(size);
    let width = face.measure(size, text);
    let pad = (size * 0.5).ceil() as i32 + 3;
    let (w, h) = ((width + 2 * pad).max(1), (asc + desc + 2 * pad).max(1));
    let mut px = vec![0xFFFF_FFFFu32; (w * h) as usize];
    let base = pad + asc;
    face.draw(&mut px, w, h, pad as f32, base, size, text, 0xFF00_0000);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, -1, -1);
    for y in 0..h {
        for x in 0..w {
            if px[(y * w + x) as usize] & 0xFF != 0xFF {
                x0 = x0.min(x);
                x1 = x1.max(x);
                y0 = y0.min(y);
                y1 = y1.max(y);
            }
        }
    }
    if x1 < 0 {
        return Ink { left: 0, top: 0, adv: width, mask: Mask::new(1, 1) };
    }
    let (mw, mh) = (x1 - x0 + 1, y1 - y0 + 1);
    let mut mask = Mask::new(mw, mh);
    for y in 0..mh {
        for x in 0..mw {
            mask.a[(y * mw + x) as usize] = 255 - (px[((y + y0) * w + x + x0) as usize] & 0xFF) as u8;
        }
    }
    Ink { left: x0 - pad, top: y0 - base, adv: width, mask }
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| String::from("/"))
}

fn user_fonts() -> String {
    format!("{}/Library/Fonts", home().trim_end_matches('/'))
}

fn font_files(dir: &str) -> Vec<(String, u64)> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(String, u64)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let lower = name.to_ascii_lowercase();
            let ok = !name.starts_with('.') && (lower.ends_with(".ttf") || lower.ends_with(".otf"));
            ok.then(|| (name, e.metadata().map_or(0, |m| m.len())))
        })
        .collect();
    out.sort();
    out
}

fn signature() -> String {
    let mut s = String::new();
    for dir in [SYSTEM_FONTS.to_string(), user_fonts()] {
        for (n, b) in font_files(&dir) {
            s.push_str(&format!("{dir}/{n}:{b};"));
        }
    }
    s
}

fn load_fonts() -> Vec<FontFile> {
    let mut out = Vec::new();
    for (dir, user) in [(SYSTEM_FONTS.to_string(), false), (user_fonts(), true)] {
        for (name, bytes) in font_files(&dir) {
            if bytes > 32 << 20 {
                continue;
            }
            let Ok(data) = fs::read(format!("{dir}/{name}")) else { continue };
            let data: &'static [u8] = Box::leak(data.into_boxed_slice());
            let Some(info) = ttf::inspect(data) else { continue };
            let Some(face) = Typeface::new(data) else { continue };
            out.push(FontFile { file: name, family: info.family, style: info.style, weight: info.weight, user, bytes: data.len() as u64, chars: info.chars, face });
        }
    }
    out.sort_by_key(|f| (f.user, f.family.to_lowercase(), f.weight, f.file.to_lowercase()));
    out
}

fn build_chars(fonts: &[FontFile]) -> Vec<Ch> {
    let mut order: Vec<usize> = (0..fonts.len()).collect();
    order.sort_by_key(|&i| {
        let f = &fonts[i];
        let lower = f.file.to_ascii_lowercase();
        let pin = match lower.as_str() {
            "ui-regular.ttf" => 0,
            "mono-regular.ttf" => 1,
            _ => 2,
        };
        (pin, f.bold(), f.user, lower)
    });
    let mut seen: BTreeMap<u32, (usize, usize)> = BTreeMap::new();
    for &i in &order {
        for &cp in &fonts[i].chars {
            if !invisible(cp) {
                seen.entry(cp).or_insert((i, 0)).1 += 1;
            }
        }
    }
    seen.into_iter()
        .map(|(cp, (font, count))| {
            let name = names::name(cp).unwrap_or_default();
            let mut key = name.to_lowercase();
            let alias = names::aliases(cp);
            if !alias.is_empty() {
                key.push(' ');
                key.push_str(alias);
            }
            if name.is_empty() {
                key = names::block(cp).to_lowercase();
            }
            let mut cats = 1u16;
            for (i, c) in CATS.iter().enumerate().skip(1) {
                if c.ranges.iter().any(|&(a, b)| cp >= a && cp <= b) {
                    cats |= 1 << i;
                }
            }
            Ch { cp, font, count, name, key, cats }
        })
        .collect()
}

fn load_ui_fonts() -> bool {
    let mut sources: Vec<&'static [u8]> = Vec::new();
    for name in UI_FONTS {
        match fs::read(format!("{SYSTEM_FONTS}/{name}")) {
            Ok(b) => sources.push(Box::leak(b.into_boxed_slice())),
            Err(_) => return false,
        }
    }
    font::install(&sources);
    true
}

fn utf8(cp: u32) -> String {
    let Some(c) = char::from_u32(cp) else { return String::new() };
    let mut buf = [0u8; 4];
    c.encode_utf8(&mut buf).bytes().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

fn human(bytes: u64) -> String {
    if bytes < 1000 { format!("{bytes} bytes") } else if bytes < 1_000_000 { format!("{:.1} KB", bytes as f32 / 1000.0) } else { format!("{:.1} MB", bytes as f32 / 1_000_000.0) }
}

fn baseline(face: Face, size: f32, y: i32, h: i32) -> i32 {
    let (a, d) = font::metrics(face, size);
    y + (h + a - d) / 2
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Chars = 0,
    Fonts = 1,
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Tab(Mode),
    Search,
    Clear,
    Cat(usize),
    Coll(usize),
    Cell(u32),
    Recent(u32),
    Copy,
    Slider,
    Face(usize),
    ShowChars(usize),
    ClearFilter,
}

#[derive(Clone, Copy)]
enum Icon {
    Cat(usize),
    AllFonts,
    System,
    User,
}

fn draw_icon(s: &mut Surface, m: &M, icon: Icon, cx: f32, cy: f32, color: u32, bg: u32) {
    let k = m.f(7.0);
    let lw = m.f(1.7);
    let clip = s.bounds();
    let letters = |s: &mut Surface, text: &str, size: f32| {
        let w = font::measure(Face::Bold, size, text);
        let (a, d) = font::metrics(Face::Bold, size);
        font::draw(s, cx - w as f32 / 2.0, (cy + (a - d) as f32 / 2.0).round() as i32, Face::Bold, size, text, color, clip);
    };
    match icon {
        Icon::Cat(0) => {
            let q = m.p(5.5);
            let g = m.p(2.0);
            let (x0, y0) = (cx.round() as i32 - q - g / 2, cy.round() as i32 - q - g / 2);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                s.rounded(Rect::new(x0 + dx * (q + g), y0 + dy * (q + g), q, q), m.f(1.6), color);
            }
        }
        Icon::Cat(1) => {
            s.line(cx - k, cy, cx + k * 0.9, cy, lw, color);
            s.line(cx + k * 0.95, cy, cx + k * 0.25, cy - k * 0.68, lw, color);
            s.line(cx + k * 0.95, cy, cx + k * 0.25, cy + k * 0.68, lw, color);
        }
        Icon::Cat(2) => {
            let mut pts = Vec::with_capacity(10);
            for i in 0..10 {
                let a = -bramble_draw::PI / 2.0 + i as f32 * bramble_draw::PI / 5.0;
                let r = if i % 2 == 0 { k * 1.12 } else { k * 0.48 };
                pts.push((cx + r * bramble_draw::cos(a), cy + m.f(0.6) + r * bramble_draw::sin(a)));
            }
            fill_polygon(s, &pts, color, clip);
        }
        Icon::Cat(3) => letters(s, "$", m.f(14.0)),
        Icon::Cat(4) => letters(s, "A", m.f(14.0)),
        Icon::Cat(5) => {
            s.line(cx - k * 0.55, cy - k, cx + k * 0.6, cy + k, lw, color);
            s.line(cx + k * 0.02, cy - k * 0.02, cx - k * 0.62, cy + k, lw, color);
        }
        Icon::Cat(6) => {
            s.line(cx, cy - k, cx, cy + k, lw, color);
            for sx in [-1.0f32, 1.0] {
                s.line(cx + sx * k * 0.18, cy, cx + sx * k * 0.95, cy - k, lw, color);
                s.line(cx + sx * k * 0.18, cy, cx + sx * k * 0.95, cy + k, lw, color);
            }
        }
        Icon::Cat(7) => {
            s.line(cx - k, cy - k * 0.6, cx + k, cy - k * 0.6, lw, color);
            s.line(cx - k * 0.42, cy - k * 0.6, cx - k * 0.55, cy + k, lw, color);
            s.line(cx + k * 0.42, cy - k * 0.6, cx + k * 0.42, cy + k * 0.8, lw, color);
            s.line(cx + k * 0.42, cy + k * 0.8, cx + k * 0.75, cy + k, lw, color);
        }
        Icon::Cat(8) => letters(s, "¶", m.f(14.0)),
        Icon::Cat(9) => {
            let r = Rect::new((cx - k).round() as i32, (cy - k).round() as i32, (2.0 * k).round() as i32, (2.0 * k).round() as i32);
            s.rounded_border(r, m.f(1.5), lw, color);
            s.line(cx, cy - k, cx, cy + k, lw, color);
            s.line(cx - k, cy, cx + k, cy, lw, color);
        }
        Icon::Cat(_) => {
            s.circle(cx, cy, k * 1.05, color);
            s.circle(cx, cy, k * 1.05 - lw, bg);
            s.circle(cx - k * 0.38, cy - k * 0.25, m.f(1.2), color);
            s.circle(cx + k * 0.38, cy - k * 0.25, m.f(1.2), color);
            let mut prev = (cx - k * 0.5, cy + k * 0.2);
            for i in 1..=6 {
                let a = bramble_draw::PI * (1.0 - i as f32 / 6.0);
                let p = (cx + k * 0.5 * bramble_draw::cos(a), cy + k * 0.2 + k * 0.4 * bramble_draw::sin(a));
                s.line(prev.0, prev.1, p.0, p.1, m.f(1.3), color);
                prev = p;
            }
        }
        Icon::AllFonts => letters(s, "Aa", m.f(12.0)),
        Icon::System => {
            let r = Rect::new((cx - k).round() as i32, (cy - k * 0.85).round() as i32, (2.0 * k).round() as i32, (k * 1.35).round() as i32);
            s.rounded_border(r, m.f(2.0), lw, color);
            s.line(cx, cy + k * 0.5, cx, cy + k * 0.85, lw, color);
            s.line(cx - k * 0.55, cy + k * 0.95, cx + k * 0.55, cy + k * 0.95, lw, color);
        }
        Icon::User => art::glyph(s, art::Glyph::Person, cx, cy, m.f(15.0), color, bg),
    }
}

struct App {
    fonts: Vec<FontFile>,
    chars: Vec<Ch>,
    counts: [usize; CATS.len()],
    mode: Mode,
    cat: usize,
    coll: usize,
    query: String,
    searching: bool,
    filter: Option<usize>,
    shown: Vec<usize>,
    sel: Option<u32>,
    hover: Option<u32>,
    scroll: i32,
    font_scroll: i32,
    zoom: usize,
    size: usize,
    recents: Vec<u32>,
    copied: Option<u64>,
    dragging: bool,
    active: bool,
    face_sel: Option<usize>,
    inks: Inks,
    hits: Vec<(Rect, Hit)>,
    cols: usize,
    cell: i32,
    grid: Rect,
    list: Rect,
    track: Rect,
    content_h: i32,
    font_content_h: i32,
    signature: String,
    logged: String,
}

impl App {
    fn new() -> Self {
        let mut app = App {
            fonts: Vec::new(),
            chars: Vec::new(),
            counts: [0; CATS.len()],
            mode: Mode::Chars,
            cat: 0,
            coll: 0,
            query: String::new(),
            searching: false,
            filter: None,
            shown: Vec::new(),
            sel: None,
            hover: None,
            scroll: 0,
            font_scroll: 0,
            zoom: 1,
            size: 7,
            recents: Vec::new(),
            copied: None,
            dragging: false,
            active: true,
            face_sel: None,
            inks: Inks::default(),
            hits: Vec::new(),
            cols: 1,
            cell: 1,
            grid: Rect::new(0, 0, 1, 1),
            list: Rect::new(0, 0, 1, 1),
            track: Rect::new(0, 0, 1, 1),
            content_h: 0,
            font_content_h: 0,
            signature: String::new(),
            logged: String::new(),
        };
        app.read_desktop();
        app.load_prefs();
        app.reload();
        app
    }

    fn reload(&mut self) {
        let keep = self.filter.map(|f| self.fonts[f].file.clone());
        self.signature = signature();
        self.fonts = load_fonts();
        self.chars = build_chars(&self.fonts);
        self.inks = Inks::default();
        self.filter = keep.and_then(|k| self.fonts.iter().position(|f| f.file == k));
        self.face_sel = None;
        self.counts = [0; CATS.len()];
        for c in &self.chars {
            for (i, n) in self.counts.iter_mut().enumerate() {
                if c.cats & (1 << i) != 0 {
                    *n += 1;
                }
            }
        }
        if self.cat == EMOJI && self.counts[EMOJI] == 0 {
            self.cat = 0;
        }
        self.refresh();
        self.select_first();
    }

    fn read_desktop(&mut self) -> bool {
        let Ok(text) = fs::read_to_string("/proc/bramble/desktop") else { return false };
        let mut changed = false;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "dark" => changed |= theme::set_dark(v == "1"),
                "style" => changed |= theme::set_style(theme::Style::of((v.trim() == "1") as u8)),
                "accent" => {
                    let c = u32::from_str_radix(v, 16).unwrap_or(0x7AFF) | 0xFF00_0000;
                    changed |= theme::accent() != c;
                    theme::set_accent(c);
                }
                _ => {}
            }
        }
        changed
    }

    fn prefs_path() -> String {
        format!("{}/Library/Preferences/Characters.conf", home().trim_end_matches('/'))
    }

    fn load_prefs(&mut self) {
        let Ok(text) = fs::read_to_string(Self::prefs_path()) else { return };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "recents" => self.recents = v.split_whitespace().filter_map(|h| u32::from_str_radix(h, 16).ok()).take(MAX_RECENTS).collect(),
                "category" => self.cat = CATS.iter().position(|c| c.title == v).unwrap_or(0),
                "zoom" => self.zoom = v.parse::<usize>().unwrap_or(1).min(ZOOMS.len() - 1),
                "size" => self.size = SIZES.iter().position(|&s| s.to_string() == v).unwrap_or(7),
                "mode" => self.mode = if v == "fonts" { Mode::Fonts } else { Mode::Chars },
                _ => {}
            }
        }
    }

    fn save_prefs(&self) {
        let path = Self::prefs_path();
        if let Some(dir) = std::path::Path::new(&path).parent() {
            let _ = fs::create_dir_all(dir);
        }
        let recents: Vec<String> = self.recents.iter().map(|c| format!("{c:04X}")).collect();
        let text = format!(
            "recents = {}\ncategory = {}\nzoom = {}\nsize = {}\nmode = {}\n",
            recents.join(" "),
            CATS[self.cat].title,
            self.zoom,
            SIZES[self.size],
            if self.mode == Mode::Fonts { "fonts" } else { "characters" }
        );
        let _ = fs::write(path, text);
    }

    fn index(&self, cp: u32) -> Option<usize> {
        self.chars.binary_search_by_key(&cp, |c| c.cp).ok()
    }

    fn refresh(&mut self) {
        let q = self.query.trim().to_string();
        let mut v: Vec<usize> = if q.is_empty() || self.mode == Mode::Fonts {
            (0..self.chars.len()).filter(|&i| self.chars[i].cats & (1 << self.cat) != 0).collect()
        } else {
            self.search(&q)
        };
        if let Some(f) = self.filter {
            v.retain(|&i| self.fonts[f].has(self.chars[i].cp));
        }
        self.shown = v;
    }

    fn search(&self, q: &str) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        let qchars: Vec<char> = q.chars().collect();
        if qchars.len() == 1 {
            let c = qchars[0];
            out.extend(self.index(c as u32));
            if c.is_alphabetic() {
                let pat = format!(" LETTER {}", c.to_uppercase().collect::<String>());
                for (i, ch) in self.chars.iter().enumerate() {
                    if out.contains(&i) {
                        continue;
                    }
                    if let Some(p) = ch.name.find(&pat) {
                        let rest = &ch.name[p + pat.len()..];
                        if rest.is_empty() || rest.starts_with(" WITH") {
                            out.push(i);
                        }
                    }
                }
            }
            return out;
        }
        let lower = q.to_lowercase();
        let prefixed = ["u+", "0x", "\\u", "&#x"].iter().find_map(|p| lower.strip_prefix(p));
        let digits = prefixed.unwrap_or(&lower).trim_end_matches(';');
        if !digits.is_empty() && digits.len() <= 6 && digits.chars().all(|c| c.is_ascii_hexdigit()) {
            if let Ok(cp) = u32::from_str_radix(digits, 16) {
                out.extend(self.index(cp));
            }
            if prefixed.is_some() {
                let up = digits.to_uppercase();
                for (i, ch) in self.chars.iter().enumerate() {
                    if !out.contains(&i) && format!("{:04X}", ch.cp).starts_with(&up) {
                        out.push(i);
                    }
                }
                return out;
            }
        }
        if let Some(dec) = lower.strip_prefix("&#").map(|d| d.trim_end_matches(';'))
            && let Ok(cp) = dec.parse::<u32>()
        {
            out.extend(self.index(cp));
            return out;
        }
        let words: Vec<&str> = lower.split([' ', '-']).filter(|w| !w.is_empty()).collect();
        if words.is_empty() {
            return out;
        }
        let mut scored: Vec<(u8, usize)> = Vec::new();
        for (i, ch) in self.chars.iter().enumerate() {
            if out.contains(&i) {
                continue;
            }
            let keys: Vec<&str> = ch.key.split([' ', '-']).collect();
            if !words.iter().all(|w| keys.iter().any(|k| k.starts_with(w))) {
                continue;
            }
            let rank = if ch.name.eq_ignore_ascii_case(q) {
                0
            } else if words.iter().all(|w| keys.iter().any(|k| k == w)) {
                1
            } else {
                2
            };
            scored.push((rank, i));
        }
        scored.sort();
        out.extend(scored.into_iter().map(|(_, i)| i));
        out
    }

    fn select_first(&mut self) {
        let inside = self.sel.is_some_and(|cp| self.shown.iter().any(|&i| self.chars[i].cp == cp));
        if !inside {
            self.sel = self.shown.first().map(|&i| self.chars[i].cp);
        }
    }

    fn after_query(&mut self) {
        if self.mode == Mode::Chars {
            self.scroll = 0;
            self.refresh();
            self.select_first();
        } else {
            self.font_scroll = 0;
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            self.mode = mode;
            self.query.clear();
            self.searching = false;
            self.hover = None;
            self.refresh();
            self.select_first();
        }
    }

    fn copy(&mut self, cp: u32) {
        let Some(c) = char::from_u32(cp) else { return };
        set_clipboard(&c.to_string());
        self.recents.retain(|&r| r != cp);
        self.recents.insert(0, cp);
        self.recents.truncate(MAX_RECENTS);
        self.copied = Some(monotonic_us());
        self.save_prefs();
        println!("characters: copied U+{cp:04X} ({})", utf8(cp));
    }

    fn show_chars(&mut self, f: usize) {
        self.filter = Some(f);
        self.mode = Mode::Chars;
        self.cat = 0;
        self.query.clear();
        self.searching = false;
        self.scroll = 0;
        self.refresh();
        self.select_first();
    }

    fn faces(&self) -> Vec<usize> {
        let q = self.query.trim().to_lowercase();
        (0..self.fonts.len())
            .filter(|&i| {
                let f = &self.fonts[i];
                let inside = match self.coll {
                    1 => !f.user,
                    2 => f.user,
                    _ => true,
                };
                inside && (q.is_empty() || f.label().to_lowercase().contains(&q) || f.file.to_lowercase().contains(&q))
            })
            .collect()
    }

    fn step(&mut self, by: i64) -> bool {
        if self.shown.is_empty() {
            return false;
        }
        let at = self.sel.and_then(|cp| self.shown.iter().position(|&i| self.chars[i].cp == cp));
        let next = match at {
            Some(i) => (i as i64 + by).clamp(0, self.shown.len() as i64 - 1) as usize,
            None => 0,
        };
        self.sel = Some(self.chars[self.shown[next]].cp);
        let row = (next / self.cols.max(1)) as i32;
        let top = row * self.cell;
        if top < self.scroll {
            self.scroll = top;
        } else if top + self.cell + 2 * self.cell / 10 > self.scroll + self.grid.h {
            self.scroll = top + self.cell + self.cell / 5 - self.grid.h;
        }
        true
    }

    fn slide(&mut self, x: i32) -> bool {
        let v = ui::slider_value(self.track, x);
        let i = (v * (SIZES.len() - 1) as f32).round() as usize;
        let changed = i != self.size;
        self.size = i;
        changed
    }

    fn bigger(&mut self, by: i32) {
        match self.mode {
            Mode::Chars => self.zoom = (self.zoom as i32 + by).clamp(0, ZOOMS.len() as i32 - 1) as usize,
            Mode::Fonts => self.size = (self.size as i32 + by).clamp(0, SIZES.len() as i32 - 1) as usize,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn glyph(&mut self, s: &mut Surface, f: usize, cp: u32, size: f32, cx: i32, cy: i32, color: u32, clip: Rect) {
        let Some(c) = char::from_u32(cp) else { return };
        let mut buf = [0u8; 4];
        let ink = self.inks.get(&mut self.fonts, f, size, c.encode_utf8(&mut buf));
        let base = cy + (size * 0.36).round() as i32;
        let x = if ink.adv > 0 && ink.mask.w * 10 <= ink.adv * 13 { cx - ink.adv / 2 + ink.left } else { cx - ink.mask.w / 2 };
        s.mask(&ink.mask, x, base + ink.top, color, clip);
    }

    fn draw(&mut self, s: &mut Surface, m: &M) {
        let t = theme::get();
        let b = s.bounds();
        self.hits.clear();
        s.fill(b, t.content);
        let tb = m.p(TOOLBAR);
        let side = m.p(SIDEBAR).min(b.w / 3);
        let body = Rect::new(side, tb, b.w - side, b.h - tb);
        match self.mode {
            Mode::Chars => self.draw_chars(s, m, body),
            Mode::Fonts => self.draw_fonts(s, m, body),
        }
        self.draw_sidebar(s, m, Rect::new(0, tb, side, b.h - tb));
        self.draw_toolbar(s, m, Rect::new(0, 0, b.w, tb));
        self.log_layout(b);
    }

    fn log_layout(&mut self, b: Rect) {
        let c = |r: &Rect| format!("{},{}", r.x + r.w / 2, r.y + r.h / 2);
        let mut parts = vec![format!("{} {}x{}", if self.mode == Mode::Fonts { "fonts" } else { "characters" }, b.w, b.h)];
        let mut cells = 0;
        for (r, h) in &self.hits {
            let tag = match h {
                Hit::Tab(Mode::Chars) => String::from("tab-characters"),
                Hit::Tab(Mode::Fonts) => String::from("tab-fonts"),
                Hit::Search => String::from("search"),
                Hit::Cat(i) => format!("cat-{}", CATS[*i].title.to_lowercase().replace([' ', '/'], "-")),
                Hit::Coll(i) => format!("collection-{}", COLLECTIONS[*i].0.to_lowercase().replace(' ', "-")),
                Hit::Copy => String::from("copy"),
                Hit::Slider => String::from("slider"),
                Hit::ShowChars(_) if !parts.iter().any(|p| p.starts_with("show-characters")) => String::from("show-characters"),
                Hit::Cell(cp) if cells < 3 => {
                    cells += 1;
                    format!("cell-{cp:04X}")
                }
                _ => continue,
            };
            parts.push(format!("{tag}@{}", c(r)));
        }
        let line = parts.join(" ");
        if self.logged != line {
            println!("characters: layout {line}");
            self.logged = line;
        }
    }

    fn draw_toolbar(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        s.fill(r, if self.active { t.toolbar } else { t.toolbar_off });
        s.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), t.line);
        let h = m.p(26.0);
        let sw = m.p(224.0);
        let seg = Rect::new((r.w - sw) / 2, r.y + (r.h - h) / 2, sw, h);
        let segs = ui::segmented(s, m, seg, &["Characters", "Fonts"], self.mode as usize);
        self.hits.push((segs[0], Hit::Tab(Mode::Chars)));
        self.hits.push((segs[1], Hit::Tab(Mode::Fonts)));
        let fw = m.p(220.0).min(r.w - seg.right() - m.p(30.0)).max(m.p(90.0));
        let field = Rect::new(r.right() - m.p(16.0) - fw, seg.y, fw, h);
        self.search_field(s, m, field);
    }

    fn search_field(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        let accent = theme::accent();
        let rad = m.f(7.0);
        let focused = self.searching && self.active;
        if focused {
            s.rounded(r.grow(m.p(3.0)), rad + m.f(3.0), with_alpha(accent, 70));
        }
        s.rounded(r, rad, t.field);
        s.rounded_border(r, rad, 1.0, if focused { with_alpha(accent, 220) } else { t.button_border });
        let cy = (r.y + r.h / 2) as f32 - m.f(0.5);
        let gx = (r.x + m.p(14.0)) as f32;
        let gr = m.f(4.4);
        s.circle(gx, cy - m.f(0.8), gr, t.dim);
        s.circle(gx, cy - m.f(0.8), gr - m.f(1.4), t.field);
        s.line(gx + gr * 0.72, cy - m.f(0.8) + gr * 0.72, gx + gr * 1.55, cy - m.f(0.8) + gr * 1.55, m.f(1.5), t.dim);
        let tx = r.x + m.p(27.0);
        let d = m.p(15.0);
        let room = r.w - m.p(27.0) - d - m.p(12.0);
        let base = baseline(Face::Regular, m.font, r.y, r.h);
        let caret = |s: &mut Surface, x: f32| s.fill(Rect::new(x.round() as i32 + 1, r.y + m.p(6.0), m.p(1.4).max(1), r.h - m.p(12.0)), accent);
        if self.query.is_empty() {
            let ph = if self.mode == Mode::Fonts { "Search fonts" } else { "Search" };
            font::draw(s, tx as f32, base, Face::Regular, m.font, ph, t.faint, r);
            if focused {
                caret(s, tx as f32 - 2.0);
            }
        } else {
            let mut shown: Vec<char> = self.query.chars().collect();
            while shown.len() > 1 && font::measure(Face::Regular, m.font, &shown.iter().collect::<String>()) > room {
                shown.remove(0);
            }
            let text: String = shown.into_iter().collect();
            let end = font::draw(s, tx as f32, base, Face::Regular, m.font, &text, t.text, r);
            if focused {
                caret(s, end);
            }
            let cr = Rect::new(r.right() - m.p(7.0) - d, r.y + (r.h - d) / 2, d, d);
            let (ccx, ccy) = (cr.x as f32 + d as f32 / 2.0, cr.y as f32 + d as f32 / 2.0);
            s.circle(ccx, ccy, d as f32 / 2.0, t.faint);
            let k = m.f(2.6);
            s.line(ccx - k, ccy - k, ccx + k, ccy + k, m.f(1.4), t.field);
            s.line(ccx - k, ccy + k, ccx + k, ccy - k, m.f(1.4), t.field);
            self.hits.push((cr.grow(m.p(3.0)), Hit::Clear));
        }
        self.hits.push((r, Hit::Search));
    }

    #[allow(clippy::too_many_arguments)]
    fn side_row(&self, s: &mut Surface, m: &M, r: Rect, icon: Icon, label: &str, count: usize, on: bool, bg: u32) {
        let t = theme::get();
        let accent = theme::accent();
        let lit = on && self.active;
        let row_bg = if on && self.active {
            accent
        } else if on {
            t.selection_off
        } else {
            bg
        };
        if on {
            s.rounded(r, m.f(6.0), row_bg);
        }
        let empty = count == 0;
        let fg = if lit { WHITE } else if empty { t.faint } else { t.text };
        let ic = if lit { WHITE } else if empty { t.faint } else { accent };
        draw_icon(s, m, icon, (r.x + m.p(16.0)) as f32, (r.y + r.h / 2) as f32, ic, row_bg);
        let clip = r;
        let n = count.to_string();
        let nw = font::measure(Face::Regular, m.small, &n);
        font::draw(s, (r.right() - m.p(9.0) - nw) as f32, baseline(Face::Regular, m.small, r.y, r.h), Face::Regular, m.small, &n, if lit { with_alpha(WHITE, 200) } else { t.dim }, clip);
        let label = ui::ellipsize(Face::Regular, m.font, label, r.w - m.p(44.0) - nw);
        font::draw(s, (r.x + m.p(32.0)) as f32, baseline(Face::Regular, m.font, r.y, r.h), Face::Regular, m.font, &label, fg, clip);
    }

    fn draw_sidebar(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        let bg = if self.active { t.sidebar } else { t.sidebar_off };
        s.fill(r, bg);
        s.fill(Rect::new(r.right() - 1, r.y, 1, r.h), t.divider);
        let row_h = m.p(28.0);
        let x = r.x + m.p(10.0);
        let w = r.w - m.p(20.0);
        let mut y = r.y + m.p(10.0);
        let heading = |s: &mut Surface, y: i32, text: &str| font::draw(s, (x + m.p(8.0)) as f32, y, Face::Bold, m.f(11.0), text, t.dim, r);
        match self.mode {
            Mode::Chars => {
                for i in 0..CATS.len() {
                    if i == EMOJI && self.counts[EMOJI] == 0 {
                        continue;
                    }
                    if i == 1 {
                        y += m.p(12.0);
                        heading(s, y + m.p(10.0), "Categories");
                        y += m.p(18.0);
                    }
                    let row = Rect::new(x, y, w, row_h);
                    let on = self.query.trim().is_empty() && self.cat == i;
                    self.side_row(s, m, row, Icon::Cat(i), CATS[i].title, self.counts[i], on, bg);
                    self.hits.push((row, Hit::Cat(i)));
                    y += row_h + m.p(2.0);
                }
            }
            Mode::Fonts => {
                heading(s, y + m.p(10.0), "Collections");
                y += m.p(18.0);
                for (i, (label, _)) in COLLECTIONS.iter().enumerate() {
                    let n = match i {
                        1 => self.fonts.iter().filter(|f| !f.user).count(),
                        2 => self.fonts.iter().filter(|f| f.user).count(),
                        _ => self.fonts.len(),
                    };
                    let icon = [Icon::AllFonts, Icon::System, Icon::User][i];
                    let row = Rect::new(x, y, w, row_h);
                    self.side_row(s, m, row, icon, label, n, self.coll == i, bg);
                    self.hits.push((row, Hit::Coll(i)));
                    y += row_h + m.p(2.0);
                }
            }
        }
    }

    fn draw_chars(&mut self, s: &mut Surface, m: &M, body: Rect) {
        let detail = if body.w > m.p(560.0) { m.p(DETAIL) } else { 0 };
        let mid = Rect::new(body.x, body.y, body.w - detail, body.h);
        let rec = m.p(RECENTS);
        let head = m.p(HEADER);
        let grid = Rect::new(mid.x, mid.y + head, mid.w, mid.h - head - rec);
        self.draw_grid(s, m, grid);
        self.draw_header(s, m, Rect::new(mid.x, mid.y, mid.w, head));
        self.draw_recents(s, m, Rect::new(mid.x, mid.bottom() - rec, mid.w, rec));
        if detail > 0 {
            self.draw_detail(s, m, Rect::new(mid.right(), body.y, detail, body.h));
        }
    }

    fn draw_grid(&mut self, s: &mut Surface, m: &M, grid: Rect) {
        let t = theme::get();
        let (cell_pt, size_pt) = ZOOMS[self.zoom];
        let cell = m.p(cell_pt);
        let size = m.f(size_pt);
        let pad = m.p(16.0);
        let cols = ((grid.w - 2 * pad) / cell).max(1) as usize;
        let x0 = grid.x + (grid.w - cols as i32 * cell) / 2;
        let rows = self.shown.len().div_ceil(cols) as i32;
        self.content_h = rows * cell + m.p(10.0);
        self.cols = cols;
        self.cell = cell;
        self.grid = grid;
        self.scroll = self.scroll.clamp(0, (self.content_h - grid.h).max(0));
        let top = grid.y + m.p(2.0) - self.scroll;
        let first = ((self.scroll / cell).max(0) as usize) * cols;
        let accent = theme::accent();
        for k in first..self.shown.len() {
            let (row, col) = ((k / cols) as i32, (k % cols) as i32);
            let r = Rect::new(x0 + col * cell, top + row * cell, cell, cell);
            if r.y > grid.bottom() {
                break;
            }
            let ch = &self.chars[self.shown[k]];
            let (cp, f) = (ch.cp, self.filter.unwrap_or(ch.font));
            let inner = r.grow(-m.p(3.0));
            let picked = self.sel == Some(cp);
            if picked {
                s.rounded_in(inner, m.f(9.0), if self.active { accent } else { t.selection_off }, grid);
            } else if self.hover == Some(cp) {
                s.rounded_in(inner, m.f(9.0), t.hover, grid);
            }
            let color = if picked && self.active { WHITE } else { t.text };
            self.glyph(s, f, cp, size, r.x + r.w / 2, r.y + r.h / 2, color, grid);
            let hit = r.intersect(&grid);
            if !hit.is_empty() {
                self.hits.push((hit, Hit::Cell(cp)));
            }
        }
        if self.shown.is_empty() {
            let q = self.query.trim();
            let (title, note) = if !q.is_empty() {
                (format!("No results for “{q}”"), String::from("Try a name such as “arrow”, a code such as U+2192, or paste a character."))
            } else if let Some(f) = self.filter {
                (format!("No {} in {}", CATS[self.cat].title, self.fonts[f].label()), String::from("Choose another category, or show every font."))
            } else {
                (format!("No {} characters", CATS[self.cat].title), String::from("None of the installed fonts has them. Fonts you add to ~/Library/Fonts show up here."))
            };
            let cx = grid.x + grid.w / 2;
            let mut y = grid.y + grid.h / 2 - m.p(24.0);
            ui::draw_centered(s, cx, y, Face::Bold, m.f(15.0), &title, t.text, grid);
            y += m.p(22.0);
            for line in ui::wrap(&note, Face::Regular, m.font, (grid.w - m.p(60.0)).min(m.p(340.0))) {
                ui::draw_centered(s, cx, y, Face::Regular, m.font, &line, t.dim, grid);
                y += m.p(18.0);
            }
        }
        if self.content_h > grid.h {
            let track = Rect::new(grid.right() - m.p(9.0), grid.y + m.p(4.0), m.p(5.0), grid.h - m.p(8.0));
            let th = (track.h * grid.h / self.content_h).max(m.p(28.0));
            let ty = track.y + (track.h - th) * self.scroll / (self.content_h - grid.h).max(1);
            s.rounded(Rect::new(track.x, ty, track.w, th), track.w as f32 / 2.0, with_alpha(t.text, 60));
        }
    }

    fn draw_header(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        s.fill(r, t.content);
        if self.scroll > 0 {
            s.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), t.line);
        }
        let pad = m.p(20.0);
        let q = self.query.trim();
        let title = if q.is_empty() { CATS[self.cat].title.to_string() } else { format!("Results for “{q}”") };
        let count = plural(self.shown.len(), "character");
        let base = r.y + m.p(31.0);
        let mut right = r.right() - pad;
        if let Some(f) = self.filter {
            let label = ui::ellipsize(Face::Regular, m.small, &self.fonts[f].label(), m.p(170.0));
            let lw = font::measure(Face::Regular, m.small, &label);
            let h = m.p(22.0);
            let chip = Rect::new(right - lw - m.p(34.0), base - m.p(15.0), lw + m.p(34.0), h);
            s.rounded(chip, h as f32 / 2.0, t.control);
            font::draw(s, (chip.x + m.p(11.0)) as f32, baseline(Face::Regular, m.small, chip.y, chip.h), Face::Regular, m.small, &label, t.text, r);
            let (cx, cy) = ((chip.right() - m.p(13.0)) as f32, (chip.y + chip.h / 2) as f32);
            s.circle(cx, cy, m.f(6.5), t.faint);
            let k = m.f(2.4);
            s.line(cx - k, cy - k, cx + k, cy + k, m.f(1.3), t.control);
            s.line(cx - k, cy + k, cx + k, cy - k, m.f(1.3), t.control);
            self.hits.push((chip, Hit::ClearFilter));
            right = chip.x - m.p(12.0);
        }
        let cw = font::measure(Face::Regular, m.font, &count);
        let title = ui::ellipsize(Face::Bold, m.f(17.0), &title, (right - r.x - pad - cw - m.p(10.0)).max(m.p(40.0)));
        let end = font::draw(s, (r.x + pad) as f32, base, Face::Bold, m.f(17.0), &title, t.text, r);
        font::draw(s, end + m.f(9.0), base, Face::Regular, m.font, &count, t.dim, r);
    }

    fn draw_recents(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        s.fill(r, if self.active { t.window } else { t.toolbar_off });
        s.fill(Rect::new(r.x, r.y, r.w, 1), t.line);
        let pad = m.p(20.0);
        let label = "Recents";
        font::draw(s, (r.x + pad) as f32, baseline(Face::Bold, m.small, r.y, r.h), Face::Bold, m.small, label, t.dim, r);
        let mut x = r.x + pad + font::measure(Face::Bold, m.small, label) + m.p(12.0);
        if self.recents.is_empty() {
            font::draw(s, x as f32, baseline(Face::Regular, m.small, r.y, r.h), Face::Regular, m.small, "Characters you copy appear here.", t.faint, r);
            return;
        }
        let cell = m.p(38.0);
        let size = m.f(20.0);
        let y = r.y + (r.h - cell) / 2;
        let accent = theme::accent();
        for cp in self.recents.clone() {
            if x + cell > r.right() - pad / 2 {
                break;
            }
            let Some(i) = self.index(cp) else { continue };
            let f = self.chars[i].font;
            let cr = Rect::new(x, y, cell, cell);
            let picked = self.sel == Some(cp);
            if picked {
                s.rounded(cr.grow(-m.p(2.0)), m.f(8.0), if self.active { accent } else { t.selection_off });
            } else if self.hover == Some(cp) {
                s.rounded(cr.grow(-m.p(2.0)), m.f(8.0), t.hover);
            }
            self.glyph(s, f, cp, size, cr.x + cell / 2, cr.y + cell / 2, if picked && self.active { WHITE } else { t.text }, r);
            self.hits.push((cr, Hit::Recent(cp)));
            x += cell;
        }
    }

    fn draw_detail(&mut self, s: &mut Surface, m: &M, r: Rect) {
        let t = theme::get();
        s.fill(r, if self.active { t.window } else { t.toolbar_off });
        s.fill(Rect::new(r.x, r.y, 1, r.h), t.line);
        let pad = m.p(18.0);
        let x = r.x + pad;
        let w = r.w - 2 * pad;
        let card = Rect::new(x, r.y + pad, w, (w * 4 / 5).min(r.h * 2 / 5));
        s.rounded(card, m.f(12.0), t.card);
        s.rounded_border(card, m.f(12.0), 1.0, t.card_border);
        let Some(i) = self.sel.and_then(|cp| self.index(cp)) else {
            ui::draw_centered(s, card.x + card.w / 2, card.y + card.h / 2 + m.p(5.0), Face::Regular, m.font, "No Selection", t.faint, card);
            return;
        };
        let ch = &self.chars[i];
        let (cp, count, name, cats) = (ch.cp, ch.count, ch.name.clone(), ch.cats);
        let f = self.filter.unwrap_or(ch.font);
        let size = (card.h as f32 * 0.5).round();
        let cy = card.y + card.h / 2;
        let base = cy + (size * 0.36).round() as i32;
        s.blend_fill(Rect::new(card.x + m.p(14.0), base, card.w - m.p(28.0), 1), with_alpha(theme::accent(), 90));
        self.glyph(s, f, cp, size, card.x + card.w / 2, cy, t.text, card);
        let mut y = card.bottom() + m.p(14.0);
        let title = if name.is_empty() { format!("U+{cp:04X}") } else { names::pretty(&name) };
        let lines = ui::wrap(&title, Face::Bold, m.f(14.0), w);
        for (k, line) in lines.iter().take(3).enumerate() {
            let line = if k == 2 && lines.len() > 3 { ui::ellipsize(Face::Bold, m.f(14.0), &format!("{line} …"), w) } else { line.clone() };
            font::draw(s, x as f32, y + m.p(14.0), Face::Bold, m.f(14.0), &line, t.text, r);
            y += m.p(19.0);
        }
        let group = (1..CATS.len()).find(|&c| cats & (1 << c) != 0).map_or_else(|| names::block(cp).to_string(), |c| CATS[c].title.to_string());
        font::draw(s, x as f32, y + m.p(12.0), Face::Regular, m.small, &group, t.dim, r);
        y += m.p(30.0);
        s.fill(Rect::new(x, y - m.p(8.0), w, 1), t.line);
        let lx = m.p(64.0);
        let rows = [("Unicode", format!("U+{cp:04X}"), true), ("UTF-8", utf8(cp), true), ("HTML", format!("&#x{cp:X};"), true), ("Font", self.fonts[f].label(), false)];
        for (label, value, code) in rows {
            font::draw(s, x as f32, y + m.p(13.0), Face::Regular, m.small, label, t.dim, r);
            let (face, vs) = if code { (Face::Mono, m.f(11.5)) } else { (Face::Regular, m.f(12.0)) };
            let value = ui::ellipsize(face, vs, &value, w - lx);
            font::draw(s, (x + lx) as f32, y + m.p(13.0), face, vs, &value, t.text, r);
            y += m.p(21.0);
        }
        if count > 1 {
            let others = count - 1;
            font::draw(s, (x + lx) as f32, y + m.p(10.0), Face::Regular, m.small, &format!("and {}", plural(others, "other font")), t.dim, r);
            y += m.p(18.0);
        }
        y += m.p(12.0);
        let br = Rect::new(x, y, w, m.p(28.0));
        let fresh = self.copied.is_some_and(|at| monotonic_us().saturating_sub(at) < COPIED_US);
        ui::button(s, m, br, if fresh { "Copied" } else { "Copy" }, true);
        self.hits.push((br, Hit::Copy));
        y = br.bottom() + m.p(18.0);
        for line in ui::wrap("Double-click a character to copy it.", Face::Regular, m.small, w) {
            ui::draw_centered(s, x + w / 2, y, Face::Regular, m.small, &line, t.faint, r);
            y += m.p(15.0);
        }
    }

    fn sample_lines(&self, f: usize, size: f32, width: i32) -> Vec<String> {
        let face = &self.fonts[f].face;
        let mut lines = Vec::new();
        let mut line = String::new();
        for word in SAMPLE.split(' ') {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if face.measure(size, &candidate) > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
                line = word.to_string();
            } else {
                line = candidate;
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        lines
    }

    fn draw_fonts(&mut self, s: &mut Surface, m: &M, body: Rect) {
        let t = theme::get();
        let head = m.p(HEADER);
        let list = Rect::new(body.x, body.y + head, body.w, body.h - head);
        self.list = list;
        let faces = self.faces();
        let size = m.f(SIZES[self.size]);
        let pad = m.p(22.0);
        let line_h = (size * 1.32).ceil() as i32;
        let top_h = m.p(58.0);
        let layout: Vec<(usize, Vec<String>, i32)> = faces
            .iter()
            .map(|&f| {
                let lines = self.sample_lines(f, size, list.w - 2 * pad);
                let h = top_h + lines.len() as i32 * line_h + m.p(18.0);
                (f, lines, h)
            })
            .collect();
        self.font_content_h = layout.iter().map(|l| l.2).sum::<i32>() + m.p(8.0);
        self.font_scroll = self.font_scroll.clamp(0, (self.font_content_h - list.h).max(0));
        let accent = theme::accent();
        let mut y = list.y - self.font_scroll;
        for (f, lines, h) in layout {
            let row = Rect::new(list.x, y, list.w, h);
            y += h;
            if row.bottom() <= list.y || row.y >= list.bottom() {
                continue;
            }
            if self.face_sel == Some(f) {
                s.blend_fill(row.intersect(&list), with_alpha(accent, if t.dark { 46 } else { 26 }));
            }
            let ff = &self.fonts[f];
            let (family, style) = if ff.family.is_empty() { (ff.file.clone(), String::new()) } else { (ff.family.clone(), ff.style.clone()) };
            let info = format!("{} · {} · {} · {}", ff.file, if ff.user { "User" } else { "System" }, human(ff.bytes), plural(ff.chars.len(), "character"));
            let nb = row.y + m.p(26.0);
            let link = "Show Characters";
            let lw = font::measure(Face::Regular, m.small, link);
            let lr = Rect::new(row.right() - pad - lw, nb - m.p(13.0), lw, m.p(18.0));
            let end = font::draw(s, (row.x + pad) as f32, nb, Face::Bold, m.f(14.0), &ui::ellipsize(Face::Bold, m.f(14.0), &family, lr.x - row.x - pad - m.p(120.0)), t.text, list);
            font::draw(s, end + m.f(8.0), nb, Face::Regular, m.f(14.0), &style, t.dim, list);
            font::draw(s, lr.x as f32, nb, Face::Regular, m.small, link, accent, list);
            font::draw(s, (row.x + pad) as f32, nb + m.p(18.0), Face::Regular, m.small, &ui::ellipsize(Face::Regular, m.small, &info, row.w - 2 * pad), t.dim, list);
            let mut by = row.y + top_h + (line_h as f32 * 0.78) as i32;
            for line in &lines {
                let ink = self.inks.get(&mut self.fonts, f, size, line);
                s.mask(&ink.mask, row.x + pad + ink.left, by + ink.top, t.text, list);
                by += line_h;
            }
            s.fill(Rect::new(row.x + pad, row.bottom() - 1, row.w - 2 * pad, 1).intersect(&list), t.line);
            let row_hit = row.intersect(&list);
            if !row_hit.is_empty() {
                if lr.intersect(&list) == lr {
                    self.hits.push((lr.grow(m.p(4.0)), Hit::ShowChars(f)));
                }
                self.hits.push((row_hit, Hit::Face(f)));
            }
        }
        if faces.is_empty() {
            let q = self.query.trim();
            let (title, note) = if !q.is_empty() {
                (format!("No fonts match “{q}”"), String::from("Search by family, style or file name."))
            } else if self.coll == 2 {
                (String::from("No fonts in ~/Library/Fonts"), String::from("Copy .ttf files into the Fonts folder in your Library and they show up here and in the character grid."))
            } else {
                (String::from("No fonts"), String::from("No TrueType fonts were found."))
            };
            let cx = list.x + list.w / 2;
            let mut y = list.y + list.h / 2 - m.p(24.0);
            ui::draw_centered(s, cx, y, Face::Bold, m.f(15.0), &title, t.text, list);
            y += m.p(22.0);
            for line in ui::wrap(&note, Face::Regular, m.font, (list.w - m.p(60.0)).min(m.p(360.0))) {
                ui::draw_centered(s, cx, y, Face::Regular, m.font, &line, t.dim, list);
                y += m.p(18.0);
            }
        }
        if self.font_content_h > list.h {
            let track = Rect::new(list.right() - m.p(9.0), list.y + m.p(4.0), m.p(5.0), list.h - m.p(8.0));
            let th = (track.h * list.h / self.font_content_h).max(m.p(28.0));
            let ty = track.y + (track.h - th) * self.font_scroll / (self.font_content_h - list.h).max(1);
            s.rounded(Rect::new(track.x, ty, track.w, th), track.w as f32 / 2.0, with_alpha(t.text, 60));
        }
        let hr = Rect::new(body.x, body.y, body.w, head);
        s.fill(hr, t.content);
        if self.font_scroll > 0 {
            s.fill(Rect::new(hr.x, hr.bottom() - 1, hr.w, 1), t.line);
        }
        let base = hr.y + m.p(31.0);
        let value = format!("{} pt", SIZES[self.size]);
        let vw = font::measure(Face::Regular, m.font, "72 pt");
        let tw = m.p(150.0).min(hr.w / 3);
        let vx = hr.right() - pad - vw;
        let big_a = m.f(17.0);
        let ax = vx - m.p(14.0) - font::measure(Face::Regular, big_a, "A");
        let track = Rect::new(ax - m.p(10.0) - tw, base - m.p(7.0), tw, m.p(4.0).max(2));
        let small_a = m.f(10.0);
        font::draw(s, (track.x - m.p(10.0) - font::measure(Face::Regular, small_a, "A")) as f32, base - m.p(1.0), Face::Regular, small_a, "A", t.dim, hr);
        font::draw(s, ax as f32, base, Face::Regular, big_a, "A", t.dim, hr);
        ui::slider(s, m, track, self.size as f32 / (SIZES.len() - 1) as f32, None, true);
        font::draw(s, (vx + vw - font::measure(Face::Regular, m.font, &value)) as f32, base - m.p(1.0), Face::Regular, m.font, &value, t.dim, hr);
        self.track = track;
        self.hits.insert(0, (Rect::new(track.x - m.p(8.0), hr.y + m.p(10.0), track.w + m.p(16.0), hr.h - m.p(14.0)), Hit::Slider));
        let count = plural(faces.len(), "face");
        let cw = font::measure(Face::Regular, m.font, &count);
        let room = track.x - m.p(40.0) - hr.x - pad - cw - m.p(10.0);
        let title = ui::ellipsize(Face::Bold, m.f(17.0), COLLECTIONS[self.coll].1, room.max(m.p(40.0)));
        let end = font::draw(s, (hr.x + pad) as f32, base, Face::Bold, m.f(17.0), &title, t.text, hr);
        font::draw(s, end + m.f(9.0), base, Face::Regular, m.font, &count, t.dim, hr);
    }

    fn click(&mut self, x: i32, y: i32, clicks: u8) -> bool {
        let hit = self.hits.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h);
        let was = self.searching;
        if !matches!(hit, Some(Hit::Search | Hit::Clear)) {
            self.searching = false;
        }
        let Some(h) = hit else { return was != self.searching };
        match h {
            Hit::Tab(mode) => self.set_mode(mode),
            Hit::Search => self.searching = true,
            Hit::Clear => {
                self.query.clear();
                self.searching = true;
                self.after_query();
            }
            Hit::Cat(i) => {
                self.cat = i;
                self.query.clear();
                self.scroll = 0;
                self.refresh();
                self.select_first();
            }
            Hit::Coll(i) => {
                self.coll = i;
                self.font_scroll = 0;
            }
            Hit::Cell(cp) | Hit::Recent(cp) => {
                self.sel = Some(cp);
                if clicks >= 2 {
                    self.copy(cp);
                }
            }
            Hit::Copy => {
                if let Some(cp) = self.sel {
                    self.copy(cp);
                }
            }
            Hit::Slider => {
                self.dragging = true;
                self.slide(x);
            }
            Hit::Face(f) => {
                self.face_sel = Some(f);
                if clicks >= 2 {
                    self.show_chars(f);
                }
            }
            Hit::ShowChars(f) => self.show_chars(f),
            Hit::ClearFilter => {
                self.filter = None;
                self.refresh();
                self.select_first();
            }
        }
        true
    }

    fn hover_at(&mut self, x: i32, y: i32) -> bool {
        let next = self.hits.iter().find(|(r, _)| r.contains(x, y)).and_then(|(_, h)| match h {
            Hit::Cell(cp) | Hit::Recent(cp) => Some(*cp),
            _ => None,
        });
        let changed = next != self.hover;
        self.hover = next;
        changed
    }

    fn wheel(&mut self, x: i32, y: i32, dy: i32) -> bool {
        match self.mode {
            Mode::Chars if self.grid.contains(x, y) => {
                let before = self.scroll;
                self.scroll = (self.scroll - dy * self.cell).clamp(0, (self.content_h - self.grid.h).max(0));
                before != self.scroll
            }
            Mode::Fonts if self.list.contains(x, y) => {
                let before = self.font_scroll;
                self.font_scroll = (self.font_scroll - dy * 60).clamp(0, (self.font_content_h - self.list.h).max(0));
                before != self.font_scroll
            }
            _ => false,
        }
    }

    fn command(&mut self, key: Key) -> bool {
        match key {
            Key::Char('c') => {
                if let Some(cp) = self.sel {
                    self.copy(cp);
                }
            }
            Key::Char('v') => {
                let text = clipboard();
                let line = text.lines().next().unwrap_or("").trim();
                if line.is_empty() {
                    return false;
                }
                self.query.push_str(&line.chars().take(64).collect::<String>());
                self.searching = true;
                self.after_query();
            }
            Key::Char('f') => self.searching = true,
            Key::Char('1') => self.set_mode(Mode::Chars),
            Key::Char('2') => self.set_mode(Mode::Fonts),
            Key::Char('+' | '=') => self.bigger(1),
            Key::Char('-') => self.bigger(-1),
            Key::Back if self.searching => {
                self.query.clear();
                self.after_query();
            }
            _ => return false,
        }
        true
    }

    fn key(&mut self, key: Key) -> bool {
        if self.searching {
            match key {
                Key::Char(c) if !c.is_control() && self.query.chars().count() < 64 => {
                    self.query.push(c);
                    self.after_query();
                }
                Key::Back => {
                    self.query.pop();
                    self.after_query();
                }
                Key::Esc => {
                    if self.query.is_empty() {
                        self.searching = false;
                    } else {
                        self.query.clear();
                        self.after_query();
                    }
                }
                Key::Enter | Key::Down | Key::Tab => {
                    self.searching = false;
                    self.select_first();
                }
                _ => return false,
            }
            return true;
        }
        match (self.mode, key) {
            (Mode::Chars, Key::Left) => self.step(-1),
            (Mode::Chars, Key::Right) => self.step(1),
            (Mode::Chars, Key::Up) => self.step(-(self.cols as i64)),
            (Mode::Chars, Key::Down) => self.step(self.cols as i64),
            (Mode::Chars, Key::PageUp) => self.step(-(self.cols as i64) * (self.grid.h / self.cell.max(1)).max(1) as i64),
            (Mode::Chars, Key::PageDown) => self.step(self.cols as i64 * (self.grid.h / self.cell.max(1)).max(1) as i64),
            (Mode::Chars, Key::Home) => self.step(-(self.shown.len() as i64)),
            (Mode::Chars, Key::End) => self.step(self.shown.len() as i64),
            (Mode::Chars, Key::Enter) => match self.sel {
                Some(cp) => {
                    self.copy(cp);
                    true
                }
                None => false,
            },
            (Mode::Chars, Key::Esc) if self.filter.is_some() => {
                self.filter = None;
                self.refresh();
                self.select_first();
                true
            }
            (Mode::Fonts, Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End) => {
                let page = self.list.h - 40;
                let by = match key {
                    Key::Up => -60,
                    Key::Down => 60,
                    Key::PageUp => -page,
                    Key::PageDown => page,
                    Key::Home => -self.font_content_h,
                    _ => self.font_content_h,
                };
                let before = self.font_scroll;
                self.font_scroll = (self.font_scroll + by).clamp(0, (self.font_content_h - self.list.h).max(0));
                before != self.font_scroll
            }
            (Mode::Fonts, Key::Left) => {
                self.bigger(-1);
                true
            }
            (Mode::Fonts, Key::Right) => {
                self.bigger(1);
                true
            }
            (_, Key::Tab) => {
                self.searching = true;
                true
            }
            (_, Key::Char(c)) if !c.is_control() && c != ' ' => {
                self.searching = true;
                self.query.push(c);
                self.after_query();
                true
            }
            _ => false,
        }
    }

    fn tick(&mut self) -> bool {
        let mut redraw = self.read_desktop();
        if let Some(at) = self.copied
            && monotonic_us().saturating_sub(at) >= COPIED_US
        {
            self.copied = None;
            redraw = true;
        }
        redraw
    }

    fn focus(&mut self, on: bool) {
        self.active = on;
        self.read_desktop();
        if on && signature() != self.signature {
            self.reload();
        }
    }
}

fn menus(app: &App) -> Vec<Menu> {
    let picked = app.sel.is_some();
    vec![
        Menu::new(
            "Edit",
            vec![
                MenuItem::key("Copy Character", 'c').enabled(picked),
                MenuItem::new("Copy Code Point", MENU_CODE).enabled(picked),
                MenuItem::key("Paste to Search", 'v'),
                MenuItem::separator(),
                MenuItem::key("Find", 'f'),
                MenuItem::separator(),
                MenuItem::new("Clear Recents", MENU_CLEAR).enabled(!app.recents.is_empty()),
            ],
        ),
        Menu::new(
            "View",
            vec![
                MenuItem::key("Characters", '1').checked(app.mode == Mode::Chars),
                MenuItem::key("Fonts", '2').checked(app.mode == Mode::Fonts),
                MenuItem::separator(),
                MenuItem::key("Bigger", '+'),
                MenuItem::key("Smaller", '-'),
                MenuItem::separator(),
                MenuItem::new("Reload Fonts", MENU_RELOAD),
            ],
        ),
    ]
}

fn draw(win: &mut Window, app: &mut App) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    app.draw(&mut s, &m);
    win.screen.px = s.px;
    win.present();
}

fn main() {
    if !load_ui_fonts() {
        eprintln!("characters: cannot load the system fonts");
        std::process::exit(1);
    }
    let mut app = App::new();
    let mut win = match Window::open("Characters", 900, 580) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("characters: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_menus(&menus(&app));
    println!("characters: opened in window {} with {} fonts and {} characters", win.id, app.fonts.len(), app.chars.len());
    draw(&mut win, &mut app);
    let mut dirty = false;
    while win.open {
        let Some(e) = win.next(if app.copied.is_some() { 200 } else { 1000 }) else {
            if app.tick() {
                draw(&mut win, &mut app);
            }
            continue;
        };
        win.apply(&e);
        let redraw = match e {
            Event::Close => break,
            Event::Resize { .. } => {
                app.read_desktop();
                true
            }
            Event::Focus(on) => {
                app.focus(on);
                true
            }
            Event::Down { x, y, button: 1, clicks, .. } => app.click(x, y, clicks),
            Event::Up { .. } => {
                app.dragging = false;
                false
            }
            Event::Move { x, y, held } => {
                if held && app.dragging {
                    app.slide(x)
                } else {
                    app.hover_at(x, y)
                }
            }
            Event::Wheel { x, y, dy } => app.wheel(x, y, dy),
            Event::Menu(MENU_CLEAR) => {
                app.recents.clear();
                app.save_prefs();
                true
            }
            Event::Menu(MENU_CODE) => {
                if let Some(cp) = app.sel {
                    set_clipboard(&format!("U+{cp:04X}"));
                }
                false
            }
            Event::Menu(MENU_RELOAD) => {
                app.reload();
                true
            }
            Event::Menu(_) => match e.shortcut() {
                Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => break,
                Event::Key { key, mods } if mods & CMD != 0 => app.command(key),
                _ => false,
            },
            Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => break,
            Event::Key { key, mods } if mods & CMD != 0 => app.command(key),
            Event::Key { key, .. } => app.key(key),
            _ => false,
        };
        win.set_menus(&menus(&app));
        dirty |= redraw;
        if dirty && !win.more() {
            draw(&mut win, &mut app);
            dirty = false;
        }
    }
    app.save_prefs();
    win.close();
}
