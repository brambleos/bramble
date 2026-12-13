use crate::gfx::{Rect, Surface, blend};
use crate::timer;

pub const MINIMIZE_US: u64 = 460_000;
pub const RESTORE_US: u64 = 380_000;
pub const ZOOM_US: u64 = 260_000;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Minimize,
    Restore,
    Zoom,
}

pub struct Anim {
    pub id: u32,
    pub kind: Kind,
    snap: Surface,
    from: Rect,
    to: Rect,
    start: u64,
    ticks: u64,
    t: f32,
    pub bbox: Rect,
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn rect_lerp(a: Rect, b: Rect, t: f32) -> (f32, f32, f32, f32) {
    (lerp(a.x as f32, b.x as f32, t), lerp(a.y as f32, b.y as f32, t), lerp(a.right() as f32, b.right() as f32, t), lerp(a.bottom() as f32, b.bottom() as f32, t))
}

impl Anim {
    pub fn new(id: u32, kind: Kind, snap: Surface, from: Rect, to: Rect, now: u64, us: u64) -> Self {
        Self { id, kind, snap, from, to, start: now, ticks: timer::us_to_ticks(us).max(1), t: 0.0, bbox: from.union(&to) }
    }

    pub fn into_snap(self) -> Surface {
        self.snap
    }

    pub fn hides(&self) -> bool {
        self.kind != Kind::Minimize
    }

    pub fn advance(&mut self, now: u64) -> bool {
        self.t = (now.saturating_sub(self.start) as f32 / self.ticks as f32).min(1.0);
        self.t >= 1.0
    }

    fn genie_fits(&self) -> bool {
        self.to.y >= self.from.y + self.from.h / 3
    }

    pub fn draw(&self, s: &mut Surface, ox: i32, oy: i32, r: Rect) {
        if self.snap.w == 0 || self.snap.h == 0 {
            return;
        }
        let clip = r.intersect(&s.bounds()).offset(ox, oy);
        match self.kind {
            Kind::Zoom => self.scaled(s, ox, oy, clip, rect_lerp(self.from, self.to, ease(self.t))),
            Kind::Minimize | Kind::Restore => {
                let p = if self.kind == Kind::Minimize { self.t } else { 1.0 - self.t };
                if self.genie_fits() {
                    self.genie(s, ox, oy, clip, p);
                } else {
                    self.scaled(s, ox, oy, clip, rect_lerp(self.from, self.to, ease(p)));
                }
            }
        }
    }

    fn scaled(&self, s: &mut Surface, ox: i32, oy: i32, clip: Rect, (l, t, r, b): (f32, f32, f32, f32)) {
        let (w, h) = (r - l, b - t);
        if w < 1.0 || h < 1.0 {
            return;
        }
        let (sw, sh) = (self.snap.w, self.snap.h);
        let (y0, y1) = (clip.y.max(t as i32), clip.bottom().min((b + 0.999) as i32));
        let (x0, x1) = (clip.x.max(l as i32), clip.right().min((r + 0.999) as i32));
        if x0 >= x1 {
            return;
        }
        let (sx_step, sy_step) = (sw as f32 / w, sh as f32 / h);
        for y in y0..y1 {
            let sy = (((y as f32 + 0.5 - t) * sy_step) as i32).clamp(0, sh - 1);
            let row = (sy * sw) as usize;
            let drow = ((y - oy) * s.w - ox) as isize;
            for x in x0..x1 {
                let sx = (((x as f32 + 0.5 - l) * sx_step) as i32).clamp(0, sw - 1);
                let i = (drow + x as isize) as usize;
                s.px[i] = blend(s.px[i], self.snap.px[row + sx as usize]);
            }
        }
    }

    fn genie(&self, s: &mut Surface, ox: i32, oy: i32, clip: Rect, p: f32) {
        let (f, d) = (self.from, self.to);
        let p1 = ease(p / 0.55);
        let p2 = ease((p - 0.35) / 0.65);
        let bottom = lerp(f.bottom() as f32, d.bottom() as f32, p1);
        let top = lerp(f.y as f32, d.y as f32, p2);
        if bottom - top < 1.0 {
            return;
        }
        let span = (d.bottom() - f.y).max(1) as f32;
        let (sw, sh) = (self.snap.w, self.snap.h);
        let (y0, y1) = (clip.y.max(top as i32), clip.bottom().min((bottom + 0.999) as i32));
        for y in y0..y1 {
            let v = (y as f32 + 0.5 - top) / (bottom - top);
            if !(0.0..1.0).contains(&v) {
                continue;
            }
            let sy = ((v * sh as f32) as i32).clamp(0, sh - 1);
            let g = ease((y as f32 - f.y as f32) / span) * p1;
            let l = lerp(f.x as f32, d.x as f32, g);
            let r = lerp(f.right() as f32, d.right() as f32, g);
            let w = r - l;
            if w < 0.5 {
                continue;
            }
            let (x0, x1) = (clip.x.max(l as i32), clip.right().min((r + 0.999) as i32));
            let step = sw as f32 / w;
            let row = (sy * sw) as usize;
            let drow = ((y - oy) * s.w - ox) as isize;
            for x in x0..x1 {
                let sx = (((x as f32 + 0.5 - l) * step) as i32).clamp(0, sw - 1);
                let i = (drow + x as isize) as usize;
                s.px[i] = blend(s.px[i], self.snap.px[row + sx as usize]);
            }
        }
    }
}
