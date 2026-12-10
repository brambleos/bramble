use crate::model::{Align, CharStyle, Doc, LINE_BREAK, List, PAGE_BREAK, TWIPS};

pub trait Metrics {
    fn advance(&self, s: &CharStyle, px: f32, c: char) -> f32;
    fn vmetrics(&self, s: &CharStyle, px: f32) -> (f32, f32);
}

#[derive(Clone, Debug)]
pub struct Line {
    pub start: usize,
    pub end: usize,
    pub height: f32,
    pub base: f32,
    pub ascent: f32,
    pub descent: f32,
    pub xs: Vec<f32>,
    pub page: bool,
    pub soft: bool,
    pub right: f32,
}

impl Line {
    pub fn x(&self, rel: usize) -> f32 {
        self.xs[(rel.clamp(self.start, self.end) - self.start).min(self.xs.len() - 1)]
    }

}

#[derive(Clone, Debug)]
pub struct Para {
    pub lines: Vec<Line>,
    pub before: f32,
    pub after: f32,
    pub marker: f32,
    pub len: usize,
}

#[derive(Clone, Copy)]
pub struct Geom {
    pub width: f32,
    pub scale: f32,
}

fn is_break(c: char) -> bool {
    c == LINE_BREAK || c == PAGE_BREAK
}

