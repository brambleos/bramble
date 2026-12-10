use std::collections::HashMap;
use std::fmt::Write;

use crate::model::{Align, CharStyle, DEFAULT_TAB, Doc, Frag, LINE_BREAK, LIST_INDENT, List, NAMED, PAGE_BREAK, ParaStyle};

pub struct Names {
    pub list: Vec<String>,
}

pub const FAMILIES: [&str; 5] = ["Inter", "DejaVu Sans Mono", "JetBrains Mono", "Fira Mono", "Courier Prime"];

impl Names {
    pub fn new() -> Names {
        Names { list: FAMILIES.iter().map(|s| String::from(*s)).collect() }
    }

    pub fn get(&mut self, name: &str) -> u16 {
        let name = name.trim();
        if let Some(i) = self.list.iter().position(|n| n.eq_ignore_ascii_case(name)) {
            return i as u16;
        }
        let squeezed: String = name.chars().filter(|c| !c.is_whitespace()).collect();
        if let Some(i) = self.list.iter().position(|n| n.chars().filter(|c| !c.is_whitespace()).collect::<String>().eq_ignore_ascii_case(&squeezed)) {
            return i as u16;
        }
        if self.list.len() >= 200 {
            return 0;
        }
        self.list.push(String::from(name));
        (self.list.len() - 1) as u16
    }

    pub fn name(&self, i: u16) -> &str {
        self.list.get(i as usize).map_or("Inter", |s| s.as_str())
    }
}

impl Default for Names {
    fn default() -> Self {
        Names::new()
    }
}

pub fn family_of(name: &str) -> usize {
    let n = name.to_ascii_lowercase();
    if let Some(i) = FAMILIES.iter().position(|f| f.eq_ignore_ascii_case(name)) {
        return i;
    }
    if n.contains("jetbrains") {
        2
    } else if n.contains("fira") {
        3
    } else if n.contains("courier") || n.contains("typewriter") || n.contains("american") {
        4
    } else if n.contains("mono") || n.contains("menlo") || n.contains("monaco") || n.contains("consol") || n.contains("code") || n.contains("dejavu") || n.contains("andale") || n.contains("lucida console") {
        1
    } else {
        0
    }
}

pub struct View {
    pub page: bool,
    pub zoom: u16,
}

pub fn is_rtf(data: &[u8]) -> bool {
    let s: Vec<u8> = data.iter().copied().skip_while(|b| b.is_ascii_whitespace()).take(5).collect();
    s == b"{\\rtf"
}

fn hex(c: u32) -> (u32, u32, u32) {
    (c >> 16 & 0xFF, c >> 8 & 0xFF, c & 0xFF)
}

fn escape(out: &mut String, c: char) {
    match c {
        '\\' => out.push_str("\\\\"),
        '{' => out.push_str("\\{"),
        '}' => out.push_str("\\}"),
        '\t' => out.push_str("\\tab "),
        LINE_BREAK => out.push_str("\\line "),
        PAGE_BREAK => out.push_str("\\page "),
        '\u{a0}' => out.push_str("\\~"),
        c if (c as u32) < 0x20 => {}
        c if (c as u32) < 0x80 => out.push(c),
        c => {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                let _ = write!(out, "\\uc0\\u{} ", *u as i16);
            }
        }
    }
}

fn list_code(l: List) -> (u32, &'static str) {
    match l {
        List::None | List::Bullet => (23, "\\{disc\\}"),
        List::Hyphen => (23, "\\{hyphen\\}"),
        List::Decimal => (0, "\\{decimal\\}."),
        List::LowerAlpha => (4, "\\{lower-alpha\\}."),
        List::UpperAlpha => (3, "\\{upper-alpha\\}."),
        List::LowerRoman => (2, "\\{lower-roman\\}."),
        List::UpperRoman => (1, "\\{upper-roman\\}."),
    }
}

