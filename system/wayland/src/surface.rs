use crate::client::{Buffer, Positioner};
use crate::draw::Rect;
use crate::shared::Shared;

#[derive(Default)]
pub struct Pending {
    pub attach: Option<Option<u32>>,
    pub damage: Option<Rect>,
    pub bdamage: Option<Rect>,
    pub frames: Vec<u32>,
    pub input: Option<Option<Vec<(bool, Rect)>>>,
    pub scale: Option<i32>,
    pub src: Option<Option<[f64; 4]>>,
    pub dst: Option<Option<(i32, i32)>>,
    pub geometry: Option<Rect>,
}

impl Pending {
    pub fn merge(&mut self, newer: Pending) -> Option<u32> {
        let mut dropped = None;
        if let Some(a) = newer.attach {
            if let Some(Some(old)) = self.attach
                && Some(old) != a
            {
                dropped = Some(old);
            }
            self.attach = Some(a);
        }
        self.damage = join(self.damage, newer.damage);
        self.bdamage = join(self.bdamage, newer.bdamage);
        self.frames.extend(newer.frames);
        if newer.input.is_some() {
            self.input = newer.input;
        }
        if newer.scale.is_some() {
            self.scale = newer.scale;
        }
        if newer.src.is_some() {
            self.src = newer.src;
        }
        if newer.dst.is_some() {
            self.dst = newer.dst;
        }
        if newer.geometry.is_some() {
            self.geometry = newer.geometry;
        }
        dropped
    }
}

pub fn join(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.union(&b)),
        (a, None) => a,
        (None, b) => b,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    None,
    Cursor,
    Sub,
    Top,
    Popup,
}

pub struct Sub {
    pub parent: u32,
    pub pos: (i32, i32),
    pub sync: bool,
}

pub struct Surface {
    pub pending: Pending,
    pub cached: Option<Pending>,
    pub img: Vec<u32>,
    pub iw: i32,
    pub ih: i32,
    pub alpha: bool,
    pub scale: i32,
    pub src: Option<[f64; 4]>,
    pub dst: Option<(i32, i32)>,
    pub input: Option<Vec<(bool, Rect)>>,
    pub geometry: Option<Rect>,
    pub role: Role,
    pub sub: Option<Sub>,
    pub below: Vec<u32>,
    pub above: Vec<u32>,
    pub xdg: Option<u32>,
    pub configured: bool,
    pub sent: u32,
    pub acked: u32,
    pub fractional: Option<u32>,
    pub viewport: Option<u32>,
    pub dirty: Option<Rect>,
    pub shown: Option<Rect>,
    pub entered: bool,
}

impl Surface {
    pub fn new() -> Surface {
        Surface {
            pending: Pending::default(),
            cached: None,
            img: Vec::new(),
            iw: 0,
            ih: 0,
            alpha: false,
            scale: 1,
            src: None,
            dst: None,
            input: None,
            geometry: None,
            role: Role::None,
            sub: None,
            below: Vec::new(),
            above: Vec::new(),
            xdg: None,
            configured: false,
            sent: 0,
            acked: 0,
            fractional: None,
            viewport: None,
            dirty: None,
            shown: None,
            entered: false,
        }
    }

    pub fn mapped(&self) -> bool {
        self.iw > 0 && self.ih > 0
    }

    pub fn size(&self) -> (f64, f64) {
        if !self.mapped() {
            return (0.0, 0.0);
        }
        if let Some((w, h)) = self.dst {
            return (w as f64, h as f64);
        }
        if let Some(s) = self.src {
            return (s[2], s[3]);
        }
        let scale = self.scale.max(1) as f64;
        (self.iw as f64 / scale, self.ih as f64 / scale)
    }

    pub fn area(&self) -> [f64; 4] {
        let scale = self.scale.max(1) as f64;
        match self.src {
            Some(s) => [s[0] * scale, s[1] * scale, s[2] * scale, s[3] * scale],
            None => [0.0, 0.0, self.iw as f64, self.ih as f64],
        }
    }

    pub fn window_size(&self) -> (i32, i32) {
        if let Some(g) = self.geometry {
            return (g.w, g.h);
        }
        let (w, h) = self.size();
        (w.round() as i32, h.round() as i32)
    }

    pub fn origin(&self) -> (i32, i32) {
        self.geometry.map_or((0, 0), |g| (g.x, g.y))
    }