pub fn layout(doc: &Doc, p: usize, g: Geom, m: &dyn Metrics, typing: &CharStyle) -> Para {
    let ps = doc.para(p);
    let a = doc.para_start(p);
    let b = doc.para_end(p);
    let chars = &doc.chars()[a..b];
    let tw = |t: i32| t as f32 / TWIPS * g.scale;
    let first_x = tw(ps.first_indent()).max(0.0);
    let rest_x = tw(ps.indent()).max(0.0);
    let max_x = (g.width - tw(ps.right)).max(first_x.max(rest_x) + g.scale * 8.0);
    let empty_style = if b < doc.len() {
        doc.style_at(b)
    } else if b > a {
        doc.style_at(b - 1)
    } else {
        *typing
    };
    let mult = ps.line.max(60) as f32 / 240.0;
    let mut lines: Vec<Line> = Vec::new();
    let mut i = 0usize;
    let mut cache: Option<(u16, f32, f32, f32)> = None;
    let style_of = |k: usize| -> (CharStyle, u16) {
        let id = doc.attr(a + k);
        (doc.style(id), id)
    };
    loop {
        let x0 = if lines.is_empty() { first_x } else { rest_x };
        let mut x = x0;
        let mut xs = Vec::with_capacity(32);
        xs.push(x);
        let mut j = i;
        let mut brk: Option<usize> = None;
        let mut forced = false;
        let mut page = false;
        let mut soft = false;
        let mut asc = 0.0f32;
        let mut desc = 0.0f32;
        while j < chars.len() {
            let c = chars[j];
            let (st, id) = style_of(j);
            let size = st.points() * g.scale;
            let (ca, cd) = match cache {
                Some((cid, csize, ca, cd)) if cid == id && csize == size => (ca, cd),
                _ => {
                    let (ca, cd) = m.vmetrics(&st, size);
                    cache = Some((id, size, ca, cd));
                    (ca, cd)
                }
            };
            if is_break(c) {
                asc = asc.max(ca);
                desc = desc.max(cd);
                xs.push(x);
                j += 1;
                forced = true;
                page = c == PAGE_BREAK;
                break;
            }
            let adv = if c == '\t' {
                let at = (x / g.scale * TWIPS) as i32;
                let t = tw(ps.next_tab(at));
                (t - x).max(0.0).min((max_x - x).max(0.0))
            } else {
                m.advance(&st, size, c)
            };
            if c != ' ' && c != '\t' && x + adv > max_x && j > i {
                soft = true;
                if let Some(k) = brk {
                    j = k;
                    xs.truncate(k - i + 1);
                }
                break;
            }
            asc = asc.max(ca);
            desc = desc.max(cd);
            x += adv;
            xs.push(x);
            j += 1;
            if c == ' ' || c == '\t' || (c == '-' && j < chars.len() && chars[j] != ' ') {
                brk = Some(j);
            }
        }
        if soft {
            asc = 0.0;
            desc = 0.0;
            for k in i..j {
                let (st, _) = style_of(k);
                let (ca, cd) = m.vmetrics(&st, st.points() * g.scale);
                asc = asc.max(ca);
                desc = desc.max(cd);
            }
        }
        if asc == 0.0 && desc == 0.0 {
            let (ca, cd) = m.vmetrics(&empty_style, empty_style.points() * g.scale);
            asc = ca;
            desc = cd;
        }
        let end = j;
        let natural = asc + desc;
        let height = (natural * mult).ceil().max(1.0);
        let base = (asc + (height - natural)).round();
        let mut k = end;
        while k > i && (chars[k - 1] == ' ' || is_break(chars[k - 1])) {
            k -= 1;
        }
        let content = xs[k - i];
        let avail = max_x - x0;
        let used = content - x0;
        let last_line = !soft;
        let shift = match ps.align {
            Align::Center => ((avail - used) / 2.0).max(0.0),
            Align::Right => (avail - used).max(0.0),
            _ => 0.0,
        };
        if shift > 0.0 {
            xs.iter_mut().for_each(|v| *v += shift);
        }
        if ps.align == Align::Justify && !last_line {
            let spaces = (i..k).filter(|&q| chars[q] == ' ').count();
            if spaces > 0 && avail > used {
                let extra = (avail - used) / spaces as f32;
                let mut add = 0.0;
                for q in i..end {
                    xs[q - i] += add;
                    if q < k && chars[q] == ' ' {
                        add += extra;
                    }
                }
                let n = xs.len();
                xs[n - 1] += add;
            }
        }
        let right = xs[k - i];
        lines.push(Line { start: i, end, height, base, ascent: asc, descent: desc, xs, page, soft, right });
        if j >= chars.len() && !(forced && j == chars.len() && end > i && is_break(chars[end - 1])) {
            break;
        }
        if j >= chars.len() && forced {
            let x0 = rest_x;
            let (ca, cd) = (asc, desc);
            let natural = ca + cd;
            let height = (natural * mult).ceil().max(1.0);
            let base = (ca + (height - natural)).round();
            let shift = match ps.align {
                Align::Center => ((max_x - x0) / 2.0).max(0.0),
                Align::Right => (max_x - x0).max(0.0),
                _ => 0.0,
            };
            lines.push(Line { start: j, end: j, height, base, ascent: ca, descent: cd, xs: vec![x0 + shift], page: false, soft: false, right: x0 + shift });
            break;
        }
        i = j;
    }
    let marker = if ps.list != List::None { rest_x - g.scale * 6.0 } else { 0.0 };
    Para { lines, before: tw(ps.before as i32).round(), after: tw(ps.after as i32).round(), marker, len: chars.len() }
}

pub fn line_of(para: &Para, rel: usize, upstream: bool) -> usize {
    let n = para.lines.len();
    for (k, l) in para.lines.iter().enumerate() {
        if rel < l.end || k + 1 == n {
            if rel < l.start {
                return k.saturating_sub(1);
            }
            return k;
        }
        if rel == l.end {
            if upstream && l.soft {
                return k;
            }
            let ends_with_break = l.end > l.start && !l.soft && k + 1 < n;
            if !ends_with_break && !l.soft {
                return k;
            }
        }
    }
    n.saturating_sub(1)
}

pub fn index_in_line(doc: &Doc, para_start: usize, l: &Line, x: f32) -> (usize, bool) {
    let mut last = l.end;
    if last > l.start && is_break(doc.char_at(para_start + last - 1)) {
        last -= 1;
    }
    let mut best = l.start;
    for k in l.start..last {
        let mid = (l.x(k) + l.x(k + 1)) / 2.0;
        if x >= mid {
            best = k + 1;
        } else {
            break;
        }
    }
    let upstream = l.soft && best == l.end;
    (best, upstream)
}

