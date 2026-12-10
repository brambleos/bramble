use std::path::PathBuf;

use crate::field::Field;
use crate::fonts::FontSet;
use crate::layout::{self, Flow, Geom, Pages, Para, index_in_line, line_of};
use crate::model::{Block, Change, CharStyle, Doc, Frag, History, Kind, LINE_BREAK, List, PAGE_BREAK, ParaStyle, Sel, find_all, word_at, word_left, word_right, words};

pub struct Find {
    pub query: Field,
    pub with: Field,
    pub replace: bool,
    pub case: bool,
    pub wrap: bool,
    pub matches: Vec<(usize, usize)>,
}

impl Find {
    pub fn new() -> Find {
        Find { query: Field::default(), with: Field::default(), replace: false, case: false, wrap: true, matches: Vec::new() }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct ViewGeom {
    pub width: f32,
    pub scale: f32,
    pub pages: Option<(f32, f32, f32, f32)>,
    pub pad: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Char,
    Word,
    Line,
    Para,
}

pub struct Tab {
    pub doc: Doc,
    pub hist: History,
    pub sel: Sel,
    pub upstream: bool,
    pub want_x: Option<f32>,
    pub typing: CharStyle,
    pub path: Option<PathBuf>,
    pub title: String,
    pub scroll: f32,
    pub page: bool,
    pub zoom: u16,
    pub ruler: bool,
    pub find: Option<Find>,
    pub sheet: Option<crate::Sheet>,
    pub cache: Vec<Option<Para>>,
    pub vg: Option<ViewGeom>,
    pub flow: Option<Flow>,
    pub counts: Option<(usize, usize)>,
    pub follow: bool,
}

fn sorted(a: usize, b: usize) -> (usize, usize) {
    (a.min(b), a.max(b))
}

impl Tab {
    pub fn new(doc: Doc, title: String, path: Option<PathBuf>) -> Tab {
        let typing = if doc.is_empty() { if doc.rich { CharStyle::RICH } else { CharStyle::PLAIN } } else { doc.style_at(0) };
        Tab {
            doc,
            hist: History::new(),
            sel: Sel::at(0),
            upstream: false,
            want_x: None,
            typing,
            path,
            title,
            scroll: 0.0,
            page: false,
            zoom: 100,
            ruler: false,
            find: None,
            sheet: None,
            cache: Vec::new(),
            vg: None,
            flow: None,
            counts: None,
            follow: true,
        }
    }

    pub fn edited(&self) -> bool {
        self.hist.edited()
    }

    pub fn untouched(&self) -> bool {
        self.path.is_none() && !self.edited() && self.doc.is_empty()
    }

    pub fn invalidate(&mut self, p: usize, old_n: usize, new_n: usize) {
        if self.cache.len() >= p + old_n && self.cache.len() == self.doc.paras() + old_n - new_n {
            self.cache.splice(p..p + old_n, (0..new_n).map(|_| None));
        } else {
            self.cache.clear();
        }
        self.flow = None;
        self.counts = None;
        self.refresh_find();
    }

    pub fn invalidate_all(&mut self) {
        self.cache.clear();
        self.flow = None;
        self.counts = None;
        self.refresh_find();
    }

    pub fn ensure(&mut self, fonts: &FontSet, vg: ViewGeom) {
        if self.vg != Some(vg) {
            self.cache.clear();
            self.vg = Some(vg);
        }
        let n = self.doc.paras();
        if self.cache.len() != n {
            self.cache.clear();
            self.cache.resize_with(n, || None);
            self.flow = None;
        }
        let g = Geom { width: vg.width, scale: vg.scale };
        for p in 0..n {
            if self.cache[p].is_none() {
                self.cache[p] = Some(layout::layout(&self.doc, p, g, fonts, &self.typing));
                self.flow = None;
            }
        }
        if self.flow.is_none() {
            let pages = vg.pages.map(|(height, top, bottom, gap)| Pages { height, top, bottom, gap });
            self.flow = Some(layout::flow_opt(&self.cache, pages, vg.pad));
        }
    }

    pub fn para_layout(&self, p: usize) -> &Para {
        self.cache[p].as_ref().expect("laid out")
    }

    pub fn flow(&self) -> &Flow {
        self.flow.as_ref().expect("flowed")
    }

    pub fn locate(&self, i: usize, upstream: bool) -> (usize, usize, usize) {
        let i = i.min(self.doc.len());
        let p = self.doc.para_of(i);
        let para = self.para_layout(p);
        let k = line_of(para, i - self.doc.para_start(p), upstream);
        (p, k, self.flow().first[p] + k)
    }

    pub fn caret(&self, i: usize, upstream: bool) -> (f32, f32, &layout::Line) {
        let (p, k, q) = self.locate(i, upstream);
        let l = &self.para_layout(p).lines[k];
        (l.x(i.min(self.doc.len()) - self.doc.para_start(p)), self.flow().placed[q].y, l)
    }

    pub fn hit(&self, x: f32, y: f32) -> (usize, bool) {
        let f = self.flow();
        if f.placed.is_empty() {
            return (0, false);
        }
        let first = f.placed[0];
        if y < first.y {
            return (0, false);
        }
        let q = f.at_y(y);
        let pl = f.placed[q];
        let l = &self.para_layout(pl.para).lines[pl.line];
        if q + 1 == f.placed.len() && y > pl.y + l.height {
            return (self.doc.len(), false);
        }
        let start = self.doc.para_start(pl.para);
        let (rel, up) = index_in_line(&self.doc, start, l, x);
        (start + rel, up)
    }

    pub fn line_bounds(&self, i: usize, upstream: bool) -> (usize, usize, bool) {
        let (p, k, _) = self.locate(i, upstream);
        let s = self.doc.para_start(p);
        let para = self.para_layout(p);
        let l = &para.lines[k];
        let end = if l.soft {
            (s + l.end, true)
        } else if k + 1 < para.lines.len() {
            (s + l.end - 1, false)
        } else {
            (s + l.end, false)
        };
        (s + l.start, end.0, end.1)
    }

    pub fn vertical(&self, i: usize, upstream: bool, x: f32, delta: i64) -> (usize, bool) {
        let (_, _, q) = self.locate(i, upstream);
        let f = self.flow();
        let t = q as i64 + delta;
        if t < 0 {
            return (0, false);
        }
        if t as usize >= f.placed.len() {
            return (self.doc.len(), false);
        }
        let pl = f.placed[t as usize];
        let l = &self.para_layout(pl.para).lines[pl.line];
        let start = self.doc.para_start(pl.para);
        let (rel, up) = index_in_line(&self.doc, start, l, x);
        (start + rel, up)
    }

    pub fn lines_in(&self, h: f32) -> i64 {
        let f = self.flow();
        if f.placed.is_empty() {
            return 1;
        }
        let avg = f.height / f.placed.len() as f32;
        ((h / avg.max(1.0)) as i64 - 1).max(1)
    }

    pub fn set_sel(&mut self, sel: Sel, upstream: bool) {
        self.sel = Sel { anchor: sel.anchor.min(self.doc.len()), caret: sel.caret.min(self.doc.len()) };
        self.upstream = upstream;
        self.hist.close();
        self.follow = true;
        self.update_typing();
    }

    pub fn update_typing(&mut self) {
        let old = self.typing;
        if !self.doc.rich {
            self.typing = if self.doc.is_empty() { CharStyle::PLAIN } else { self.doc.style_at(0) };
        } else if !self.doc.is_empty() {
            let (a, b) = self.sel.range();
            let i = a;
            self.typing = if a != b {
                self.doc.style_at(a)
            } else if i > 0 && self.doc.char_at(i - 1) != '\n' {
                self.doc.style_at(i - 1)
            } else if i < self.doc.len() {
                self.doc.style_at(i)
            } else {
                self.doc.style_at(i - 1)
            };
        }
        if old != self.typing {
            self.typing_changed();
        }
    }

    fn typing_changed(&mut self) {
        let last = self.doc.paras() - 1;
        if self.doc.para_start(last) == self.doc.len() && self.cache.len() > last {
            self.cache[last] = None;
            self.flow = None;
        }
    }

    pub fn commit(&mut self, ch: Change, before: Sel, after: Sel, name: &'static str, kind: Kind, rich: Option<bool>) {
        let (p, old_n, new_n) = (ch.p, ch.old.paras.len(), ch.new_n);
        self.hist.push(ch, before, after, name, kind, rich);
        self.invalidate(p, old_n, new_n);
        self.sel = Sel { anchor: after.anchor.min(self.doc.len()), caret: after.caret.min(self.doc.len()) };
        self.upstream = false;
        self.want_x = None;
        self.follow = true;
        if kind == Kind::Other || rich.is_some() {
            self.update_typing();
        }
    }

    pub fn replace_sel(&mut self, frag: &Frag, name: &'static str, kind: Kind) {
        let before = self.sel;
        let (a, b) = before.range();
        let ch = self.doc.replace(a, b, frag);
        let after = Sel::at(a + frag.text.len());
        self.commit(ch, before, after, name, kind, None);
        if kind != Kind::Other {
            let keep = self.typing;
            self.update_typing();
            if self.doc.rich && kind == Kind::Typing {
                self.typing = keep;
            }
        }
    }

    pub fn style_for_typing(&self) -> CharStyle {
        if self.doc.rich { self.typing } else { CharStyle::PLAIN }
    }

    pub fn type_text(&mut self, s: &str) {
        let (a, _) = self.sel.range();
        let p = self.doc.para_of(a);
        let frag = Frag::plain(s, self.style_for_typing(), self.doc.para(p));
        self.replace_sel(&frag, "Typing", Kind::Typing);
    }

    pub fn insert_other(&mut self, s: &str, name: &'static str) {
        let (a, _) = self.sel.range();
        let p = self.doc.para_of(a);
        let frag = Frag::plain(s, self.style_for_typing(), self.doc.para(p));
        self.replace_sel(&frag, name, Kind::Other);
    }

    pub fn paste_frag(&mut self, f: &Frag) {
        if self.doc.rich {
            self.replace_sel(f, "Paste", Kind::Other);
        } else {
            let s: String = f.text.iter().collect();
            self.insert_other(&s, "Paste");
        }
    }

    pub fn enter(&mut self) {
        let (a, b) = self.sel.range();
        let p = self.doc.para_of(a);
        let ps = self.doc.para(p).clone();
        if a == b && ps.list != List::None && self.doc.para_start(p) == self.doc.para_end(p) {
            self.style_paras("Typing", &|q| {
                q.list = List::None;
                q.level = 0;
            });
            return;
        }
        self.type_text("\n");
    }

    pub fn delete(&mut self, forward: bool, unit: Unit) {
        let before = self.sel;
        let (a, b) = before.range();
        let (x, y) = if a != b {
            (a, b)
        } else {
            let p = self.doc.para_of(a);
            let ps = self.doc.para(p);
            if !forward && unit == Unit::Char && a == self.doc.para_start(p) && ps.list != List::None {
                self.style_paras("Typing", &|q| {
                    q.list = List::None;
                    q.level = 0;
                });
                return;
            }
            let t = self.doc.chars();
            let other = match unit {
                Unit::Char if forward => (a + 1).min(t.len()),
                Unit::Char => a.saturating_sub(1),
                Unit::Word if forward => word_right(t, a),
                Unit::Word => word_left(t, a),
                Unit::Line => {
                    let (s, e, _) = self.line_bounds(a, self.upstream);
                    if forward { if e == a { (a + 1).min(t.len()) } else { e } } else if s == a { a.saturating_sub(1) } else { s }
                }
                Unit::Para => {
                    let e = self.doc.para_end(p);
                    if forward { if e == a { (a + 1).min(t.len()) } else { e } } else { self.doc.para_start(p) }
                }
            };
            sorted(a, other)
        };
        if x == y {
            return;
        }
        let p = self.doc.para_of(x);
        let frag = Frag { text: Vec::new(), attrs: Vec::new(), paras: vec![self.doc.para(p).clone()] };
        let ch = self.doc.replace(x, y, &frag);
        self.commit(ch, before, Sel::at(x), "Typing", Kind::Delete, None);
        self.update_typing();
    }

    pub fn shown_style(&self) -> CharStyle {
        let (a, b) = self.sel.range();
        if a == b || !self.doc.rich { self.typing } else { self.doc.style_at(a) }
    }

    pub fn para_range(&self) -> (usize, usize) {
        let (a, b) = self.sel.range();
        let p = self.doc.para_of(a);
        let mut q = self.doc.para_of(b);
        if b > a && b == self.doc.para_start(q) && q > p {
            q -= 1;
        }
        (p, q + 1)
    }

    pub fn shown_para(&self) -> ParaStyle {
        self.doc.para(self.para_range().0).clone()
    }

    pub fn style_chars(&mut self, name: &'static str, f: &dyn Fn(&mut CharStyle)) {
        if !self.doc.rich {
            return;
        }
        let (a, b) = self.sel.range();
        if a == b {
            f(&mut self.typing);
            self.typing_changed();
            let p = self.doc.para_of(a);
            if self.doc.para_start(p) == self.doc.para_end(p) && a < self.doc.len() {
                let before = self.sel;
                let ch = self.doc.restyle(a, a + 1, f);
                let keep = self.typing;
                self.commit(ch, before, before, name, Kind::Other, None);
                self.typing = keep;
            }
            return;
        }
        let before = self.sel;
        let ch = self.doc.restyle(a, b, f);
        self.commit(ch, before, before, name, Kind::Other, None);
    }

    pub fn style_paras(&mut self, name: &'static str, f: &dyn Fn(&mut ParaStyle)) {
        if !self.doc.rich {
            return;
        }
        let (p, q) = self.para_range();
        let before = self.sel;
        let ch = self.doc.repara(p, q, f);
        self.commit(ch, before, before, name, Kind::Other, None);
    }

    pub fn named_style(&mut self, k: usize) {
        if !self.doc.rich {
            return;
        }
        let named = crate::model::NAMED[k].style;
        let (p, q) = self.para_range();
        let (a, b) = (self.doc.para_start(p), if q >= self.doc.paras() { self.doc.len() } else { self.doc.para_start(q) });
        let before = self.sel;
        let old = self.doc.block(p, q);
        let apply = move |s: &mut CharStyle| {
            s.font = named.font;
            s.size = named.size;
            s.bold = named.bold;
            s.italic = false;
        };
        self.doc.restyle(a, b, &apply);
        self.doc.repara(p, q, &|ps| ps.style = k as u8);
        let ch = Change { p, old, new_n: q - p };
        self.commit(ch, before, before, "Style", Kind::Other, None);
        if a == b || self.sel.empty() {
            apply(&mut self.typing);
            self.typing_changed();
        }
    }

    pub fn toggle(&mut self, which: u8) {
        let cur = self.shown_style();
        let (name, on): (&'static str, bool) = match which {
            0 => ("Bold", !cur.bold),
            1 => ("Italic", !cur.italic),
            2 => ("Underline", !cur.underline),
            _ => ("Strikethrough", !cur.strike),
        };
        self.style_chars(name, &move |s| match which {
            0 => s.bold = on,
            1 => s.italic = on,
            2 => s.underline = on,
            _ => s.strike = on,
        });
    }

    pub fn bigger(&mut self, by: i32) {
        self.style_chars(if by > 0 { "Bigger" } else { "Smaller" }, &move |s| s.size = (s.size as i32 + by * 2).clamp(2, 1296) as u16);
    }

    pub fn make_plain(&mut self) {
        let before = self.sel;
        let ch = self.doc.flatten(CharStyle::PLAIN);
        self.doc.rich = false;
        self.hist.push(ch, before, before, "Make Plain Text", Kind::Other, Some(true));
        self.typing = CharStyle::PLAIN;
        self.invalidate_all();
    }

    pub fn make_rich(&mut self) {
        let before = self.sel;
        let old: Block = self.doc.whole();
        let n = self.doc.paras();
        self.doc.rich = true;
        self.hist.push(Change { p: 0, old, new_n: n }, before, before, "Make Rich Text", Kind::Other, Some(false));
        self.update_typing();
        self.invalidate_all();
    }

    pub fn undo(&mut self, redo: bool) -> bool {
        let r = if redo { self.hist.redo(&mut self.doc) } else { self.hist.undo(&mut self.doc) };
        let Some((sel, p, old_n, new_n)) = r else { return false };
        self.invalidate(p, old_n, new_n);
        self.sel = Sel { anchor: sel.anchor.min(self.doc.len()), caret: sel.caret.min(self.doc.len()) };
        self.upstream = false;
        self.follow = true;
        self.update_typing();
        if !self.doc.rich {
            self.typing = CharStyle::PLAIN;
        }
        true
    }

    pub fn selected_text(&self) -> String {
        let (a, b) = self.sel.range();
        self.doc.string(a, b).replace(LINE_BREAK, "\n")
    }

    pub fn counts(&mut self) -> (usize, usize) {
        if let Some(c) = self.counts {
            return c;
        }
        let t = self.doc.chars();
        let c = (words(t), t.iter().filter(|&&c| c != '\n' && c != PAGE_BREAK).count());
        self.counts = Some(c);
        c
    }

    pub fn select_word(&mut self, i: usize) -> (usize, usize) {
        let (a, b) = word_at(self.doc.chars(), i);
        (a, b)
    }

    pub fn para_span(&self, i: usize) -> (usize, usize) {
        let p = self.doc.para_of(i.min(self.doc.len()));
        let e = self.doc.para_end(p);
        (self.doc.para_start(p), if e < self.doc.len() { e + 1 } else { e })
    }

    pub fn refresh_find(&mut self) {
        if let Some(f) = &mut self.find {
            f.matches = find_all(self.doc.chars(), &f.query.text, f.case);
        }
    }

    pub fn find_step(&mut self, back: bool) -> bool {
        let Some(f) = &self.find else { return false };
        if f.matches.is_empty() {
            return false;
        }
        let (a, b) = self.sel.range();
        let k = if back {
            f.matches.iter().rposition(|m| m.1 <= a && m.0 < a).or(if f.wrap { Some(f.matches.len() - 1) } else { None })
        } else {
            f.matches.iter().position(|m| m.0 >= b && m.1 > a || (a == b && m.0 >= a)).or(if f.wrap { Some(0) } else { None })
        };
        let Some(k) = k else { return false };
        let m = f.matches[k];
        self.set_sel(Sel { anchor: m.0, caret: m.1 }, false);
        true
    }

    pub fn current_match(&self) -> Option<usize> {
        let f = self.find.as_ref()?;
        let (a, b) = self.sel.range();
        f.matches.iter().position(|m| m.0 == a && m.1 == b)
    }

    pub fn replace_one(&mut self) -> bool {
        let Some(f) = &self.find else { return false };
        let with = f.with.string();
        if self.current_match().is_none() {
            return self.find_step(false);
        }
        let (a, _) = self.sel.range();
        let style = self.doc.style_at(a);
        let p = self.doc.para_of(a);
        let frag = Frag::plain(&with, if self.doc.rich { style } else { CharStyle::PLAIN }, self.doc.para(p));
        self.replace_sel(&frag, "Replace", Kind::Other);
        self.find_step(false);
        true
    }

    pub fn replace_all(&mut self) -> usize {
        let Some(f) = &self.find else { return 0 };
        let matches = f.matches.clone();
        if matches.is_empty() {
            return 0;
        }
        let with = f.with.string();
        let before = self.sel;
        let p = self.doc.para_of(matches[0].0);
        let q = self.doc.para_of(matches[matches.len() - 1].1) + 1;
        let old = self.doc.block(p, q);
        for &(a, b) in matches.iter().rev() {
            let style = if self.doc.rich { self.doc.style_at(a) } else { CharStyle::PLAIN };
            let pp = self.doc.para_of(a);
            let frag = Frag::plain(&with, style, self.doc.para(pp));
            self.doc.replace(a, b, &frag);
        }
        let ch = Change { p, old, new_n: q - p };
        let at = matches[0].0;
        self.commit(ch, before, Sel::at(at), "Replace All", Kind::Other, None);
        matches.len()
    }
}
