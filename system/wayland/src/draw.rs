#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = (self.x + self.w).min(o.x + o.w);
        let y1 = (self.y + self.h).min(o.y + o.h);
        Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.empty() {
            return *o;
        }
        if o.empty() {
            return *self;
        }
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        let x1 = (self.x + self.w).max(o.x + o.w);
        let y1 = (self.y + self.h).max(o.y + o.h);
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x as f64 && y >= self.y as f64 && x < (self.x + self.w) as f64 && y < (self.y + self.h) as f64
    }
}

pub struct Src<'a> {
    pub px: &'a [u32],
    pub w: i32,
    pub h: i32,
    pub area: [f64; 4],
}

#[inline]
fn over(s: u32, d: u32) -> u32 {
    let a = s >> 24;
    if a == 255 {
        return s;
    }
    if a == 0 {
        return d;
    }
    let ia = 255 - a;
    let mix = |shift: u32| {
        let sc = (s >> shift) & 0xFF;
        let dc = (d >> shift) & 0xFF;
        (sc + (dc * ia + 127) / 255).min(255) << shift
    };
    mix(24) | mix(16) | mix(8) | mix(0)
}

pub fn fill(dst: &mut [u32], dw: i32, dh: i32, r: Rect, color: u32) {
    let r = r.intersect(&Rect::new(0, 0, dw, dh));
    for y in r.y..r.y + r.h {
        let row = (y * dw) as usize;
        dst[row + r.x as usize..row + (r.x + r.w) as usize].fill(color);
    }
}

pub fn blit(dst: &mut [u32], dw: i32, dh: i32, to: Rect, clip: Rect, src: &Src, blend: bool) {
    if to.empty() || src.w <= 0 || src.h <= 0 {
        return;
    }
    let r = to.intersect(&clip).intersect(&Rect::new(0, 0, dw, dh));
    if r.empty() {
        return;
    }
    let [sx, sy, sw, sh] = src.area;
    let exact = sw == to.w as f64 && sh == to.h as f64 && sx.fract() == 0.0 && sy.fract() == 0.0;
    let cols: Vec<i32> = if exact { Vec::new() } else { (r.x..r.x + r.w).map(|x| (sx + (x - to.x) as f64 * sw / to.w as f64) as i32).collect() };
    for y in r.y..r.y + r.h {
        let fy = if exact { sy as i32 + (y - to.y) } else { (sy + (y - to.y) as f64 * sh / to.h as f64) as i32 };
        if fy < 0 || fy >= src.h {
            continue;
        }
        let drow = (y * dw) as usize;
        let srow = (fy * src.w) as usize;
        if exact {
            let x0 = sx as i32 + (r.x - to.x);
            let (a, b) = (x0.max(0), (x0 + r.w).min(src.w));
            if a >= b {
                continue;
            }
            let d0 = drow + (r.x + a - x0) as usize;
            let s = &src.px[srow + a as usize..srow + b as usize];
            let d = &mut dst[d0..d0 + s.len()];
            if blend {
                for (dp, &sp) in d.iter_mut().zip(s) {
                    *dp = over(sp, *dp);
                }
            } else {
                d.copy_from_slice(s);
            }
            continue;
        }
        for (x, &fx) in (r.x..r.x + r.w).zip(&cols) {
            if fx < 0 || fx >= src.w {
                continue;
            }
            let sp = src.px[srow + fx as usize];
            let dp = &mut dst[drow + x as usize];
            *dp = if blend { over(sp, *dp) } else { sp };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(&b), Rect::new(5, 5, 5, 5));
        assert_eq!(a.union(&b), Rect::new(0, 0, 15, 15));
        assert!(a.intersect(&Rect::new(20, 20, 1, 1)).empty());
    }

    #[test]
    fn blending_and_scaling() {
        let src = [0xFF00_00FFu32, 0x8000_0080, 0, 0xFFFF_FFFF];
        let mut dst = [0xFFFF_FFFFu32; 4];
        blit(&mut dst, 2, 2, Rect::new(0, 0, 2, 2), Rect::new(0, 0, 2, 2), &Src { px: &src, w: 2, h: 2, area: [0.0, 0.0, 2.0, 2.0] }, true);
        assert_eq!(dst[0], 0xFF00_00FF);
        assert_eq!(dst[1], 0xFF7F_7FFF);
        assert_eq!(dst[2], 0xFFFF_FFFF);
        let mut big = [0u32; 16];
        blit(&mut big, 4, 4, Rect::new(0, 0, 4, 4), Rect::new(0, 0, 4, 4), &Src { px: &src, w: 2, h: 2, area: [0.0, 0.0, 2.0, 2.0] }, false);
        assert_eq!(&big[..4], &[0xFF00_00FF, 0xFF00_00FF, 0x8000_0080, 0x8000_0080]);
        assert_eq!(big[15], 0xFFFF_FFFF);
    }
}