#[derive(Clone, Copy, Debug)]
pub struct Placed {
    pub para: usize,
    pub line: usize,
    pub y: f32,
    pub page: usize,
}

#[derive(Clone, Copy)]
pub struct Pages {
    pub height: f32,
    pub top: f32,
    pub bottom: f32,
    pub gap: f32,
}

pub struct Flow {
    pub placed: Vec<Placed>,
    pub first: Vec<usize>,
    pub height: f32,
    pub pages: usize,
}

#[cfg(test)]
pub fn flow(paras: &[Para], pages: Option<Pages>, pad: f32) -> Flow {
    flow_iter(paras.iter(), pages, pad)
}

pub fn flow_opt(paras: &[Option<Para>], pages: Option<Pages>, pad: f32) -> Flow {
    flow_iter(paras.iter().map(|p| p.as_ref().expect("laid out")), pages, pad)
}

fn flow_iter<'a>(paras: impl Iterator<Item = &'a Para>, pages: Option<Pages>, pad: f32) -> Flow {
    let mut placed = Vec::new();
    let mut first = Vec::new();
    let mut page = 0usize;
    let page_top = |k: usize, pg: &Pages| pg.gap + k as f32 * (pg.height + pg.gap);
    let mut y = match &pages {
        Some(pg) => page_top(0, pg) + pg.top,
        None => pad,
    };
    for (pi, para) in paras.enumerate() {
        first.push(placed.len());
        y += para.before;
        for (li, l) in para.lines.iter().enumerate() {
            if let Some(pg) = &pages {
                let limit = page_top(page, pg) + pg.height - pg.bottom;
                let top = page_top(page, pg) + pg.top;
                if y + l.height > limit && y > top + 0.5 {
                    page += 1;
                    y = page_top(page, pg) + pg.top;
                }
            }
            placed.push(Placed { para: pi, line: li, y, page });
            y += l.height;
            if l.page
                && let Some(pg) = &pages
            {
                page += 1;
                y = page_top(page, pg) + pg.top;
            }
        }
        y += para.after;
    }
    let height = match &pages {
        Some(pg) => page_top(page + 1, pg),
        None => y + pad,
    };
    Flow { placed, first, height, pages: page + 1 }
}

impl Flow {
    pub fn at_y(&self, y: f32) -> usize {
        if self.placed.is_empty() {
            return 0;
        }
        let k = self.placed.partition_point(|p| p.y <= y);
        k.saturating_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Doc, ParaStyle};

    struct Fixed;

    impl Metrics for Fixed {
        fn advance(&self, _s: &CharStyle, px: f32, _c: char) -> f32 {
            px / 2.0
        }

        fn vmetrics(&self, _s: &CharStyle, px: f32) -> (f32, f32) {
            (px * 0.8, px * 0.2)
        }
    }

    fn geom(w: f32) -> Geom {
        Geom { width: w, scale: 1.0 }
    }

    #[test]
    fn wraps_at_spaces() {
        let d = Doc::from_plain("aaaa bbbb cccc", true);
        let p = layout(&d, 0, geom(60.0), &Fixed, &CharStyle::RICH);
        assert_eq!(p.lines.len(), 2);
        assert_eq!((p.lines[0].start, p.lines[0].end), (0, 10));
        assert_eq!((p.lines[1].start, p.lines[1].end), (10, 14));
        assert!(p.lines[0].soft && !p.lines[1].soft);
        assert_eq!(p.lines[0].x(5), 30.0);
    }

    #[test]
    fn long_words_break_anywhere() {
        let d = Doc::from_plain("abcdefghijklmnop", true);
        let p = layout(&d, 0, geom(40.0), &Fixed, &CharStyle::RICH);
        assert!(p.lines.len() >= 3);
        assert!(p.lines.iter().all(|l| l.end > l.start));
    }

