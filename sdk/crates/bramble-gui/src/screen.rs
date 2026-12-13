use alloc::string::String;
use alloc::vec::Vec;

use crate::font::{blend, rgb};

const UPPER_HALF: char = '\u{2580}';
const LOWER_HALF: char = '\u{2584}';
const LIGHT_SHADE: char = '\u{2591}';
const MEDIUM_SHADE: char = '\u{2592}';
const DARK_SHADE: char = '\u{2593}';
const FULL_BLOCK: char = '\u{2588}';

pub struct Screen {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl Screen {
    pub fn new(w: i32, h: i32, color: u32) -> Self {
        let (w, h) = (w.max(1), h.max(1));
        Self { w, h, px: alloc::vec![color; (w * h) as usize] }
    }

    pub fn resize(&mut self, w: i32, h: i32, color: u32) {
        let (w, h) = (w.max(1), h.max(1));
        let n = (w * h) as usize;
        let cap = self.px.capacity();
        if n > cap || n < cap / 4 {
            self.px = Vec::new();
            self.px.reserve_exact(n + n / 4);
        }
        self.px.clear();
        self.px.resize(n, color);
        self.w = w;
        self.h = h;
    }

    pub fn from_image(image: &crate::image::Image, background: u32) -> Self {
        let mut out = Self::new(image.w as i32, image.h as i32, background);
        for (dst, &src) in out.px.iter_mut().zip(&image.px) {
            *dst = blend(background, un_premultiply(src));
        }
        out
    }

    #[inline]
    pub fn at(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            0
        } else {
            self.px[(y * self.w + x) as usize]
        }
    }

    #[inline]
    pub fn set(&mut self, x: i32, y: i32, color: u32) {
        if x >= 0 && y >= 0 && x < self.w && y < self.h {
            self.px[(y * self.w + x) as usize] = color;
        }
    }

    #[inline]
    pub fn blend_at(&mut self, x: i32, y: i32, color: u32) {
        if x >= 0 && y >= 0 && x < self.w && y < self.h {
            let i = (y * self.w + x) as usize;
            self.px[i] = blend(self.px[i], color);
        }
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        if x0 >= x1 {
            return;
        }
        for row in y0..y1 {
            let start = (row * self.w + x0) as usize;
            for p in &mut self.px[start..start + (x1 - x0) as usize] {
                *p = blend(*p, color);
            }
        }
    }

    pub fn clear(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        if x0 >= x1 {
            return;
        }
        for row in y0..y1 {
            let start = (row * self.w + x0) as usize;
            self.px[start..start + (x1 - x0) as usize].fill(color);
        }
    }

    pub fn border(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        self.fill(x, y, w, 1, color);
        self.fill(x, y + h - 1, w, 1, color);
        self.fill(x, y, 1, h, color);
        self.fill(x + w - 1, y, 1, h, color);
    }

    pub fn checker(&mut self, cell: i32, light: u32, dark: u32) {
        let cell = cell.max(1);
        for y in 0..self.h {
            for x in 0..self.w {
                let c = if ((x / cell) + (y / cell)) % 2 == 0 { light } else { dark };
                let i = (y * self.w + x) as usize;
                self.px[i] = c;
            }
        }
    }