    pub fn accepts(&self, x: f64, y: f64) -> bool {
        let (w, h) = self.size();
        if x < 0.0 || y < 0.0 || x >= w || y >= h {
            return false;
        }
        let Some(ops) = &self.input else { return true };
        let mut inside = false;
        for (add, r) in ops {
            if r.contains(x, y) {
                inside = *add;
            }
        }
        inside
    }

    pub fn copy_from(&mut self, b: &Buffer, damage: Option<Rect>) -> bool {
        let need = b.offset + (b.stride as usize) * (b.h as usize - 1) + b.w as usize * 4;
        if need > b.pool.size.get() {
            return false;
        }
        let fresh = self.iw != b.w || self.ih != b.h || self.alpha != b.alpha;
        if fresh {
            self.img = vec![0; (b.w * b.h) as usize];
            self.iw = b.w;
            self.ih = b.h;
            self.alpha = b.alpha;
        }
        let full = Rect::new(0, 0, b.w, b.h);
        let r = if fresh { full } else { damage.unwrap_or(full).intersect(&full) };
        let base = b.pool.ptr.get();
        let opaque = if b.alpha { 0 } else { 0xFF00_0000 };
        for y in r.y..r.y + r.h {
            let src = unsafe { base.add(b.offset + y as usize * b.stride as usize + r.x as usize * 4) as *const u32 };
            let row = (y * b.w + r.x) as usize;
            let dst = &mut self.img[row..row + r.w as usize];
            for (i, d) in dst.iter_mut().enumerate() {
                *d = unsafe { src.add(i).read_unaligned() } | opaque;
            }
        }
        true
    }
}

pub struct Top {
    pub obj: u32,
    pub window: Option<u32>,
    pub title: String,
    pub app_id: String,
    pub min: (i32, i32),
    pub max: (i32, i32),
    pub px: (i32, i32),
    pub buffer: (i32, i32),
    pub cfg: (i32, i32),
    pub asked: Option<(i32, i32)>,
    pub activated: bool,
    pub zoomed: bool,
    pub full: bool,
    /// The serial of the ping sent with a close request, and when the client counts as hung.
    pub close_at: Option<(u32, u64)>,
    pub hidden: bool,
    pub canvas: Vec<u32>,
    pub composed: bool,
    pub shared: Option<Shared>,
    pub unshared: bool,
    pub damage: Option<Rect>,
    pub popups: Vec<u32>,
    pub decoration: Option<u32>,
}

impl Top {
    pub fn new(obj: u32) -> Top {
        Top {
            obj,
            window: None,
            title: String::new(),
            app_id: String::new(),
            min: (0, 0),
            max: (0, 0),
            px: (0, 0),
            buffer: (0, 0),
            cfg: (0, 0),
            asked: None,
            activated: false,
            zoomed: false,
            full: false,
            close_at: None,
            hidden: false,
            canvas: Vec::new(),
            composed: false,
            shared: None,
            unshared: false,
            damage: None,
            popups: Vec::new(),
            decoration: None,
        }
    }

    pub fn clamp(&self, (w, h): (i32, i32)) -> (i32, i32) {
        let lo = |v: i32, m: i32| if m > 0 { v.max(m) } else { v };
        let hi = |v: i32, m: i32| if m > 0 { v.min(m) } else { v };
        (hi(lo(w, self.min.0), self.max.0), hi(lo(h, self.min.1), self.max.1))
    }

    pub fn states(&self) -> Vec<u32> {
        let mut s = Vec::new();
        if self.zoomed && !self.full {
            s.push(1);
        }
        if self.full {
            s.push(2);
        }
        if self.activated {
            s.push(4);
        }
        s
    }
}

pub struct Popup {
    pub obj: u32,
    pub parent: u32,
    pub top: u32,
    pub rect: Rect,
    pub grab: bool,
    pub positioner: Positioner,
}

const ANCHOR_TOP: [u32; 3] = [1, 5, 7];
const ANCHOR_BOTTOM: [u32; 3] = [2, 6, 8];
const ANCHOR_LEFT: [u32; 3] = [3, 5, 6];
const ANCHOR_RIGHT: [u32; 3] = [4, 7, 8];

fn flip_x(v: u32) -> u32 {
    match v {
        3 => 4,
        4 => 3,
        5 => 7,
        7 => 5,
        6 => 8,
        8 => 6,
        v => v,
    }
}

fn flip_y(v: u32) -> u32 {
    match v {
        1 => 2,
        2 => 1,
        5 => 6,
        6 => 5,
        7 => 8,
        8 => 7,
        v => v,
    }
}