    #[test]
    fn alignment_and_justify() {
        let mut d = Doc::from_plain("ab cd", true);
        d.repara(0, 1, &|p| p.align = Align::Right);
        let p = layout(&d, 0, geom(100.0), &Fixed, &CharStyle::RICH);
        assert_eq!(p.lines[0].x(5), 100.0);
        let mut d = Doc::from_plain("aa bb cc dd ee", true);
        d.repara(0, 1, &|p| p.align = Align::Justify);
        let p = layout(&d, 0, geom(60.0), &Fixed, &CharStyle::RICH);
        assert!(p.lines.len() >= 2);
        let l = &p.lines[0];
        let mut k = l.end;
        while d.char_at(k - 1) == ' ' {
            k -= 1;
        }
        assert!((l.x(k) - 60.0).abs() < 0.01, "justified line ends at {}", l.x(k));
    }

    #[test]
    fn tabs_use_stops() {
        let mut d = Doc::from_plain("a\tb", true);
        d.repara(0, 1, &|p| *p = ParaStyle { tabs: vec![1000], ..ParaStyle::default() });
        let p = layout(&d, 0, geom(400.0), &Fixed, &CharStyle::RICH);
        assert_eq!(p.lines[0].x(2), 50.0);
    }

    #[test]
    fn line_breaks_and_pages() {
        let d = Doc::from_plain("one\u{2028}two\u{c}three", true);
        let p = layout(&d, 0, geom(400.0), &Fixed, &CharStyle::RICH);
        assert_eq!(p.lines.len(), 3);
        assert!(p.lines[1].page);
        assert_eq!(line_of(&p, 4, false), 1);
        assert_eq!(line_of(&p, 3, false), 0);
        let f = flow(&[p], Some(Pages { height: 200.0, top: 10.0, bottom: 10.0, gap: 5.0 }), 0.0);
        assert_eq!(f.pages, 2);
        assert_eq!(f.placed[2].page, 1);
        assert_eq!(f.placed[2].y, 5.0 + 205.0 + 10.0);
    }

    #[test]
    fn trailing_line_break_makes_empty_line() {
        let d = Doc::from_plain("one\u{2028}", true);
        let p = layout(&d, 0, geom(400.0), &Fixed, &CharStyle::RICH);
        assert_eq!(p.lines.len(), 2);
        assert_eq!(line_of(&p, 4, false), 1);
    }

    #[test]
    fn hit_testing_and_soft_wrap_affinity() {
        let d = Doc::from_plain("aaaa bbbb cccc", true);
        let p = layout(&d, 0, geom(60.0), &Fixed, &CharStyle::RICH);
        assert_eq!(line_of(&p, 10, false), 1);
        assert_eq!(line_of(&p, 10, true), 0);
        let (k, up) = index_in_line(&d, 0, &p.lines[0], 500.0);
        assert_eq!((k, up), (10, true));
        let (k, _) = index_in_line(&d, 0, &p.lines[1], 13.0);
        assert_eq!(k, 12);
    }

    #[test]
    fn pages_move_lines_that_do_not_fit() {
        let d = Doc::from_plain("a\nb\nc\nd", true);
        let paras: Vec<Para> = (0..d.paras()).map(|p| layout(&d, p, geom(100.0), &Fixed, &CharStyle::RICH)).collect();
        let h = paras[0].lines[0].height;
        let f = flow(&paras, Some(Pages { height: h * 2.5, top: 0.0, bottom: 0.0, gap: 0.0 }), 0.0);
        assert_eq!(f.pages, 2);
        assert_eq!(f.placed[2].page, 1);
        assert_eq!(f.at_y(f.placed[3].y + 1.0), 3);
    }

    #[test]
    fn lists_indent_text() {
        let mut d = Doc::from_plain("item", true);
        d.repara(0, 1, &|p| p.list = List::Bullet);
        let p = layout(&d, 0, geom(400.0), &Fixed, &CharStyle::RICH);
        assert_eq!(p.lines[0].x(0), 36.0);
        assert!(p.marker > 0.0 && p.marker < 36.0);
    }
}