pub fn write(doc: &Doc, names: &Names, view: &View) -> String {
    let mut fonts: Vec<u16> = Vec::new();
    let mut colors: Vec<u32> = Vec::new();
    let mut lists: Vec<List> = Vec::new();
    for &id in doc.attrs().iter().chain(std::iter::once(&0)) {
        let s = doc.style(id);
        if !fonts.contains(&s.font) {
            fonts.push(s.font);
        }
        for c in [s.color, s.back].into_iter().flatten() {
            if !colors.contains(&c) {
                colors.push(c);
            }
        }
    }
    for p in 0..doc.paras() {
        let l = doc.para(p).list;
        if l != List::None && !lists.contains(&l) {
            lists.push(l);
        }
    }
    let mut out = String::from("{\\rtf1\\ansi\\ansicpg1252\\cocoartf2822\n\\cocoatextscaling0\\cocoaplatform0{\\fonttbl");
    for (i, &f) in fonts.iter().enumerate() {
        let name = names.name(f);
        let class = if family_of(name) == 0 { "fswiss" } else { "fmodern" };
        let _ = write!(out, "\\f{i}\\{class}\\fcharset0 {name};");
    }
    out.push_str("}\n{\\colortbl;");
    for &c in &colors {
        let (r, g, b) = hex(c);
        let _ = write!(out, "\\red{r}\\green{g}\\blue{b};");
    }
    out.push_str("}\n");
    if doc.paras() > 0 && (0..doc.paras()).any(|p| doc.para(p).style != 0) {
        out.push_str("{\\stylesheet");
        for (i, n) in NAMED.iter().enumerate() {
            let _ = write!(out, "{{\\s{i} {};}}", n.name);
        }
        out.push_str("}\n");
    }
    if !lists.is_empty() {
        out.push_str("{\\*\\listtable");
        for (i, &l) in lists.iter().enumerate() {
            let (nfc, marker) = list_code(l);
            let _ = write!(out, "{{\\list\\listtemplateid{}\\listhybrid", i + 1);
            for lvl in 0..9 {
                let _ = write!(out, "{{\\listlevel\\levelnfc{nfc}\\levelnfcn{nfc}\\leveljc0\\leveljcn0\\levelfollow0\\levelstartat1\\levelspace360\\levelindent0{{\\*\\levelmarker {marker}}}{{\\leveltext\\leveltemplateid{}\\'01\\uc0\\u8226 ;}}{{\\levelnumbers;}}\\fi-360\\li{}\\lin{}}}", (i + 1) * 100 + lvl + 1, 720 * (lvl + 1), 720 * (lvl + 1));
            }
            let _ = write!(out, "{{\\listname ;}}\\listid{}}}", i + 1);
        }
        out.push_str("}\n{\\*\\listoverridetable");
        for i in 0..lists.len() {
            let _ = write!(out, "{{\\listoverride\\listid{}\\listoverridecount0\\ls{}}}", i + 1, i + 1);
        }
        out.push_str("}\n");
    }
    let _ = writeln!(out, "\\paperw11900\\paperh16840\\margl1440\\margr1440\\vieww12000\\viewh15840\\viewkind{}{}", u8::from(view.page), if view.zoom != 100 { format!("\\viewscale{}", view.zoom) } else { String::new() });
    let mut cur = CharStyle { font: u16::MAX, size: 0, bold: false, italic: false, underline: false, strike: false, color: None, back: None };
    let mut first = true;
    let mut last_para: Option<ParaStyle> = None;
    for p in 0..doc.paras() {
        let ps = doc.para(p);
        if last_para.as_ref() != Some(ps) {
            out.push_str("\\pard");
            if ps.tabs.is_empty() {
                for k in 1..=12 {
                    let _ = write!(out, "\\tx{}", k * DEFAULT_TAB);
                }
            } else {
                for t in &ps.tabs {
                    let _ = write!(out, "\\tx{t}");
                }
            }
            let left = ps.indent();
            let fi = if ps.list != List::None { -360 } else { ps.first };
            if left != 0 {
                let _ = write!(out, "\\li{left}");
            }
            if fi != 0 {
                let _ = write!(out, "\\fi{fi}");
            }
            if ps.right != 0 {
                let _ = write!(out, "\\ri{}", ps.right);
            }
            if ps.list != List::None {
                let k = lists.iter().position(|&l| l == ps.list).unwrap_or(0) + 1;
                let _ = write!(out, "\\ls{k}\\ilvl{}", ps.level);
            }
            if ps.style != 0 {
                let _ = write!(out, "\\s{}", ps.style);
            }
            if ps.line != 240 {
                let _ = write!(out, "\\sl{}\\slmult1", ps.line);
            }
            if ps.before != 0 {
                let _ = write!(out, "\\sb{}", ps.before);
            }
            if ps.after != 0 {
                let _ = write!(out, "\\sa{}", ps.after);
            }
            out.push_str("\\pardirnatural\\partightenfactor0");
            match ps.align {
                Align::Left => out.push_str("\\ql"),
                Align::Center => out.push_str("\\qc"),
                Align::Right => out.push_str("\\qr"),
                Align::Justify => out.push_str("\\qj"),
            }
            out.push('\n');
            last_para = Some(ps.clone());
        }
        let (a, b) = (doc.para_start(p), doc.para_end(p));
        if ps.list != List::None {
            let marker = ps.list.marker(doc.list_number(p));
            out.push_str("{\\listtext\t");
            for c in marker.chars() {
                escape(&mut out, c);
            }
            out.push_str("\t}");
        }
        let mut runs = doc.runs(a, b);
        if runs.is_empty() || b < doc.len() {
            let id = if b < doc.len() { doc.attr(b) } else if a > 0 { doc.attr(a - 1) } else { doc.attr(0) };
            match runs.last() {
                Some(&(_, _, last)) if last == id => {}
                _ if b < doc.len() => runs.push((b, b, id)),
                _ => {}
            }
            if runs.is_empty() {
                runs.push((a, a, id));
            }
        }
        for (ra, rb, id) in runs {
            let s = doc.style(id);
            let mut ctl = String::new();
            if s.font != cur.font {
                let _ = write!(ctl, "\\f{}", fonts.iter().position(|&f| f == s.font).unwrap_or(0));
            }
            if s.size != cur.size {
                let _ = write!(ctl, "\\fs{}", s.size);
            }
            if s.bold != cur.bold || first {
                ctl.push_str(if s.bold { "\\b" } else { "\\b0" });
            }
            if s.italic != cur.italic || first {
                ctl.push_str(if s.italic { "\\i" } else { "\\i0" });
            }
            if s.underline != cur.underline {
                ctl.push_str(if s.underline { "\\ul" } else { "\\ulnone" });
            }
            if s.strike != cur.strike {
                ctl.push_str(if s.strike { "\\strike\\strikec0" } else { "\\strike0\\striked0" });
            }
            if s.color != cur.color || first {
                let k = s.color.and_then(|c| colors.iter().position(|&x| x == c)).map_or(0, |k| k + 1);
                let _ = write!(ctl, "\\cf{k}");
            }
            if s.back != cur.back {
                let k = s.back.and_then(|c| colors.iter().position(|&x| x == c)).map_or(0, |k| k + 1);
                let _ = write!(ctl, "\\cb{k}");
            }
            if !ctl.is_empty() {
                out.push_str(&ctl);
                out.push(' ');
            }
            cur = s;
            first = false;
            for &c in &doc.chars()[ra..rb] {
                escape(&mut out, c);
            }
        }
        if p + 1 < doc.paras() {
            out.push_str("\\\n");
        }
    }
    out.push_str("}\n");
    out
}