fn place(p: &Positioner, anchor: u32, gravity: u32) -> Rect {
    let a = p.anchor_rect;
    let ax = if ANCHOR_LEFT.contains(&anchor) {
        a.x
    } else if ANCHOR_RIGHT.contains(&anchor) {
        a.x + a.w
    } else {
        a.x + a.w / 2
    };
    let ay = if ANCHOR_TOP.contains(&anchor) {
        a.y
    } else if ANCHOR_BOTTOM.contains(&anchor) {
        a.y + a.h
    } else {
        a.y + a.h / 2
    };
    let (w, h) = p.size;
    let x = if ANCHOR_LEFT.contains(&gravity) {
        ax - w
    } else if ANCHOR_RIGHT.contains(&gravity) {
        ax
    } else {
        ax - w / 2
    };
    let y = if ANCHOR_TOP.contains(&gravity) {
        ay - h
    } else if ANCHOR_BOTTOM.contains(&gravity) {
        ay
    } else {
        ay - h / 2
    };
    Rect::new(x + p.offset.0, y + p.offset.1, w, h)
}

pub fn position(p: &Positioner, bounds: Rect) -> Rect {
    let mut r = place(p, p.anchor, p.gravity);
    let out_x = |r: &Rect| r.x < bounds.x || r.x + r.w > bounds.x + bounds.w;
    let out_y = |r: &Rect| r.y < bounds.y || r.y + r.h > bounds.y + bounds.h;
    if out_x(&r) && p.adjust & 4 != 0 {
        let f = place(p, flip_x(p.anchor), flip_x(p.gravity));
        if !out_x(&f) {
            r.x = f.x;
        }
    }
    if out_y(&r) && p.adjust & 8 != 0 {
        let f = place(p, flip_y(p.anchor), flip_y(p.gravity));
        if !out_y(&f) {
            r.y = f.y;
        }
    }
    if out_x(&r) && p.adjust & 1 != 0 {
        r.x = r.x.min(bounds.x + bounds.w - r.w).max(bounds.x);
    }
    if out_y(&r) && p.adjust & 2 != 0 {
        r.y = r.y.min(bounds.y + bounds.h - r.h).max(bounds.y);
    }
    if out_x(&r) && p.adjust & 16 != 0 {
        let c = r.intersect(&Rect::new(bounds.x, r.y, bounds.w, r.h));
        if c.w > 0 {
            r.x = c.x;
            r.w = c.w;
        }
    }
    if out_y(&r) && p.adjust & 32 != 0 {
        let c = r.intersect(&Rect::new(r.x, bounds.y, r.w, bounds.h));
        if c.h > 0 {
            r.y = c.y;
            r.h = c.h;
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(anchor_rect: Rect, adjust: u32) -> Positioner {
        Positioner { size: (100, 80), anchor_rect, anchor: 6, gravity: 8, adjust, offset: (0, 0) }
    }

    #[test]
    fn drops_below_the_anchor() {
        let r = position(&menu(Rect::new(10, 10, 40, 20), 0), Rect::new(0, 0, 400, 300));
        assert_eq!(r, Rect::new(10, 30, 100, 80));
    }

    #[test]
    fn flips_up_and_slides_left() {
        let r = position(&menu(Rect::new(350, 250, 40, 20), 1 | 2 | 4 | 8), Rect::new(0, 0, 400, 300));
        assert_eq!(r, Rect::new(290, 170, 100, 80));
    }

    #[test]
    fn centred_gravity() {
        let p = Positioner { size: (20, 10), anchor_rect: Rect::new(0, 0, 100, 100), anchor: 0, gravity: 0, adjust: 0, offset: (5, 0) };
        assert_eq!(position(&p, Rect::new(0, 0, 400, 300)), Rect::new(45, 45, 20, 10));
    }

    #[test]
    fn pending_merge_keeps_newest() {
        let mut a = Pending { attach: Some(Some(5)), damage: Some(Rect::new(0, 0, 2, 2)), ..Pending::default() };
        let b = Pending { attach: Some(Some(6)), damage: Some(Rect::new(4, 4, 2, 2)), frames: vec![9], ..Pending::default() };
        assert_eq!(a.merge(b), Some(5));
        assert_eq!(a.attach, Some(Some(6)));
        assert_eq!(a.damage, Some(Rect::new(0, 0, 6, 6)));
        assert_eq!(a.frames, vec![9]);
    }
}
