use std::collections::HashMap;

pub const TWIPS: f32 = 20.0;
pub const DEFAULT_TAB: i32 = 560;
pub const LIST_INDENT: i32 = 720;
pub const UNDO_MAX: usize = 400;
pub const UNDO_CHARS: usize = 4 << 20;
pub const PAGE_BREAK: char = '\u{c}';
pub const LINE_BREAK: char = '\u{2028}';

pub const FONT_UI: u16 = 0;
pub const FONT_MONO: u16 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct CharStyle {
    pub font: u16,
    pub size: u16,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub color: Option<u32>,
    pub back: Option<u32>,
}

impl CharStyle {
    pub const RICH: CharStyle = CharStyle { font: FONT_UI, size: 24, bold: false, italic: false, underline: false, strike: false, color: None, back: None };
    pub const PLAIN: CharStyle = CharStyle { font: FONT_MONO, size: 22, ..CharStyle::RICH };

    pub fn points(&self) -> f32 {
        self.size as f32 / 2.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum List {
    None,
    Bullet,
    Hyphen,
    Decimal,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
}

impl List {
    pub const ALL: [List; 8] = [List::None, List::Bullet, List::Hyphen, List::Decimal, List::LowerAlpha, List::UpperAlpha, List::LowerRoman, List::UpperRoman];

    pub fn numbered(self) -> bool {
        !matches!(self, List::None | List::Bullet | List::Hyphen)
    }

    pub fn marker(self, n: usize) -> String {
        match self {
            List::None => String::new(),
            List::Bullet => String::from("\u{2022}"),
            List::Hyphen => String::from("\u{2013}"),
            List::Decimal => format!("{n}."),
            List::LowerAlpha => format!("{}.", alpha(n)),
            List::UpperAlpha => format!("{}.", alpha(n).to_uppercase()),
            List::LowerRoman => format!("{}.", roman(n)),
            List::UpperRoman => format!("{}.", roman(n).to_uppercase()),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            List::None => "None",
            List::Bullet => "\u{2022}  Bullet",
            List::Hyphen => "\u{2013}  Hyphen",
            List::Decimal => "1. 2. 3.",
            List::LowerAlpha => "a. b. c.",
            List::UpperAlpha => "A. B. C.",
            List::LowerRoman => "i. ii. iii.",
            List::UpperRoman => "I. II. III.",
        }
    }
}

fn alpha(mut n: usize) -> String {
    let mut s = Vec::new();
    while n > 0 {
        n -= 1;
        s.push((b'a' + (n % 26) as u8) as char);
        n /= 26;
    }
    s.iter().rev().collect()
}

fn roman(mut n: usize) -> String {
    const T: [(usize, &str); 13] = [(1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")];
    let mut s = String::new();
    for (v, r) in T {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct ParaStyle {
    pub align: Align,
    pub line: u16,
    pub before: u16,
    pub after: u16,
    pub left: i32,
    pub first: i32,
    pub right: i32,
    pub tabs: Vec<i32>,
    pub list: List,
    pub level: u8,
    pub style: u8,
}

impl Default for ParaStyle {
    fn default() -> Self {
        ParaStyle { align: Align::Left, line: 240, before: 0, after: 0, left: 0, first: 0, right: 0, tabs: Vec::new(), list: List::None, level: 0, style: 0 }
    }
}

impl ParaStyle {
    pub fn indent(&self) -> i32 {
        if self.list == List::None { self.left } else { self.left + LIST_INDENT * (self.level as i32 + 1) }
    }

    pub fn first_indent(&self) -> i32 {
        if self.list == List::None { self.left + self.first } else { self.indent() }
    }

    pub fn next_tab(&self, x: i32) -> i32 {
        if let Some(&t) = self.tabs.iter().find(|&&t| t > x) {
            return t;
        }
        let last = self.tabs.last().copied().unwrap_or(0).max(0);
        let base = if x < last { last } else { x };
        (base / DEFAULT_TAB + 1) * DEFAULT_TAB
    }
}

pub struct Named {
    pub name: &'static str,
    pub style: CharStyle,
}

pub const NAMED: [Named; 6] = [
    Named { name: "Body", style: CharStyle::RICH },
    Named { name: "Title", style: CharStyle { size: 48, bold: true, ..CharStyle::RICH } },
    Named { name: "Heading", style: CharStyle { size: 36, bold: true, ..CharStyle::RICH } },
    Named { name: "Subheading", style: CharStyle { size: 28, bold: true, ..CharStyle::RICH } },
    Named { name: "Caption", style: CharStyle { size: 20, ..CharStyle::RICH } },
    Named { name: "Monospaced", style: CharStyle { font: FONT_MONO, size: 22, ..CharStyle::RICH } },
];

#[derive(Clone, Debug, PartialEq)]
pub struct Frag {
    pub text: Vec<char>,
    pub attrs: Vec<CharStyle>,
    pub paras: Vec<ParaStyle>,
}

impl Frag {
    pub fn plain(s: &str, style: CharStyle, para: &ParaStyle) -> Frag {
        let text: Vec<char> = s.chars().map(|c| if c == '\r' { '\n' } else { c }).collect();
        let n = text.iter().filter(|&&c| c == '\n').count();
        Frag { attrs: vec![style; text.len()], paras: vec![para.clone(); n + 1], text }
    }

    pub fn string(&self) -> String {
        self.text.iter().collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub text: Vec<char>,
    pub attrs: Vec<u16>,
    pub paras: Vec<ParaStyle>,
}

impl Block {
    fn chars(&self) -> usize {
        self.text.len() + self.paras.len() * 8
    }
}

pub struct Change {
    pub p: usize,
    pub old: Block,
    pub new_n: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Sel {
    pub anchor: usize,
    pub caret: usize,
}

impl Sel {
    pub fn at(i: usize) -> Sel {
        Sel { anchor: i, caret: i }
    }

    pub fn range(&self) -> (usize, usize) {
        (self.anchor.min(self.caret), self.anchor.max(self.caret))
    }

    pub fn empty(&self) -> bool {
        self.anchor == self.caret
    }
}

pub struct Doc {
    text: Vec<char>,
    attrs: Vec<u16>,
    styles: Vec<CharStyle>,
    index: HashMap<CharStyle, u16>,
    paras: Vec<ParaStyle>,
    starts: Vec<usize>,
    pub rich: bool,
}

impl Doc {
    pub fn new(rich: bool) -> Doc {
        let mut d = Doc { text: Vec::new(), attrs: Vec::new(), styles: Vec::new(), index: HashMap::new(), paras: vec![ParaStyle::default()], starts: vec![0], rich };
        d.intern(if rich { CharStyle::RICH } else { CharStyle::PLAIN });
        d
    }

    pub fn from_plain(s: &str, rich: bool) -> Doc {
        let mut d = Doc::new(rich);
        let style = if rich { CharStyle::RICH } else { CharStyle::PLAIN };
        let f = Frag::plain(&s.replace("\r\n", "\n"), style, &ParaStyle::default());
        d.load(f);
        d
    }

    pub fn load(&mut self, f: Frag) {
        let n = f.text.iter().filter(|&&c| c == '\n').count() + 1;
        let mut paras = f.paras;
        paras.resize(n, paras.last().cloned().unwrap_or_default());
        self.attrs = f.attrs.iter().map(|s| self.intern(*s)).collect();
        self.text = f.text;
        self.paras = paras;
        self.reindex();
    }

    pub fn intern(&mut self, s: CharStyle) -> u16 {
        if let Some(&i) = self.index.get(&s) {
            return i;
        }
        let i = self.styles.len().min(u16::MAX as usize) as u16;
        if (i as usize) < self.styles.len() {
            return 0;
        }
        self.styles.push(s);
        self.index.insert(s, i);
        i
    }

    fn reindex(&mut self) {
        self.starts.clear();
        self.starts.push(0);
        for (i, &c) in self.text.iter().enumerate() {
            if c == '\n' {
                self.starts.push(i + 1);
            }
        }
        debug_assert_eq!(self.starts.len(), self.paras.len());
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn chars(&self) -> &[char] {
        &self.text
    }

    pub fn char_at(&self, i: usize) -> char {
        self.text.get(i).copied().unwrap_or('\n')
    }

    pub fn attr(&self, i: usize) -> u16 {
        self.attrs.get(i).copied().unwrap_or(0)
    }

    pub fn attrs(&self) -> &[u16] {
        &self.attrs
    }

    pub fn style(&self, id: u16) -> CharStyle {
        self.styles.get(id as usize).copied().unwrap_or(CharStyle::RICH)
    }

    pub fn style_at(&self, i: usize) -> CharStyle {
        self.style(self.attr(i))
    }

    pub fn paras(&self) -> usize {
        self.paras.len()
    }

    pub fn para(&self, p: usize) -> &ParaStyle {
        &self.paras[p.min(self.paras.len() - 1)]
    }

    pub fn para_start(&self, p: usize) -> usize {
        self.starts.get(p).copied().unwrap_or(self.text.len())
    }

    pub fn para_end(&self, p: usize) -> usize {
        self.starts.get(p + 1).map_or(self.text.len(), |s| s - 1)
    }

    pub fn para_of(&self, i: usize) -> usize {
        match self.starts.binary_search(&i) {
            Ok(p) => p,
            Err(p) => p - 1,
        }
    }

    pub fn string(&self, a: usize, b: usize) -> String {
        self.text[a.min(self.len())..b.min(self.len())].iter().collect()
    }

    pub fn all_text(&self) -> String {
        self.text.iter().collect()
    }

    pub fn frag(&self, a: usize, b: usize) -> Frag {
        let (a, b) = (a.min(self.len()), b.min(self.len()));
        let (p, q) = (self.para_of(a), self.para_of(b));
        Frag { text: self.text[a..b].to_vec(), attrs: self.attrs[a..b].iter().map(|&i| self.style(i)).collect(), paras: self.paras[p..=q].to_vec() }
    }

    fn region_end(&self, q: usize) -> usize {
        if q >= self.paras.len() { self.text.len() } else { self.starts[q] }
    }

    pub fn block(&self, p: usize, q: usize) -> Block {
        let (a, b) = (self.starts[p], self.region_end(q));
        Block { text: self.text[a..b].to_vec(), attrs: self.attrs[a..b].to_vec(), paras: self.paras[p..q].to_vec() }
    }

    pub fn splice(&mut self, p: usize, n: usize, block: &Block) {
        let q = p + n;
        let (a, b) = (self.starts[p], self.region_end(q));
        self.text.splice(a..b, block.text.iter().copied());
        self.attrs.splice(a..b, block.attrs.iter().copied());
        self.paras.splice(p..q, block.paras.iter().cloned());
        self.reindex();
    }

    pub fn replace(&mut self, a: usize, b: usize, frag: &Frag) -> Change {
        let (a, b) = (a.min(self.len()), b.min(self.len()).max(a.min(self.len())));
        let p = self.para_of(a);
        let q = self.para_of(b) + 1;
        let old = self.block(p, q);
        let start = self.starts[p];
        let end = self.region_end(q);
        let at_end = q >= self.paras.len();
        let mut text: Vec<char> = Vec::with_capacity(end - start - (b - a) + frag.text.len());
        let mut attrs: Vec<u16> = Vec::with_capacity(text.capacity());
        let mut src: Vec<ParaStyle> = Vec::new();
        let mut firsts: Vec<Option<ParaStyle>> = vec![None];
        let push = |c: char, at: u16, ps: &ParaStyle, text: &mut Vec<char>, attrs: &mut Vec<u16>, firsts: &mut Vec<Option<ParaStyle>>| {
            if let Some(slot) = firsts.last_mut()
                && slot.is_none()
            {
                *slot = Some(ps.clone());
            }
            text.push(c);
            attrs.push(at);
            if c == '\n' {
                firsts.push(None);
            }
        };
        let first_para = self.paras[p].clone();
        for i in start..a {
            push(self.text[i], self.attrs[i], &first_para, &mut text, &mut attrs, &mut firsts);
        }
        let ids: Vec<u16> = frag.attrs.iter().map(|s| self.intern(*s)).collect();
        let mut j = 0;
        for (k, &c) in frag.text.iter().enumerate() {
            let ps = frag.paras.get(j).or(frag.paras.last()).cloned().unwrap_or_else(|| first_para.clone());
            push(c, ids.get(k).copied().unwrap_or(0), &ps, &mut text, &mut attrs, &mut firsts);
            if c == '\n' {
                j += 1;
            }
        }
        let last_para = self.paras[q - 1].clone();
        for i in b..end {
            push(self.text[i], self.attrs[i], &last_para, &mut text, &mut attrs, &mut firsts);
        }
        src.extend(firsts.iter().enumerate().filter_map(|(k, f)| {
            let last = k + 1 == firsts.len();
            if last && !at_end {
                return None;
            }
            Some(match f {
                Some(s) => s.clone(),
                None if b == end && !frag.text.is_empty() => frag.paras.last().cloned().unwrap_or_else(|| last_para.clone()),
                None => last_para.clone(),
            })
        }));
        let block = Block { text, attrs, paras: src };
        let new_n = block.paras.len();
        self.splice(p, q - p, &block);
        Change { p, old, new_n }
    }

    pub fn restyle(&mut self, a: usize, b: usize, f: &dyn Fn(&mut CharStyle)) -> Change {
        let (p, q) = (self.para_of(a), self.para_of(b) + 1);
        let old = self.block(p, q);
        for i in a..b.min(self.len()) {
            let mut s = self.style(self.attrs[i]);
            f(&mut s);
            self.attrs[i] = self.intern(s);
        }
        Change { p, old, new_n: q - p }
    }

    pub fn repara(&mut self, p: usize, q: usize, f: &dyn Fn(&mut ParaStyle)) -> Change {
        let old = self.block(p, q);
        for ps in &mut self.paras[p..q] {
            f(ps);
        }
        Change { p, old, new_n: q - p }
    }

    pub fn whole(&self) -> Block {
        self.block(0, self.paras.len())
    }

    pub fn flatten(&mut self, style: CharStyle) -> Change {
        let old = self.whole();
        let id = self.intern(style);
        self.attrs.iter_mut().for_each(|a| *a = id);
        self.paras.iter_mut().for_each(|p| *p = ParaStyle::default());
        Change { p: 0, old, new_n: self.paras.len() }
    }

    pub fn runs(&self, a: usize, b: usize) -> Vec<(usize, usize, u16)> {
        let mut out = Vec::new();
        let mut i = a;
        while i < b {
            let id = self.attrs[i];
            let mut j = i + 1;
            while j < b && self.attrs[j] == id {
                j += 1;
            }
            out.push((i, j, id));
            i = j;
        }
        out
    }

    pub fn list_number(&self, p: usize) -> usize {
        let ps = &self.paras[p];
        let mut n = 1;
        let mut k = p;
        while k > 0 {
            k -= 1;
            let o = &self.paras[k];
            if o.list == List::None {
                break;
            }
            if o.level < ps.level {
                break;
            }
            if o.level == ps.level {
                if o.list != ps.list {
                    break;
                }
                n += 1;
            }
        }
        n
    }
}

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '\''
}

pub fn word_left(t: &[char], i: usize) -> usize {
    let mut j = i.min(t.len());
    while j > 0 && !is_word(t[j - 1]) {
        j -= 1;
    }
    while j > 0 && is_word(t[j - 1]) {
        j -= 1;
    }
    j
}

pub fn word_right(t: &[char], i: usize) -> usize {
    let mut j = i.min(t.len());
    while j < t.len() && !is_word(t[j]) {
        j += 1;
    }
    while j < t.len() && is_word(t[j]) {
        j += 1;
    }
    j
}

pub fn word_at(t: &[char], i: usize) -> (usize, usize) {
    let i = i.min(t.len());
    let probe = if i < t.len() && is_word(t[i]) { Some(i) } else if i > 0 && is_word(t[i - 1]) { Some(i - 1) } else { None };
    match probe {
        Some(k) => {
            let mut a = k;
            while a > 0 && is_word(t[a - 1]) {
                a -= 1;
            }
            let mut b = k;
            while b < t.len() && is_word(t[b]) {
                b += 1;
            }
            (a, b)
        }
        None if i < t.len() && t[i] != '\n' => (i, i + 1),
        None => (i, i),
    }
}

pub fn words(t: &[char]) -> usize {
    let mut n = 0;
    let mut inside = false;
    for &c in t {
        let w = !c.is_whitespace() && c != LINE_BREAK && c != PAGE_BREAK;
        if w && !inside {
            n += 1;
        }
        inside = w;
    }
    n
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

pub fn find_all(t: &[char], q: &[char], case: bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if q.is_empty() || q.len() > t.len() {
        return out;
    }
    let ql: Vec<char> = if case { q.to_vec() } else { q.iter().map(|&c| fold(c)).collect() };
    let mut i = 0;
    while i + q.len() <= t.len() {
        let hit = (0..q.len()).all(|k| if case { t[i + k] == ql[k] } else { fold(t[i + k]) == ql[k] });
        if hit {
            out.push((i, i + q.len()));
            i += q.len();
        } else {
            i += 1;
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Typing,
    Delete,
    Other,
}

pub struct Record {
    pub p: usize,
    pub old: Block,
    pub new_n: usize,
    pub before: Sel,
    pub after: Sel,
    pub name: &'static str,
    pub kind: Kind,
    pub rich: Option<bool>,
    pub id: u64,
}

#[derive(Default)]
pub struct History {
    undo: Vec<Record>,
    redo: Vec<Record>,
    open: bool,
    next: u64,
    saved: u64,
    saved_valid: bool,
}

impl History {
    pub fn new() -> History {
        History { saved_valid: true, ..History::default() }
    }

    fn top(&self) -> u64 {
        self.undo.last().map_or(0, |r| r.id)
    }

    pub fn edited(&self) -> bool {
        !self.saved_valid || self.top() != self.saved
    }

    pub fn mark_saved(&mut self) {
        self.open = false;
        self.saved = self.top();
        self.saved_valid = true;
    }

    pub fn mark_dirty(&mut self) {
        self.saved_valid = false;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn can_undo(&self) -> Option<&'static str> {
        self.undo.last().map(|r| r.name)
    }

    pub fn can_redo(&self) -> Option<&'static str> {
        self.redo.last().map(|r| r.name)
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.open = false;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push(&mut self, c: Change, before: Sel, after: Sel, name: &'static str, kind: Kind, rich: Option<bool>) {
        if self.saved_valid && self.redo.iter().any(|r| r.id == self.saved) {
            self.saved_valid = false;
        }
        self.redo.clear();
        let old_n = c.old.paras.len();
        if self.open
            && kind != Kind::Other
            && rich.is_none()
            && let Some(r) = self.undo.last_mut()
            && r.kind == kind
            && r.rich.is_none()
            && c.p >= r.p
            && c.p + old_n <= r.p + r.new_n
            && r.id != self.saved
        {
            r.new_n = r.new_n + c.new_n - old_n;
            r.after = after;
            return;
        }
        self.next += 1;
        self.undo.push(Record { p: c.p, old: c.old, new_n: c.new_n, before, after, name, kind, rich, id: self.next });
        self.open = kind != Kind::Other;
        let mut total: usize = self.undo.iter().map(|r| r.old.chars()).sum();
        while self.undo.len() > 1 && (self.undo.len() > UNDO_MAX || total > UNDO_CHARS) {
            let r = self.undo.remove(0);
            total -= r.old.chars();
            if r.id == self.saved {
                self.saved_valid = false;
            }
        }
    }

    fn swap(doc: &mut Doc, r: Record) -> Record {
        let cur = doc.block(r.p, r.p + r.new_n);
        let new_n = r.old.paras.len();
        doc.splice(r.p, r.new_n, &r.old);
        let rich = r.rich.map(|was| {
            let now = doc.rich;
            doc.rich = was;
            now
        });
        Record { p: r.p, old: cur, new_n, before: r.after, after: r.before, rich, ..r }
    }

    pub fn undo(&mut self, doc: &mut Doc) -> Option<(Sel, usize, usize, usize)> {
        let r = self.undo.pop()?;
        self.open = false;
        let id = r.id;
        let prev = self.undo.last().map_or(0, |x| x.id);
        let (p, old_n) = (r.p, r.new_n);
        let back = Self::swap(doc, r);
        let sel = back.after;
        let new_n = back.new_n;
        self.redo.push(Record { id, ..back });
        let _ = prev;
        Some((sel, p, old_n, new_n))
    }

    pub fn redo(&mut self, doc: &mut Doc) -> Option<(Sel, usize, usize, usize)> {
        let r = self.redo.pop()?;
        self.open = false;
        let (p, old_n) = (r.p, r.new_n);
        let back = Self::swap(doc, r);
        let sel = back.after;
        let new_n = back.new_n;
        self.undo.push(back);
        Some((sel, p, old_n, new_n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(d: &Doc) -> String {
        d.all_text()
    }

    fn ins(d: &mut Doc, at: usize, t: &str) -> Change {
        let ps = d.para(d.para_of(at)).clone();
        let st = if at > 0 { d.style_at(at - 1) } else { CharStyle::RICH };
        d.replace(at, at, &Frag::plain(t, st, &ps))
    }

    #[test]
    fn paragraphs_follow_newlines() {
        let mut d = Doc::new(true);
        ins(&mut d, 0, "one\ntwo\nthree");
        assert_eq!(d.paras(), 3);
        assert_eq!(d.para_start(1), 4);
        assert_eq!(d.para_end(1), 7);
        assert_eq!(d.para_of(4), 1);
        assert_eq!(d.para_of(3), 0);
        assert_eq!(d.para_of(14), 2);
        d.replace(3, 4, &Frag::plain("", CharStyle::RICH, &ParaStyle::default()));
        assert_eq!(s(&d), "onetwo\nthree");
        assert_eq!(d.paras(), 2);
    }

    #[test]
    fn styles_split_and_merge() {
        let mut d = Doc::from_plain("hello world", true);
        d.restyle(0, 5, &|s| s.bold = true);
        let runs = d.runs(0, d.len());
        assert_eq!(runs.len(), 2);
        assert!(d.style(runs[0].2).bold);
        assert!(!d.style(runs[1].2).bold);
        ins(&mut d, 5, "!");
        assert!(d.style_at(5).bold);
    }

    #[test]
    fn paragraph_style_follows_first_char() {
        let mut d = Doc::from_plain("aaa\nbbb\nccc", true);
        d.repara(1, 2, &|p| p.align = Align::Center);
        let f = d.frag(4, 8);
        assert_eq!(f.string(), "bbb\n");
        assert_eq!(f.paras[0].align, Align::Center);
        d.replace(0, 0, &f);
        assert_eq!(s(&d), "bbb\naaa\nbbb\nccc");
        assert_eq!(d.para(0).align, Align::Center);
        assert_eq!(d.para(1).align, Align::Left);
        assert_eq!(d.para(2).align, Align::Center);
        let mut d = Doc::from_plain("aaa\nbbb", true);
        d.repara(1, 2, &|p| p.align = Align::Right);
        d.replace(0, 5, &Frag::plain("", CharStyle::RICH, &ParaStyle::default()));
        assert_eq!(s(&d), "bb");
        assert_eq!(d.para(0).align, Align::Right);
    }

    #[test]
    fn enter_keeps_paragraph_style() {
        let mut d = Doc::from_plain("abc", true);
        d.repara(0, 1, &|p| p.align = Align::Center);
        ins(&mut d, 1, "\n");
        assert_eq!(d.paras(), 2);
        assert_eq!(d.para(0).align, Align::Center);
        assert_eq!(d.para(1).align, Align::Center);
        let end = d.len();
        ins(&mut d, end, "\n");
        assert_eq!(d.paras(), 3);
        assert_eq!(d.para(2).align, Align::Center);
    }

    #[test]
    fn undo_redo_round_trip() {
        let mut d = Doc::new(true);
        let mut h = History::new();
        for (i, c) in "hi there".chars().enumerate() {
            let ch = ins(&mut d, i, &c.to_string());
            h.push(ch, Sel::at(i), Sel::at(i + 1), "Typing", Kind::Typing, None);
        }
        assert_eq!(s(&d), "hi there");
        let ch = d.restyle(0, 2, &|s| s.italic = true);
        h.push(ch, Sel { anchor: 0, caret: 2 }, Sel { anchor: 0, caret: 2 }, "Italic", Kind::Other, None);
        let ch = ins(&mut d, 8, "\nline two");
        h.push(ch, Sel::at(8), Sel::at(17), "Paste", Kind::Other, None);
        assert_eq!(d.paras(), 2);
        assert!(h.edited());
        h.undo(&mut d);
        assert_eq!(s(&d), "hi there");
        assert_eq!(d.paras(), 1);
        h.undo(&mut d);
        assert!(!d.style_at(0).italic);
        let (sel, ..) = h.undo(&mut d).unwrap();
        assert_eq!(s(&d), "");
        assert_eq!(sel, Sel::at(0));
        assert!(!h.edited());
        assert!(h.undo(&mut d).is_none());
        h.redo(&mut d);
        assert_eq!(s(&d), "hi there");
        h.redo(&mut d);
        assert!(d.style_at(1).italic);
        h.redo(&mut d);
        assert_eq!(s(&d), "hi there\nline two");
    }

    #[test]
    fn typing_groups_until_closed() {
        let mut d = Doc::new(true);
        let mut h = History::new();
        for (i, c) in "ab\ncd".chars().enumerate() {
            let ch = ins(&mut d, i, &c.to_string());
            h.push(ch, Sel::at(i), Sel::at(i + 1), "Typing", Kind::Typing, None);
        }
        h.close();
        let ch = ins(&mut d, 5, "e");
        h.push(ch, Sel::at(5), Sel::at(6), "Typing", Kind::Typing, None);
        h.undo(&mut d);
        assert_eq!(s(&d), "ab\ncd");
        h.undo(&mut d);
        assert_eq!(s(&d), "");
    }

    #[test]
    fn saved_state_tracks_undo() {
        let mut d = Doc::new(true);
        let mut h = History::new();
        let ch = ins(&mut d, 0, "x");
        h.push(ch, Sel::at(0), Sel::at(1), "Typing", Kind::Typing, None);
        h.mark_saved();
        assert!(!h.edited());
        let ch = ins(&mut d, 1, "y");
        h.push(ch, Sel::at(1), Sel::at(2), "Typing", Kind::Typing, None);
        assert!(h.edited());
        h.undo(&mut d);
        assert!(!h.edited());
        h.undo(&mut d);
        assert!(h.edited());
        h.redo(&mut d);
        assert!(!h.edited());
    }

    #[test]
    fn plain_conversion_undoes() {
        let mut d = Doc::from_plain("abc\ndef", true);
        let mut h = History::new();
        let ch = d.restyle(0, 3, &|s| s.bold = true);
        h.push(ch, Sel::at(0), Sel::at(0), "Bold", Kind::Other, None);
        let was = d.rich;
        let ch = d.flatten(CharStyle::PLAIN);
        d.rich = false;
        h.push(ch, Sel::at(0), Sel::at(0), "Make Plain Text", Kind::Other, Some(was));
        assert!(!d.style_at(0).bold);
        assert!(!d.rich);
        h.undo(&mut d);
        assert!(d.rich);
        assert!(d.style_at(0).bold);
        h.redo(&mut d);
        assert!(!d.rich);
    }

    #[test]
    fn words_and_find() {
        let t: Vec<char> = "Hello, big world. hello".chars().collect();
        assert_eq!(words(&t), 4);
        assert_eq!(find_all(&t, &['h', 'e', 'l', 'l', 'o'], false).len(), 2);
        assert_eq!(find_all(&t, &['h', 'e', 'l', 'l', 'o'], true).len(), 1);
        assert_eq!(word_at(&t, 8), (7, 10));
        assert_eq!(word_left(&t, 10), 7);
        assert_eq!(word_right(&t, 5), 10);
    }

    #[test]
    fn list_numbers_and_markers() {
        let mut d = Doc::from_plain("a\nb\nc\nd", true);
        d.repara(0, 3, &|p| p.list = List::Decimal);
        assert_eq!(d.list_number(0), 1);
        assert_eq!(d.list_number(2), 3);
        assert_eq!(List::LowerRoman.marker(4), "iv.");
        assert_eq!(List::UpperAlpha.marker(28), "AB.");
    }

    #[test]
    fn tabs_default_every_28pt() {
        let p = ParaStyle::default();
        assert_eq!(p.next_tab(0), 560);
        assert_eq!(p.next_tab(560), 1120);
        let p = ParaStyle { tabs: vec![100, 2000], ..ParaStyle::default() };
        assert_eq!(p.next_tab(0), 100);
        assert_eq!(p.next_tab(150), 2000);
        assert_eq!(p.next_tab(2100), 2240);
    }
}