#[derive(Clone)]
struct State {
    style: CharStyle,
    skip_n: u32,
    uc: u32,
    dest: Dest,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Dest {
    Text,
    Skip,
    FontTable,
    ColorTable,
    StyleSheet,
    ListTable,
    ListOverride,
    LevelMarker,
}

pub struct Read {
    pub frag: Frag,
    pub page: bool,
    pub zoom: u16,
}

fn cp1252(b: u8) -> char {
    const HIGH: [u16; 32] = [
        0x20AC, 0xFFFD, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0xFFFD, 0x017D, 0xFFFD, 0xFFFD, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A,
        0x0153, 0xFFFD, 0x017E, 0x0178,
    ];
    if (0x80..0xA0).contains(&b) { char::from_u32(HIGH[(b - 0x80) as usize] as u32).unwrap_or('?') } else { b as char }
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    names: &'a mut Names,
    fonts: HashMap<i32, (u16, bool, bool)>,
    colors: Vec<Option<u32>>,
    color: (u32, u32, u32, bool),
    font_num: i32,
    font_name: String,
    styles: HashMap<i32, String>,
    style_num: i32,
    style_name: String,
    lists: HashMap<i32, List>,
    list_kind: List,
    list_seen: bool,
    levels: u32,
    marker: String,
    overrides: HashMap<i32, i32>,
    ov_list: i32,
    text: Vec<char>,
    attrs: Vec<CharStyle>,
    paras: Vec<ParaStyle>,
    para: ParaStyle,
    ls: i32,
    page: bool,
    zoom: u16,
    pending_surrogate: Option<u16>,
    default_font: i32,
    tabs_set: bool,
}

impl<'a> Reader<'a> {
    fn push(&mut self, st: &mut State, c: char) {
        if st.skip_n > 0 {
            st.skip_n -= 1;
            return;
        }
        match st.dest {
            Dest::Text => {
                if c == '\n' {
                    self.end_para(st);
                    return;
                }
                self.text.push(c);
                self.attrs.push(st.style);
            }
            Dest::FontTable => {
                if c == ';' {
                    self.finish_font();
                } else {
                    self.font_name.push(c);
                }
            }
            Dest::StyleSheet => {
                if c == ';' {
                    let name = std::mem::take(&mut self.style_name);
                    self.styles.insert(self.style_num, name.trim().to_string());
                } else {
                    self.style_name.push(c);
                }
            }
            Dest::LevelMarker => self.marker.push(c),
            Dest::ColorTable => {
                if c == ';' {
                    let (r, g, b, set) = self.color;
                    self.colors.push(if set { Some(r << 16 | g << 8 | b) } else { None });
                    self.color = (0, 0, 0, false);
                }
            }
            _ => {}
        }
    }