    pub fn blit(&mut self, src: &Screen, x: i32, y: i32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + src.w).min(self.w);
        let y1 = (y + src.h).min(self.h);
        for row in y0..y1 {
            for col in x0..x1 {
                let s = src.px[((row - y) * src.w + (col - x)) as usize];
                let d = (row * self.w + col) as usize;
                self.px[d] = blend(self.px[d], s);
            }
        }
    }

    pub fn blit_scaled(&mut self, src: &Screen, sx: i32, sy: i32, sw: i32, sh: i32, x: i32, y: i32, dw: i32, dh: i32) {
        if sw <= 0 || sh <= 0 || dw <= 0 || dh <= 0 {
            return;
        }
        for row in 0..dh {
            let ty = y + row;
            if ty < 0 || ty >= self.h {
                continue;
            }
            let src_y = sy + row * sh / dh;
            for col in 0..dw {
                let tx = x + col;
                if tx < 0 || tx >= self.w {
                    continue;
                }
                let src_x = sx + col * sw / dw;
                let s = src.at(src_x, src_y);
                let d = (ty * self.w + tx) as usize;
                self.px[d] = blend(self.px[d], s);
            }
        }
    }

    pub fn text(&mut self, face: &mut crate::font::Face, x: i32, baseline: i32, size: f32, text: &str, color: u32) -> i32 {
        face.draw(&mut self.px, self.w, self.h, x as f32, baseline, size, text, color).ceil() as i32
    }

    pub fn average(&self, x: i32, y: i32, w: i32, h: i32) -> u32 {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        let mut r = 0u64;
        let mut g = 0u64;
        let mut b = 0u64;
        let mut n = 0u64;
        for row in y0..y1 {
            for col in x0..x1 {
                let p = self.px[(row * self.w + col) as usize];
                r += ((p >> 16) & 0xFF) as u64;
                g += ((p >> 8) & 0xFF) as u64;
                b += (p & 0xFF) as u64;
                n += 1;
            }
        }
        if n == 0 {
            return rgb(0, 0, 0);
        }
        rgb((r / n) as u8, (g / n) as u8, (b / n) as u8)
    }

    pub fn palette(&self, color: u32) -> u8 {
        let r = ((color >> 16) & 0xFF) as i32;
        let g = ((color >> 8) & 0xFF) as i32;
        let b = (color & 0xFF) as i32;
        let step = |v: i32| -> i32 {
            if v < 48 {
                0
            } else if v < 115 {
                1
            } else {
                (v - 35) / 40
            }
        };
        (16 + 36 * step(r) + 6 * step(g) + step(b)) as u8
    }

    pub fn cells(&self, x: i32, y: i32, cols: usize, rows: usize) -> Cells {
        let mut out = Cells { rows: Vec::with_capacity(rows), cols };
        for row in 0..rows {
            let mut text = String::with_capacity(cols * 3);
            let mut colors = Vec::with_capacity(cols);
            for col in 0..cols {
                let px = x + col as i32;
                let py = y + (row * 2) as i32;
                let top = self.average(px, py, 1, 1);
                let bottom = self.average(px, py + 1, 1, 1);
                let lum_top = luminance(top);
                let lum_bottom = luminance(bottom);
                let (fg, bg, ch) = if (lum_top - lum_bottom).abs() < 24 {
                    let lum = (lum_top + lum_bottom) / 2;
                    let ch = if lum < 40 {
                        ' '
                    } else if lum < 90 {
                        LIGHT_SHADE
                    } else if lum < 140 {
                        MEDIUM_SHADE
                    } else if lum < 190 {
                        DARK_SHADE
                    } else {
                        FULL_BLOCK
                    };
                    (rgb(0, 0, 0), top, ch)
                } else if lum_top >= lum_bottom {
                    (top, bottom, UPPER_HALF)
                } else {
                    (bottom, top, LOWER_HALF)
                };
                colors.push((self.palette(fg), self.palette(bg)));
                text.push(ch);
            }
            out.rows.push((text, colors));
        }
        out
    }

    pub fn frame(&self, cols: usize, rows: usize) -> String {
        let cells = self.cells(0, 0, cols, rows);
        let mut out = String::with_capacity(cols * rows * 20);
        for (row, (text, colors)) in cells.rows.iter().enumerate() {
            if row > 0 {
                out.push('\n');
            }
            let mut last = u32::MAX;
            for (ch, &(fg, bg)) in text.chars().zip(colors) {
                let key = ((fg as u32) << 8) | bg as u32;
                if key != last {
                    push_color(&mut out, fg, false);
                    push_color(&mut out, bg, true);
                    last = key;
                }
                out.push(ch);
            }
            out.push_str("\x1b[0m");
        }
        out
    }
}

pub struct Cells {
    pub cols: usize,
    pub rows: Vec<(String, Vec<(u8, u8)>)>,
}

pub fn luminance(color: u32) -> i32 {
    let r = ((color >> 16) & 0xFF) as i32;
    let g = ((color >> 8) & 0xFF) as i32;
    let b = (color & 0xFF) as i32;
    (r * 30 + g * 59 + b * 11) / 100
}

fn push_color(out: &mut String, index: u8, background: bool) {
    use core::fmt::Write;
    let _ = write!(out, "\x1b[{}8;5;{}m", if background { '4' } else { '3' }, index);
}

pub fn un_premultiply(p: u32) -> u32 {
    let a = p >> 24;
    if a == 0 {
        return 0;
    }
    if a == 255 {
        return p;
    }
    let f = |s: u32| (((p >> s) & 0xFF) * 255 / a).min(255) as u32;
    a << 24 | f(16) << 16 | f(8) << 8 | f(0)
}