    fn finish_font(&mut self) {
        let raw = std::mem::take(&mut self.font_name);
        let mut name = raw.trim().to_string();
        let mut bold = false;
        let mut italic = false;
        for (suffix, b, i) in [("-BoldItalic", true, true), ("-BoldOblique", true, true), ("-Bold", true, false), ("-Italic", false, true), ("-Oblique", false, true), ("-Regular", false, false), ("-Roman", false, false), ("-Medium", false, false), ("-Light", false, false)] {
            if name.len() > suffix.len() && name.to_ascii_lowercase().ends_with(&suffix.to_ascii_lowercase()) {
                name.truncate(name.len() - suffix.len());
                bold = b;
                italic = i;
                break;
            }
        }
        let name = match name.as_str() {
            "Helvetica" | "HelveticaNeue" | "Helvetica Neue" | ".SFNS" | ".AppleSystemUIFont" | "ArialMT" | "Arial" | "Inter" => String::from(if name == "Inter" { "Inter" } else { name.trim_start_matches('.') }),
            _ => name,
        };
        let idx = if name.is_empty() { 0 } else { self.names.get(&name) };
        self.fonts.insert(self.font_num, (idx, bold, italic));
    }

    fn end_para(&mut self, st: &State) {
        self.text.push('\n');
        self.attrs.push(st.style);
        self.paras.push(self.finish_para());
    }

    fn finish_para(&self) -> ParaStyle {
        let mut p = self.para.clone();
        if self.ls > 0 {
            let id = self.overrides.get(&self.ls).copied().unwrap_or(self.ls);
            p.list = self.lists.get(&id).copied().unwrap_or(List::Bullet);
            p.left = (p.left - LIST_INDENT * (p.level as i32 + 1)).max(0);
            p.first = 0;
        } else {
            p.level = 0;
        }
        let defaults: Vec<i32> = (1..=12).map(|k| k * DEFAULT_TAB).collect();
        if p.tabs == defaults {
            p.tabs.clear();
        }
        p
    }

    fn reset_para(&mut self) {
        self.para = ParaStyle::default();
        self.ls = 0;
        self.tabs_set = false;
    }

    fn word(&mut self, st: &mut State, w: &str, n: Option<i32>) {
        let v = n.unwrap_or(1);
        let on = n != Some(0);
        if st.dest == Dest::Skip {
            return;
        }
        match w {
            "fonttbl" => st.dest = Dest::FontTable,
            "colortbl" => {
                st.dest = Dest::ColorTable;
                self.colors.clear();
            }
            "stylesheet" => st.dest = Dest::StyleSheet,
            "listtable" => st.dest = Dest::ListTable,
            "listoverridetable" => st.dest = Dest::ListOverride,
            "info" | "pict" | "header" | "footer" | "headerl" | "headerr" | "footerl" | "footerr" | "object" | "listtext" | "pntext" | "fldinst" | "themedata" | "colorschememapping" | "latentstyles" | "datastore" | "xmlnstbl" | "nonshppict" | "shp" | "expandedcolortbl" | "listname" | "leveltext" | "levelnumbers" | "generator" | "rsidtbl" | "mmathPr" | "pgdsctbl" => st.dest = Dest::Skip,
            "levelmarker" => {
                st.dest = Dest::LevelMarker;
                self.marker.clear();
            }
            _ if st.dest == Dest::FontTable => match w {
                "f" => {
                    if !self.font_name.trim().is_empty() {
                        self.finish_font();
                    }
                    self.font_num = v;
                    self.font_name.clear();
                }
                _ => {}
            },
            _ if st.dest == Dest::ColorTable => match w {
                "red" => self.color = (v.clamp(0, 255) as u32, self.color.1, self.color.2, true),
                "green" => self.color = (self.color.0, v.clamp(0, 255) as u32, self.color.2, true),
                "blue" => self.color = (self.color.0, self.color.1, v.clamp(0, 255) as u32, true),
                _ => {}
            },
            _ if st.dest == Dest::StyleSheet => {
                if w == "s" {
                    self.style_num = v;
                    self.style_name.clear();
                }
            }
            _ if st.dest == Dest::ListTable => match w {
                "list" => {
                    self.list_kind = List::Bullet;
                    self.list_seen = false;
                    self.levels = 0;
                }
                "listlevel" => self.levels += 1,
                "levelnfc" if !self.list_seen && self.levels <= 1 => {
                    self.list_kind = match v {
                        0 => List::Decimal,
                        1 => List::UpperRoman,
                        2 => List::LowerRoman,
                        3 => List::UpperAlpha,
                        4 => List::LowerAlpha,
                        _ => List::Bullet,
                    };
                }
                "listid" => {
                    self.lists.insert(v, self.list_kind);
                }
                _ => {}
            },
            _ if st.dest == Dest::ListOverride => match w {
                "listid" => self.ov_list = v,
                "ls" => {
                    self.overrides.insert(v, self.ov_list);
                }
                _ => {}
            },
            _ if st.dest == Dest::Text => self.text_word(st, w, n, v, on),
            _ => {}
        }
    }

    fn text_word(&mut self, st: &mut State, w: &str, n: Option<i32>, v: i32, on: bool) {
        match w {
            "par" => self.end_para(st),
            "line" => self.push(st, LINE_BREAK),
            "page" => self.push(st, PAGE_BREAK),
            "tab" => self.push(st, '\t'),
            "emdash" => self.push(st, '\u{2014}'),
            "endash" => self.push(st, '\u{2013}'),
            "bullet" => self.push(st, '\u{2022}'),
            "lquote" => self.push(st, '\u{2018}'),
            "rquote" => self.push(st, '\u{2019}'),
            "ldblquote" => self.push(st, '\u{201C}'),
            "rdblquote" => self.push(st, '\u{201D}'),
            "u" => {
                let mut code = if v < 0 { (v + 65536) as u32 } else { v as u32 };
                if (0xD800..0xDC00).contains(&code) {
                    self.pending_surrogate = Some(code as u16);
                    code = 0;
                } else if (0xDC00..0xE000).contains(&code) {
                    code = match self.pending_surrogate.take() {
                        Some(hi) => 0x10000 + ((hi as u32 - 0xD800) << 10) + (code - 0xDC00),
                        None => 0,
                    };
                }
                st.skip_n = 0;
                if let Some(c) = char::from_u32(code).filter(|_| code != 0) {
                    self.push(st, c);
                }
                st.skip_n = st.uc;
            }
            "uc" => st.uc = v.clamp(0, 8) as u32,
            "plain" => st.style = self.default_style(),
            "f" => {
                if let Some(&(idx, b, i)) = self.fonts.get(&v) {
                    st.style.font = idx;
                    if b {
                        st.style.bold = true;
                    }
                    if i {
                        st.style.italic = true;
                    }
                }
            }
            "fs" => st.style.size = v.clamp(2, 2000) as u16,
            "b" => st.style.bold = on,
            "i" => st.style.italic = on,
            "ul" | "uld" | "uldb" | "ulth" | "ulw" | "uldash" | "ulwave" => st.style.underline = on,
            "ulnone" => st.style.underline = false,
            "strike" | "striked" => st.style.strike = on,
            "cf" => st.style.color = self.colors.get(v.max(0) as usize).copied().flatten(),
            "cb" | "highlight" | "chcbpat" => st.style.back = if v <= 0 { None } else { self.colors.get(v as usize).copied().flatten().filter(|&c| c & 0xFF_FFFF != 0xFF_FFFF) },
            "pard" => self.reset_para(),
            "ql" => self.para.align = Align::Left,
            "qc" => self.para.align = Align::Center,
            "qr" => self.para.align = Align::Right,
            "qj" => self.para.align = Align::Justify,
            "li" => self.para.left = v,
            "fi" => self.para.first = v,
            "ri" => self.para.right = v,
            "sb" => self.para.before = v.clamp(0, 30000) as u16,
            "sa" => self.para.after = v.clamp(0, 30000) as u16,
            "sl" => self.para.line = if n.is_some() && v > 0 { v.clamp(60, 2400) as u16 } else { 240 },
            "tx" => {
                if !self.tabs_set {
                    self.para.tabs.clear();
                    self.tabs_set = true;
                }
                if !self.para.tabs.contains(&v) {
                    self.para.tabs.push(v);
                    self.para.tabs.sort_unstable();
                }
            }
            "ls" => self.ls = v,
            "ilvl" => self.para.level = v.clamp(0, 8) as u8,
            "s" => {
                let name = self.styles.get(&v).cloned().unwrap_or_default();
                self.para.style = NAMED.iter().position(|nm| nm.name.eq_ignore_ascii_case(&name)).unwrap_or(0) as u8;
            }
            "viewkind" => self.page = v == 1,
            "viewscale" => self.zoom = v.clamp(25, 400) as u16,
            "deff" => self.default_font = v,
            _ => {}
        }
    }

    fn default_style(&self) -> CharStyle {
        let mut s = CharStyle::RICH;
        if let Some(&(idx, _, _)) = self.fonts.get(&self.default_font) {
            s.font = idx;
        }
        s
    }
}

pub fn read(data: &[u8], names: &mut Names) -> Read {
    let mut r = Reader {
        data,
        at: 0,
        names,
        fonts: HashMap::new(),
        colors: vec![None],
        color: (0, 0, 0, false),
        font_num: 0,
        font_name: String::new(),
        styles: HashMap::new(),
        style_num: 0,
        style_name: String::new(),
        lists: HashMap::new(),
        list_kind: List::Bullet,
        list_seen: false,
        levels: 0,
        marker: String::new(),
        overrides: HashMap::new(),
        ov_list: 0,
        text: Vec::new(),
        attrs: Vec::new(),
        paras: Vec::new(),
        para: ParaStyle::default(),
        ls: 0,
        page: false,
        zoom: 100,
        pending_surrogate: None,
        default_font: 0,
        tabs_set: false,
    };
    let mut stack: Vec<State> = Vec::new();
    let mut st = State { style: CharStyle::RICH, skip_n: 0, uc: 1, dest: Dest::Text };
    let mut started = false;
    while r.at < r.data.len() {
        let b = r.data[r.at];
        r.at += 1;
        match b {
            b'{' => {
                stack.push(st.clone());
                st.skip_n = 0;
                continue;
            }
            b'}' => {
                if st.dest == Dest::FontTable && !r.font_name.trim().is_empty() {
                    r.finish_font();
                }
                if st.dest == Dest::LevelMarker {
                    let m = r.marker.to_ascii_lowercase();
                    let kind = if m.contains("hyphen") || m.contains("dash") {
                        Some(List::Hyphen)
                    } else if m.contains("decimal") {
                        Some(List::Decimal)
                    } else if m.contains("lower-alpha") || m.contains("lower-latin") {
                        Some(List::LowerAlpha)
                    } else if m.contains("upper-alpha") || m.contains("upper-latin") {
                        Some(List::UpperAlpha)
                    } else if m.contains("lower-roman") {
                        Some(List::LowerRoman)
                    } else if m.contains("upper-roman") {
                        Some(List::UpperRoman)
                    } else if m.contains("disc") || m.contains("circle") || m.contains("square") || m.contains("check") || m.contains("diamond") {
                        Some(List::Bullet)
                    } else {
                        None
                    };
                    if let Some(k) = kind
                        && !r.list_seen
                        && r.levels <= 1
                    {
                        r.list_kind = k;
                        r.list_seen = true;
                    }
                }
                match stack.pop() {
                    Some(prev) => st = prev,
                    None => break,
                }
                if stack.is_empty() && started {
                    break;
                }
                continue;
            }
            b'\\' => {
                let Some(&c) = r.data.get(r.at) else { break };
                if c.is_ascii_alphabetic() {
                    let s0 = r.at;
                    while r.at < r.data.len() && r.data[r.at].is_ascii_alphabetic() && r.at - s0 < 32 {
                        r.at += 1;
                    }
                    let word = std::str::from_utf8(&r.data[s0..r.at]).unwrap_or("").to_string();
                    let ns = r.at;
                    if r.at < r.data.len() && r.data[r.at] == b'-' {
                        r.at += 1;
                    }
                    while r.at < r.data.len() && r.data[r.at].is_ascii_digit() && r.at - ns < 10 {
                        r.at += 1;
                    }
                    let num = std::str::from_utf8(&r.data[ns..r.at]).ok().and_then(|s| s.parse::<i64>().ok()).map(|v| v.clamp(i32::MIN as i64, i32::MAX as i64) as i32);
                    if r.at < r.data.len() && r.data[r.at] == b' ' {
                        r.at += 1;
                    }
                    if word == "rtf" {
                        started = true;
                    }
                    if st.skip_n > 0 && word != "u" {
                        st.skip_n -= 1;
                    } else {
                        r.word(&mut st, &word, num);
                    }
                } else {
                    r.at += 1;
                    match c {
                        b'\'' => {
                            let h = r.data.get(r.at..r.at + 2).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                            r.at += 2;
                            if let Some(h) = h {
                                r.push(&mut st, cp1252(h));
                            }
                        }
                        b'*' => {
                            let rest = std::str::from_utf8(&r.data[r.at..r.data.len().min(r.at + 24)]).unwrap_or("");
                            let rest = rest.trim_start();
                            if !["\\listtable", "\\listoverridetable", "\\levelmarker"].iter().any(|k| rest.starts_with(k)) {
                                st.dest = Dest::Skip;
                            }
                        }
                        b'\\' | b'{' | b'}' => r.push(&mut st, c as char),
                        b'~' => r.push(&mut st, '\u{a0}'),
                        b'_' => r.push(&mut st, '\u{2011}'),
                        b'-' => {}
                        b'\n' | b'\r' => {
                            if st.dest == Dest::Text {
                                r.end_para(&st);
                            }
                        }
                        b'\t' => r.push(&mut st, '\t'),
                        _ => {}
                    }
                }
            }
            b'\r' | b'\n' => {}
            _ => {
                if st.dest == Dest::Text && !started {
                    continue;
                }
                if b < 0x80 {
                    r.push(&mut st, b as char);
                } else {
                    let start = r.at - 1;
                    let len = match b {
                        0xC0..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        0xF0..=0xF7 => 4,
                        _ => 1,
                    };
                    match std::str::from_utf8(r.data.get(start..start + len).unwrap_or(&[])) {
                        Ok(s) if len > 1 => {
                            r.at = start + len;
                            for c in s.chars() {
                                r.push(&mut st, c);
                            }
                        }
                        _ => r.push(&mut st, cp1252(b)),
                    }
                }
            }
        }
    }
    let last = r.finish_para();
    r.paras.push(last);
    let n = r.text.iter().filter(|&&c| c == '\n').count() + 1;
    r.paras.truncate(n);
    Read { frag: Frag { text: r.text, attrs: r.attrs, paras: r.paras }, page: r.page, zoom: r.zoom }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Doc;

    fn round(doc: &Doc) -> (Doc, String) {
        let mut names = Names::new();
        let rtf = write(doc, &names, &View { page: false, zoom: 100 });
        let r = read(rtf.as_bytes(), &mut names);
        let mut d = Doc::new(true);
        d.load(r.frag);
        (d, rtf)
    }

    fn same(a: &Doc, b: &Doc) {
        assert_eq!(a.all_text(), b.all_text());
        assert_eq!(a.paras(), b.paras());
        for i in 0..a.len() {
            assert_eq!(a.style_at(i), b.style_at(i), "style at {i} ({:?})", a.char_at(i));
        }
        for p in 0..a.paras() {
            assert_eq!(a.para(p), b.para(p), "paragraph {p}");
        }
    }

    #[test]
    fn plain_round_trip() {
        let d = Doc::from_plain("Hello {world} \\ back\nsecond line\n\nfourth\twith tab", true);
        let (e, rtf) = round(&d);
        assert!(rtf.starts_with("{\\rtf1"));
        assert!(rtf.contains("Hello \\{world\\} \\\\ back"));
        same(&d, &e);
    }

    #[test]
    fn styled_round_trip() {
        let mut d = Doc::from_plain("Title line\nSome bold and italic text\nCentred red\nhighlight and strike\n\u{2022} unicode \u{e9}\u{1F600} done", true);
        d.restyle(0, 10, &|s| {
            s.size = 48;
            s.bold = true;
        });
        d.restyle(16, 20, &|s| s.bold = true);
        d.restyle(25, 31, &|s| s.italic = true);
        d.restyle(11, 15, &|s| s.underline = true);
        d.restyle(37, 48, &|s| s.color = Some(0xFF0000));
        d.restyle(49, 58, &|s| s.back = Some(0xFFFF00));
        d.restyle(63, 69, &|s| s.strike = true);
        d.restyle(70, 80, &|s| s.font = 4);
        d.repara(0, 1, &|p| p.style = 1);
        d.repara(2, 3, &|p| {
            p.align = Align::Center;
            p.line = 360;
            p.before = 240;
            p.after = 120;
        });
        d.repara(3, 4, &|p| {
            p.tabs = vec![1000, 3000];
            p.left = 400;
            p.first = -200;
            p.right = 100;
            p.align = Align::Justify;
        });
        let (e, _) = round(&d);
        same(&d, &e);
    }

    #[test]
    fn lists_round_trip() {
        let mut d = Doc::from_plain("Shopping\nmilk\neggs\nbread\nsteps\none\ntwo", true);
        d.repara(1, 4, &|p| p.list = List::Bullet);
        d.repara(5, 7, &|p| p.list = List::Decimal);
        d.repara(6, 7, &|p| p.level = 1);
        let (e, rtf) = round(&d);
        assert!(rtf.contains("\\ls1\\ilvl0"));
        same(&d, &e);
    }

    #[test]
    fn breaks_round_trip() {
        let d = Doc::from_plain("one\u{2028}two\u{c}three", true);
        let (e, rtf) = round(&d);
        assert!(rtf.contains("\\line") && rtf.contains("\\page"));
        same(&d, &e);
    }

    #[test]
    fn empty_and_trailing() {
        for t in ["", "\n", "a\n", "\n\nb"] {
            let d = Doc::from_plain(t, true);
            let (e, _) = round(&d);
            same(&d, &e);
        }
    }

    #[test]
    fn reads_cocoa_rtf() {
        let src = [
            r#"{\rtf1\ansi\ansicpg1252\cocoartf2761"#,
            r#"\cocoatextscaling0\cocoaplatform0{\fonttbl\f0\fswiss\fcharset0 Helvetica;\f1\fswiss\fcharset0 Helvetica-Bold;\f2\fnil\fcharset0 Menlo-Regular;}"#,
            r#"{\colortbl;\red255\green255\blue255;\red251\green2\blue7;}"#,
            r#"{\*\expandedcolortbl;;\cssrgb\c100000\c14913\c0;}"#,
            r#"{\*\listtable{\list\listtemplateid1\listhybrid{\listlevel\levelnfc23\levelnfcn23\leveljc0\leveljcn0\levelfollow0\levelstartat1\levelspace360\levelindent0{\*\levelmarker \{disc\}}{\leveltext\leveltemplateid1\'01\uc0\U8226 ;}{\levelnumbers;}\fi-360\li720\lin720 }{\listname ;}\listid1}}"#,
            r#"{\*\listoverridetable{\listoverride\listid1\listoverridecount0\ls1}}"#,
            r#"\paperw11900\paperh16840\margl1440\margr1440\vieww11520\viewh8400\viewkind0"#,
            r#"\pard\tx560\tx1120\tx1680\tx2240\tx2800\tx3360\tx3920\tx4480\tx5040\tx5600\tx6160\tx6720\pardirnatural\partightenfactor0"#,
            r#""#,
            r#"\f0\fs24 \cf0 Plain ~"#,
            r#"\f1\b bold"#,
            r#"\f0\b0  and \cf2 red\cf0  caf\'e9 \uc0\U8364 \"#,
            r#"\pard\tx220\tx720\pardeftab720\li720\fi-720\pardirnatural\partightenfactor0"#,
            r#"\ls1\ilvl0{\listtext	\uc0\U8226 	}item one\"#,
            r#"{\listtext	\uc0\U8226 	}item two\"#,
            r#"\pard\pardirnatural\qc\partightenfactor0"#,
            r#""#,
            r#"\f2\fs22 \cf0 code}"#,
        ]
        .join("\n")
        .replace("~", "")
        .replace("\\U", "\\u");
        let mut names = Names::new();
        let r = read(src.as_bytes(), &mut names);
        let mut d = Doc::new(true);
        d.load(r.frag);
        assert_eq!(d.all_text(), "Plain bold and red caf\u{e9} \u{20ac}\nitem one\nitem two\ncode");
        assert!(d.style_at(6).bold);
        assert_eq!(names.name(d.style_at(6).font), "Helvetica");
        assert!(!d.style_at(11).bold);
        assert_eq!(d.style_at(15).color, Some(0xFB0207));
        assert_eq!(d.para(1).list, List::Bullet);
        assert_eq!(d.para(2).list, List::Bullet);
        assert_eq!(d.para(1).left, 0);
        assert_eq!(d.para(3).align, Align::Center);
        assert_eq!(d.para(3).list, List::None);
        assert_eq!(family_of(names.name(d.style_at(d.len() - 1).font)), 1);
        assert!(d.para(0).tabs.is_empty());
    }

    #[test]
    fn detects_rtf() {
        assert!(is_rtf(b"  {\\rtf1\\ansi}"));
        assert!(!is_rtf(b"hello"));
    }
}
