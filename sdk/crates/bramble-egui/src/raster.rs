//! Draws egui's meshes on the processor.
//!
//! A frame is first turned into a list of draws: whole rectangles where two triangles make one
//! (every glyph, picture and plain background), single triangles otherwise. The changed area is
//! cut into tiles; each tile gets the numbers of the draws that touch it and is drawn by one
//! thread, starting at the last draw that hides everything below it. Triangles follow the
//! pixel-centre rule graphics processors use, so shared edges are drawn once.

use egui::epaint::{ClippedPrimitive, ImageData, Mesh, Primitive, TextureId, Vertex};
use egui::{TextureFilter, TextureOptions, TextureWrapMode, TexturesDelta};
use std::collections::HashMap;
use std::sync::Mutex;

use crate::pool::Pool;
use crate::span;

const TILE_W: i32 = 256;
const TILE_H: i32 = 64;
/// Below this many pixels waking other threads costs more than it saves.
const SPREAD: i64 = 48 * 1024;
const LEVELS: usize = 12;

/// Pixels: left, top, right, bottom; right and bottom are not part of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Area {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Area {
    pub fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Area {
        Area { x0, y0, x1, y1 }
    }

    pub fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }

    pub fn and(&self, o: &Area) -> Area {
        Area::new(self.x0.max(o.x0), self.y0.max(o.y0), self.x1.min(o.x1), self.y1.min(o.y1))
    }

    pub fn join(&self, o: &Area) -> Area {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Area::new(self.x0.min(o.x0), self.y0.min(o.y0), self.x1.max(o.x1), self.y1.max(o.y1))
    }

    pub fn pixels(&self) -> i64 {
        if self.is_empty() { 0 } else { (self.x1 - self.x0) as i64 * (self.y1 - self.y0) as i64 }
    }

    fn holds(&self, o: &Area) -> bool {
        self.x0 <= o.x0 && self.y0 <= o.y0 && self.x1 >= o.x1 && self.y1 >= o.y1
    }
}

/// The changed part of a picture of `w` by `h`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touched {
    pub part: Area,
    pub w: i32,
    pub h: i32,
}

fn note(all: &mut HashMap<TextureId, Touched>, id: TextureId, part: Area, w: usize, h: usize) {
    let t = all.entry(id).or_insert(Touched { part: Area::default(), w: w as i32, h: h as i32 });
    t.part = t.part.join(&part);
}

/// Puts a new picture of the same size in place of an old one. Tells what part of it is
/// different, and whether nothing in it can be seen through. A page of text is sent whole for
/// each typed letter, and only the line of that letter has to be drawn again.
fn replace(l: &mut Level, new: &[egui::Color32], pool: &Pool) -> (Area, bool) {
    const LINES: usize = 64;
    let w = l.w as usize;
    let bands: Vec<Mutex<(&mut [u32], Area, bool)>> =
        l.px.chunks_mut(w * LINES).map(|b| Mutex::new((b, Area::default(), true))).collect();
    pool.run(bands.len(), new.len() as i64 > SPREAD, &|n| {
        let mut band = bands[n].lock().unwrap();
        let (old, part, opaque) = &mut *band;
        let new = &new[n * w * LINES..][..old.len()];
        let mut and = u32::MAX;
        for (y, (o, c)) in old.chunks_exact_mut(w).zip(new.chunks_exact(w)).enumerate() {
            let mut diff = 0;
            for (o, c) in o.iter().zip(c) {
                let p = span::pixel(c.to_array());
                diff |= p ^ o;
                and &= p;
            }
            if diff == 0 {
                continue;
            }
            let differs = |(o, c): (&u32, &egui::Color32)| *o != span::pixel(c.to_array());
            let x0 = o.iter().zip(c).position(differs).unwrap_or(0);
            let x1 = o.iter().zip(c).rposition(differs).map_or(w, |x| x + 1);
            for (o, c) in o[x0..x1].iter_mut().zip(&c[x0..x1]) {
                *o = span::pixel(c.to_array());
            }
            let y = (n * LINES + y) as i32;
            *part = part.join(&Area::new(x0 as i32, y, x1 as i32, y + 1));
        }
        *opaque = and >> 24 == 255;
    });
    bands.into_iter().map(|b| b.into_inner().unwrap()).fold((Area::default(), true), |(a, o), (_, b, p)| (a.join(&b), o && p))
}

struct Level {
    w: i32,
    h: i32,
    px: Vec<u32>,
}

struct Texture {
    /// The picture, then half-size copies of it, made only for textures that ask for them.
    levels: Vec<Level>,
    options: TextureOptions,
    opaque: bool,
}

impl Texture {
    fn seal(&mut self) {
        self.opaque = self.levels[0].px.iter().all(|p| p >> 24 == 255);
        self.levels.truncate(1);
        if self.options.mipmap_mode.is_some() {
            while self.levels.len() < LEVELS {
                let last = &self.levels[self.levels.len() - 1];
                if last.w <= 1 && last.h <= 1 {
                    break;
                }
                let next = half(last);
                self.levels.push(next);
            }
        }
    }
}

fn half(l: &Level) -> Level {
    let (w, h) = ((l.w / 2).max(1), (l.h / 2).max(1));
    let at = |x: i32, y: i32| l.px[(y.min(l.h - 1) * l.w + x.min(l.w - 1)) as usize];
    let mut px = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let four = [at(2 * x, 2 * y), at(2 * x + 1, 2 * y), at(2 * x, 2 * y + 1), at(2 * x + 1, 2 * y + 1)];
            let rb: u32 = four.iter().map(|p| p & 0x00FF_00FF).sum();
            let ag: u32 = four.iter().map(|p| p >> 8 & 0x00FF_00FF).sum();
            px.push((rb + 0x0002_0002) >> 2 & 0x00FF_00FF | ((ag + 0x0002_0002) >> 2 & 0x00FF_00FF) << 8);
        }
    }
    Level { w, h, px }
}

/// A plane over the window: value at pixel (0, 0)'s centre, step to the right, step down.
#[derive(Clone, Copy, Debug)]
struct Plane {
    at: f32,
    dx: f32,
    dy: f32,
}

impl Plane {
    #[inline(always)]
    fn value(&self, x: i32, y: i32) -> f32 {
        self.at + self.dx * x as f32 + self.dy * y as f32
    }
}

#[derive(Clone, Copy)]
enum Fill {
    Solid(u32),
    /// Texture number, u and v in texels, the colour it is multiplied by.
    Image { texture: usize, u: Plane, v: Plane, color: u32 },
    /// r, g, b, a from 0 to 255.
    Shade { c: [Plane; 4], plain: bool },
    ImageShade { texture: usize, u: Plane, v: Plane, c: [Plane; 4] },
}

struct Draw {
    /// What it can touch, already cut to its clip rectangle.
    area: Area,
    fill: Fill,
    /// The three corners, or None for the whole of `area`.
    corners: Option<[(f32, f32); 3]>,
    opaque: bool,
}

pub struct Stats {
    pub draws: usize,
    pub pixels: i64,
    pub callbacks: usize,
}

pub struct Raster {
    textures: HashMap<TextureId, Texture>,
    pool: Pool,
    draws: Vec<Draw>,
    bins: Vec<Vec<u32>>,
    /// Pixels of pictures taken in since the last call of `set_textures` began.
    pub new_pixels: usize,
    /// The part of each picture that the last call of `set_textures` changed.
    pub touched: HashMap<TextureId, Touched>,
}

impl Default for Raster {
    fn default() -> Self {
        Raster::new(Pool::new())
    }
}

impl Raster {
    pub fn new(pool: Pool) -> Raster {
        Raster { textures: HashMap::new(), pool, draws: Vec::new(), bins: Vec::new(), new_pixels: 0, touched: HashMap::new() }
    }

    /// Takes the new and changed pictures of a frame. The ones to free go with `free`, after
    /// the frame was drawn.
    pub fn set_textures(&mut self, delta: &TexturesDelta) {
        self.new_pixels = 0;
        self.touched.clear();
        for (id, changes) in &delta.set {
            for change in changes {
                let ImageData::Color(image) = &change.image;
                let [w, h] = image.size;
                match change.pos {
                    None if self.textures.get(id).is_some_and(|t| t.levels[0].w as usize == w && t.levels[0].h as usize == h && w * h > 0) => {
                        let Some(t) = self.textures.get_mut(id) else { continue };
                        t.options = change.options;
                        let (part, opaque) = replace(&mut t.levels[0], &image.pixels, &self.pool);
                        self.new_pixels += w * h;
                        note(&mut self.touched, *id, part, w, h);
                        t.opaque = opaque;
                        if t.options.mipmap_mode.is_some() || t.levels.len() > 1 {
                            t.seal();
                        }
                        continue;
                    }
                    None => {
                        // A picture that is replaced again and again keeps its memory: new
                        // memory costs a page fault for every 4 KiB of it.
                        let old = self.textures.remove(id).and_then(|mut t| (!t.levels.is_empty()).then(|| t.levels.swap_remove(0).px));
                        let mut px = old.filter(|p| p.capacity() >= w * h && p.capacity() <= 2 * w * h).unwrap_or_default();
                        px.clear();
                        px.reserve_exact(w * h);
                        px.extend(image.pixels.iter().map(|c| span::pixel(c.to_array())));
                        self.new_pixels += px.len();
                        let level = Level { w: w as i32, h: h as i32, px };
                        self.textures.insert(*id, Texture { levels: vec![level], options: change.options, opaque: false });
                        self.touched.remove(id);
                        note(&mut self.touched, *id, Area::new(0, 0, w as i32, h as i32), w, h);
                    }
                    Some([x, y]) => {
                        let Some(t) = self.textures.get_mut(id) else { continue };
                        t.options = change.options;
                        let l = &mut t.levels[0];
                        if w == 0 || x + w > l.w as usize || y + h > l.h as usize {
                            continue;
                        }
                        self.new_pixels += w * h;
                        let (lw, lh) = (l.w as usize, l.h as usize);
                        note(&mut self.touched, *id, Area::new(x as i32, y as i32, (x + w) as i32, (y + h) as i32), lw, lh);
                        for (i, line) in image.pixels.chunks_exact(w).enumerate() {
                            let at = (y + i) * l.w as usize + x;
                            for (d, c) in l.px[at..at + w].iter_mut().zip(line) {
                                *d = span::pixel(c.to_array());
                            }
                        }
                    }
                }
                if let Some(t) = self.textures.get_mut(id) {
                    t.seal();
                }
            }
        }
    }

    pub fn free(&mut self, delta: &TexturesDelta) {
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    pub fn texture_bytes(&self) -> usize {
        self.textures.values().flat_map(|t| &t.levels).map(|l| l.px.len() * 4).sum()
    }

    /// Draws the meshes inside `changed` on `out`, which is `w` pixels wide. Each area is
    /// first filled with `back`. The areas must not overlap.
    pub fn paint(&mut self, meshes: &[ClippedPrimitive], ppp: f32, changed: &[Area], back: u32, out: &mut [u32], w: i32) -> Stats {
        let h = out.len() as i32 / w.max(1);
        let whole = Area::new(0, 0, w, h);
        let areas: Vec<Area> = changed.iter().map(|a| a.and(&whole)).filter(|a| !a.is_empty()).collect();
        let bounds = areas.iter().fold(Area::default(), |a, b| a.join(b));
        let mut stats = Stats { draws: 0, pixels: areas.iter().map(Area::pixels).sum(), callbacks: 0 };
        if areas.is_empty() {
            return stats;
        }
        let mut ids: HashMap<TextureId, usize> = HashMap::new();
        let mut used: Vec<&Texture> = Vec::new();
        self.draws.clear();
        for p in meshes {
            let r = p.clip_rect;
            let px = |v: f32| (v * ppp).round().clamp(-1.0e6, 1.0e6) as i32;
            let clip = Area::new(px(r.min.x), px(r.min.y), px(r.max.x), px(r.max.y)).and(&bounds);
            if clip.is_empty() {
                continue;
            }
            match &p.primitive {
                Primitive::Mesh(m) => {
                    let Some(t) = self.textures.get(&m.texture_id) else { continue };
                    let n = *ids.entry(m.texture_id).or_insert_with(|| {
                        used.push(t);
                        used.len() - 1
                    });
                    list(m, ppp, clip, n, t, &mut self.draws);
                }
                Primitive::Callback(_) => stats.callbacks += 1,
            }
        }
        stats.draws = self.draws.len();

        let mut tiles: Vec<Area> = Vec::new();
        for a in &areas {
            let mut y = a.y0;
            while y < a.y1 {
                let y1 = ((y.div_euclid(TILE_H) + 1) * TILE_H).min(a.y1);
                let mut x = a.x0;
                while x < a.x1 {
                    let x1 = ((x.div_euclid(TILE_W) + 1) * TILE_W).min(a.x1);
                    tiles.push(Area::new(x, y, x1, y1));
                    x = x1;
                }
                y = y1;
            }
        }
        // One list of draws for each place on the fixed grid; two areas can share a place.
        let (gx, gy) = ((w + TILE_W - 1) / TILE_W, (h + TILE_H - 1) / TILE_H);
        let need = (gx * gy) as usize;
        self.bins.iter_mut().for_each(Vec::clear);
        self.bins.resize_with(self.bins.len().max(need), Vec::new);
        for (i, d) in self.draws.iter().enumerate() {
            for ty in d.area.y0 / TILE_H..=(d.area.y1 - 1) / TILE_H {
                for tx in d.area.x0 / TILE_W..=(d.area.x1 - 1) / TILE_W {
                    self.bins[(ty * gx + tx) as usize].push(i as u32);
                }
            }
        }

        struct Out(*mut u32);
        // SAFETY: the tiles do not overlap, so no two threads write the same pixel.
        unsafe impl Sync for Out {}
        let target = Out(out.as_mut_ptr());
        let target = &target;
        let (draws, bins, used, tiles_ref) = (&self.draws, &self.bins, &used, &tiles);
        self.pool.run(tiles.len(), stats.pixels >= SPREAD, &|i| {
            let tile = tiles_ref[i];
            let bin = &bins[(tile.y0 / TILE_H * gx + tile.x0 / TILE_W) as usize];
            let row = |y: i32, x0: i32, x1: i32| {
                debug_assert!(x0 >= tile.x0 && x1 <= tile.x1 && y >= tile.y0 && y < tile.y1);
                unsafe { core::slice::from_raw_parts_mut(target.0.add((y * w + x0) as usize), (x1 - x0) as usize) }
            };
            let first = bin.iter().rposition(|&n| {
                let d = &draws[n as usize];
                d.opaque && d.corners.is_none() && d.area.holds(&tile)
            });
            if first.is_none() {
                (tile.y0..tile.y1).for_each(|y| row(y, tile.x0, tile.x1).fill(back));
            }
            for &n in &bin[first.unwrap_or(0)..] {
                let d = &draws[n as usize];
                let a = d.area.and(&tile);
                if !a.is_empty() {
                    draw(d, &a, used, &row);
                }
            }
        });
        stats
    }
}

/// Turns one mesh into draws.
fn list(m: &Mesh, ppp: f32, clip: Area, texture: usize, t: &Texture, out: &mut Vec<Draw>) {
    let v = |i: u32| m.vertices.get(i as usize);
    let font = m.texture_id == TextureId::default();
    let idx = &m.indices;
    let mut i = 0;
    while i + 3 <= idx.len() {
        let (Some(a), Some(b), Some(c)) = (v(idx[i]), v(idx[i + 1]), v(idx[i + 2])) else {
            i += 3;
            continue;
        };
        if i + 6 <= idx.len()
            && let Some(d) = fourth(m, &idx[i..i + 6])
            && let Some(q) = quad([a, b, c, d], ppp, clip, texture, t, font)
        {
            if !q.area.is_empty() {
                out.push(q);
            }
            i += 6;
            continue;
        }
        if let Some(d) = triangle([a, b, c], ppp, clip, texture, t, font) {
            out.push(d);
        }
        i += 3;
    }
}

/// The corner two triangles do not share, when the two make the pair egui builds rectangles of:
/// a b c, c b d.
fn fourth<'a>(m: &'a Mesh, i: &[u32]) -> Option<&'a Vertex> {
    (i[3] == i[2] && i[4] == i[1]).then(|| m.vertices.get(i[5] as usize)).flatten()
}

fn color(v: &Vertex) -> u32 {
    span::pixel(v.color.to_array())
}

/// First pixel whose centre is at or after `v`.
#[inline(always)]
fn edge(v: f32) -> i32 {
    (v - 0.5).ceil().clamp(-1.0e6, 1.0e6) as i32
}

/// A rectangle with sides along the pixels and one colour: left top, right top, left bottom,
/// right bottom.
fn quad([a, b, c, d]: [&Vertex; 4], ppp: f32, clip: Area, texture: usize, t: &Texture, font: bool) -> Option<Draw> {
    let one = a.color == b.color && a.color == c.color && a.color == d.color;
    let square = a.pos.y == b.pos.y && c.pos.y == d.pos.y && a.pos.x == c.pos.x && b.pos.x == d.pos.x;
    if !one || !square || a.pos.x > b.pos.x || a.pos.y > c.pos.y {
        return None;
    }
    let (l, r, top, bottom) = (a.pos.x * ppp, b.pos.x * ppp, a.pos.y * ppp, c.pos.y * ppp);
    let area = Area::new(edge(l), edge(top), edge(r), edge(bottom)).and(&clip);
    let col = color(a);
    let plain = font && [a, b, c, d].iter().all(|v| v.uv == egui::epaint::WHITE_UV);
    if plain {
        return Some(Draw { area, fill: Fill::Solid(col), corners: None, opaque: col >> 24 == 255 });
    }
    if a.uv.y != b.uv.y || c.uv.y != d.uv.y || a.uv.x != c.uv.x || b.uv.x != d.uv.x {
        return None;
    }
    if r - l <= 0.0 || bottom - top <= 0.0 {
        return Some(Draw { area: Area::default(), fill: Fill::Solid(0), corners: None, opaque: false });
    }
    let (tw, th) = (t.levels[0].w as f32, t.levels[0].h as f32);
    let du = (b.uv.x - a.uv.x) * tw / (r - l);
    let dv = (c.uv.y - a.uv.y) * th / (bottom - top);
    let u = Plane { at: a.uv.x * tw + (0.5 - l) * du, dx: du, dy: 0.0 };
    let v = Plane { at: a.uv.y * th + (0.5 - top) * dv, dx: 0.0, dy: dv };
    Some(Draw { area, fill: Fill::Image { texture, u, v, color: col }, corners: None, opaque: t.opaque && col == 0xFFFF_FFFF })
}

fn triangle(v: [&Vertex; 3], ppp: f32, clip: Area, texture: usize, t: &Texture, font: bool) -> Option<Draw> {
    let p = v.map(|v| (v.pos.x * ppp, v.pos.y * ppp));
    if p.iter().any(|p| !p.0.is_finite() || !p.1.is_finite()) {
        return None;
    }
    let lo = |f: fn(&(f32, f32)) -> f32| p.iter().map(f).fold(f32::MAX, f32::min);
    let hi = |f: fn(&(f32, f32)) -> f32| p.iter().map(f).fold(f32::MIN, f32::max);
    let area = Area::new(edge(lo(|p| p.0)), edge(lo(|p| p.1)), edge(hi(|p| p.0)), edge(hi(|p| p.1))).and(&clip);
    if area.is_empty() {
        return None;
    }
    let one = v[0].color == v[1].color && v[0].color == v[2].color;
    let plain = font && v.iter().all(|v| v.uv == egui::epaint::WHITE_UV);
    if one && color(v[0]) == 0 {
        return None;
    }
    if one && plain {
        return Some(Draw { area, fill: Fill::Solid(color(v[0])), corners: Some(p), opaque: false });
    }
    let (ax, ay) = (p[1].0 - p[0].0, p[1].1 - p[0].1);
    let (bx, by) = (p[2].0 - p[0].0, p[2].1 - p[0].1);
    let det = ax * by - bx * ay;
    if det.abs() < 1.0e-6 {
        return None;
    }
    let plane = |f: &dyn Fn(&Vertex) -> f32| {
        let (f0, f1, f2) = (f(v[0]), f(v[1]), f(v[2]));
        let (da, db) = (f1 - f0, f2 - f0);
        let dx = (da * by - db * ay) / det;
        let dy = (db * ax - da * bx) / det;
        Plane { at: f0 + (0.5 - p[0].0) * dx + (0.5 - p[0].1) * dy, dx, dy }
    };
    let (tw, th) = (t.levels[0].w as f32, t.levels[0].h as f32);
    let (u, w) = (plane(&|v| v.uv.x * tw), plane(&|v| v.uv.y * th));
    let fill = if one {
        Fill::Image { texture, u, v: w, color: color(v[0]) }
    } else {
        let c = [0usize, 1, 2, 3].map(|i| plane(&|v| f32::from(v.color.to_array()[i])));
        let clean = v.iter().all(|v| span::is_premultiplied(color(v)));
        if plain { Fill::Shade { c, plain: clean } } else { Fill::ImageShade { texture, u, v: w, c } }
    };
    Some(Draw { area, fill, corners: Some(p), opaque: false })
}

/// Where the edges cut row `y`: pixels whose centre lies inside, left included.
#[inline]
fn cut(c: &[(f32, f32); 3], y: i32) -> Option<(i32, i32)> {
    let yc = y as f32 + 0.5;
    let (mut l, mut r) = (f32::MAX, f32::MIN);
    for (a, b) in [(c[0], c[1]), (c[1], c[2]), (c[2], c[0])] {
        // The same two corners give the same number whichever triangle asks.
        let (a, b) = if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) };
        if a.1 <= yc && yc < b.1 {
            let x = a.0 + (yc - a.1) * ((b.0 - a.0) / (b.1 - a.1));
            l = l.min(x);
            r = r.max(x);
        }
    }
    (l < r).then(|| (edge(l), edge(r)))
}

fn draw<'a>(d: &Draw, a: &Area, textures: &[&Texture], row: &dyn Fn(i32, i32, i32) -> &'a mut [u32]) {
    for y in a.y0..a.y1 {
        let (x0, x1) = match &d.corners {
            None => (a.x0, a.x1),
            Some(c) => match cut(c, y) {
                Some((l, r)) => (l.max(a.x0), r.min(a.x1)),
                None => continue,
            },
        };
        if x0 >= x1 {
            continue;
        }
        let line = row(y, x0, x1);
        match &d.fill {
            Fill::Solid(s) => span::blend_solid(line, *s),
            Fill::Image { texture, u, v, color } => image(line, textures[*texture], u, v, *color, x0, y),
            Fill::Shade { c, plain } => shade(line, c, *plain, x0, y),
            Fill::ImageShade { texture, u, v, c } => {
                let t = textures[*texture];
                let s = Sampler::new(t, u, v);
                for (i, p) in line.iter_mut().enumerate() {
                    let x = x0 + i as i32;
                    let tint = pack(c.map(|c| c.value(x, y)));
                    *p = span::over_any(*p, span::tint(s.at(u.value(x, y), v.value(x, y)), tint));
                }
            }
        }
    }
}

#[inline(always)]
fn pack(c: [f32; 4]) -> u32 {
    let b = c.map(|v| (v + 0.5).clamp(0.0, 255.0) as u32);
    b[3] << 24 | b[0] << 16 | b[1] << 8 | b[2]
}

/// Colours along a row, in steps of 1/65536. Start and step come from the triangle and not from
/// the piece drawn, so a part of a row has the same colours as the whole of it.
fn shade(line: &mut [u32], c: &[Plane; 4], plain: bool, x: i32, y: i32) {
    let fix = |v: f64| (v * 65536.0) as i64;
    let mut at: [i32; 4] = [0; 4];
    let mut step: [i32; 4] = [0; 4];
    for i in 0..4 {
        let s = fix(f64::from(c[i].dx));
        let start = fix(f64::from(c[i].at) + f64::from(c[i].dy) * f64::from(y)) + 0x8000 + s * i64::from(x);
        at[i] = start.clamp(-(1 << 30), 1 << 30) as i32;
        step[i] = s.clamp(-(1 << 30), 1 << 30) as i32;
    }
    for p in line {
        let b = at.map(|v| (v >> 16).clamp(0, 255) as u32);
        let s = b[3] << 24 | b[0] << 16 | b[1] << 8 | b[2];
        if s != 0 {
            // Rounding can leave a channel one above the alpha; that still needs the clamp.
            *p = if plain && b[3] == 255 { s } else { span::over_any(*p, s) };
        }
        for i in 0..4 {
            at[i] = at[i].wrapping_add(step[i]);
        }
    }
}

struct Sampler<'a> {
    l: &'a Level,
    scale: f32,
    linear: bool,
    wrap: TextureWrapMode,
}

impl<'a> Sampler<'a> {
    fn new(t: &'a Texture, u: &Plane, v: &Plane) -> Sampler<'a> {
        let step = (u.dx.abs().max(u.dy.abs())).max(v.dx.abs().max(v.dy.abs()));
        let shrunk = step > 1.0 + 1.0e-3;
        let mut level = 0;
        if shrunk && t.levels.len() > 1 {
            level = (step.log2().round().max(0.0) as usize).min(t.levels.len() - 1);
        }
        let filter = if shrunk { t.options.minification } else { t.options.magnification };
        Sampler { l: &t.levels[level], scale: 1.0 / (1u32 << level) as f32, linear: filter == TextureFilter::Linear, wrap: t.options.wrap_mode }
    }

    #[inline(always)]
    fn wrapped(&self, i: i32, n: i32) -> i32 {
        match self.wrap {
            TextureWrapMode::ClampToEdge => i.clamp(0, n - 1),
            TextureWrapMode::Repeat => i.rem_euclid(n),
            TextureWrapMode::MirroredRepeat => {
                let j = i.rem_euclid(2 * n);
                if j < n { j } else { 2 * n - 1 - j }
            }
        }
    }

    #[inline(always)]
    fn texel(&self, x: i32, y: i32) -> u32 {
        self.l.px[(self.wrapped(y, self.l.h) * self.l.w + self.wrapped(x, self.l.w)) as usize]
    }

    #[inline(always)]
    fn at(&self, u: f32, v: f32) -> u32 {
        let (u, v) = (u * self.scale, v * self.scale);
        if !self.linear {
            return self.texel(u.floor() as i32, v.floor() as i32);
        }
        let (u, v) = (((u - 0.5) * 256.0).round() as i32, ((v - 0.5) * 256.0).round() as i32);
        let (x, y, fx, fy) = (u >> 8, v >> 8, u as u32 & 255, v as u32 & 255);
        mix(mix(self.texel(x, y), self.texel(x + 1, y), fx), mix(self.texel(x, y + 1), self.texel(x + 1, y + 1), fx), fy)
    }
}

/// a where f is 0, nearly b where it is 255.
#[inline(always)]
fn mix(a: u32, b: u32, f: u32) -> u32 {
    let g = 256 - f;
    let rb = ((a & 0x00FF_00FF) * g + (b & 0x00FF_00FF) * f + 0x0080_0080) >> 8 & 0x00FF_00FF;
    let ag = ((a >> 8 & 0x00FF_00FF) * g + (b >> 8 & 0x00FF_00FF) * f + 0x0080_0080) & 0xFF00_FF00;
    rb | ag
}

fn image(line: &mut [u32], t: &Texture, u: &Plane, v: &Plane, color: u32, x: i32, y: i32) {
    let s = Sampler::new(t, u, v);
    let l = s.l;
    let n = line.len() as i32;
    let (u0, v0) = (u.value(x, y), v.value(x, y));
    // Whole rows can be copied when a texel is a pixel and the texels lie on the pixels:
    // text, and pictures shown at their own size.
    if v.dx == 0.0 && (u.dx - 1.0).abs() * (n as f32) < 0.05 {
        let (cu, cv) = (u0 - 0.5, v0 - 0.5);
        let (iu, iv) = (cu.round(), cv.round());
        let on = !s.linear || ((cu - iu).abs() < 0.03 && (cv - iv).abs() < 0.03);
        let (iu, iv) = if s.linear { (iu as i32, iv as i32) } else { (u0.floor() as i32, v0.floor() as i32) };
        if on && s.scale == 1.0 && iu >= 0 && iu + n <= l.w && iv >= 0 && iv < l.h {
            let at = (iv * l.w + iu) as usize;
            return span::blend_tinted(line, &l.px[at..at + n as usize], color);
        }
    }
    // Otherwise sample a run into a small buffer and blend that.
    let mut run = [0u32; 128];
    let mut x = x;
    let inside = s.linear && v.dx == 0.0 && s.wrap == TextureWrapMode::ClampToEdge;
    for part in line.chunks_mut(run.len()) {
        let out = &mut run[..part.len()];
        if inside {
            across(&s, u, v.value(x, y), out, x, y);
        } else {
            for (i, p) in out.iter_mut().enumerate() {
                let x = x + i as i32;
                *p = s.at(u.value(x, y), v.value(x, y));
            }
        }
        span::blend_tinted(part, out, color);
        x += part.len() as i32;
    }
}

/// A run of a picture that is scaled but not turned: both source rows are the same all along.
fn across(s: &Sampler<'_>, u: &Plane, v: f32, out: &mut [u32], x: i32, y: i32) {
    let l = s.l;
    let v = ((v * s.scale - 0.5) * 256.0).round() as i32;
    let (iy, fy) = (v >> 8, v as u32 & 255);
    let line = |i: i32| &l.px[(i.clamp(0, l.h - 1) * l.w) as usize..][..l.w as usize];
    let (top, low) = (line(iy), line(iy + 1));
    let last = l.w - 1;
    let step = (u.dx as f64 * s.scale as f64 * 65536.0) as i64;
    let mut at = ((u.value(x, y) as f64 * s.scale as f64 - 0.5) * 65536.0) as i64;
    for p in out {
        let i = (at >> 16) as i32;
        let fx = (at >> 8) as u32 & 255;
        let (a, b) = (i.clamp(0, last) as usize, (i + 1).clamp(0, last) as usize);
        let t = mix(top[a], top[b], fx);
        *p = if fy == 0 { t } else { mix(t, mix(low[a], low[b], fx), fy) };
        at += step;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{Color32, ColorImage, ImageDelta};
    use egui::{Pos2, Rect, pos2};

    fn raster() -> Raster {
        let mut r = Raster::new(Pool::with_threads(2));
        let mut d = TexturesDelta::default();
        d.push(TextureId::default(), ImageDelta::full(ColorImage::filled([4, 4], Color32::WHITE), TextureOptions::LINEAR));
        r.set_textures(&d);
        d.clear();
        r
    }

    fn mesh(m: Mesh) -> Vec<ClippedPrimitive> {
        vec![ClippedPrimitive { clip_rect: Rect::EVERYTHING, primitive: Primitive::Mesh(m) }]
    }

    fn paint(r: &mut Raster, m: &[ClippedPrimitive], w: i32, h: i32) -> Vec<u32> {
        let mut out = vec![0xFF00_0000; (w * h) as usize];
        r.paint(m, 1.0, &[Area::new(0, 0, w, h)], 0xFF00_0000, &mut out, w);
        out
    }

    #[test]
    fn a_rectangle_covers_exactly_its_pixels() {
        let mut m = Mesh::default();
        m.add_colored_rect(Rect::from_min_max(pos2(3.0, 2.0), pos2(7.0, 5.0)), Color32::RED);
        let out = paint(&mut raster(), &mesh(m), 10, 8);
        for y in 0..8 {
            for x in 0..10 {
                let inside = (3..7).contains(&x) && (2..5).contains(&y);
                assert_eq!(out[y * 10 + x], if inside { 0xFFFF_0000 } else { 0xFF00_0000 }, "{x} {y}");
            }
        }
    }

    /// A half-clear fan over a tilted square: a pixel drawn twice or never shows as another value.
    #[test]
    fn shared_edges_are_drawn_once() {
        let mut m = Mesh::default();
        let half = Color32::from_rgba_premultiplied(100, 0, 0, 128);
        let (c, n) = (pos2(150.3, 151.7), 23);
        m.colored_vertex(c, half);
        for i in 0..n {
            let a = i as f32 / n as f32 * core::f32::consts::TAU;
            m.colored_vertex(pos2(c.x + 140.0 * a.cos(), c.y + 140.0 * a.sin()), half);
        }
        for i in 0..n {
            m.add_triangle(0, 1 + i, 1 + (i + 1) % n);
        }
        let out = paint(&mut raster(), &mesh(m), 300, 300);
        for y in 0..300 {
            for x in 0..300 {
                let d = ((x as f32 + 0.5 - c.x).powi(2) + (y as f32 + 0.5 - c.y).powi(2)).sqrt();
                let p = out[y * 300 + x];
                if d < 136.0 {
                    assert_eq!(p, 0xFF64_0000, "{x} {y}");
                }
                if d > 141.0 {
                    assert_eq!(p, 0xFF00_0000, "{x} {y}");
                }
            }
        }
    }

    #[test]
    fn a_picture_at_its_own_size_is_copied_exactly() {
        let mut r = raster();
        let id = TextureId::User(7);
        let pixels: Vec<Color32> = (0..64 * 48).map(|i| Color32::from_rgb((i % 251) as u8, (i / 64) as u8, 9)).collect();
        let mut d = TexturesDelta::default();
        d.push(id, ImageDelta::full(ColorImage::new([64, 48], pixels.clone()), TextureOptions::LINEAR));
        r.set_textures(&d);
        d.clear();
        let mut m = Mesh::with_texture(id);
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        m.add_rect_with_uv(Rect::from_min_max(pos2(5.0, 6.0), pos2(69.0, 54.0)), uv, Color32::WHITE);
        let out = paint(&mut r, &mesh(m), 80, 60);
        for y in 0..48 {
            for x in 0..64 {
                assert_eq!(out[(y + 6) * 80 + x + 5], span::pixel(pixels[y * 64 + x].to_array()));
            }
        }
    }

    #[test]
    fn a_flat_picture_stays_flat_at_any_size() {
        let mut r = raster();
        let id = TextureId::User(3);
        let gray = Color32::from_rgb(90, 120, 200);
        for (options, size) in [(TextureOptions::LINEAR, 33.3), (TextureOptions::NEAREST, 500.0), (TextureOptions::LINEAR.with_mipmap_mode(Some(TextureFilter::Linear)), 21.0)] {
            let mut d = TexturesDelta::default();
            d.push(id, ImageDelta::full(ColorImage::filled([100, 100], gray), options));
            r.set_textures(&d);
            d.clear();
            let mut m = Mesh::with_texture(id);
            let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
            m.add_rect_with_uv(Rect::from_min_max(pos2(0.0, 0.0), pos2(size, size)), uv, Color32::WHITE);
            let out = paint(&mut r, &mesh(m), 600, 600);
            let n = size as usize - 1;
            for y in 0..n {
                assert!(out[y * 600..y * 600 + n].iter().all(|&p| p == span::pixel(gray.to_array())));
            }
        }
    }

    /// Drawing only a part must give the same pixels as drawing everything.
    #[test]
    fn a_part_is_the_same_as_the_whole() {
        let mut m = Mesh::default();
        m.add_colored_rect(Rect::from_min_max(pos2(0.0, 0.0), pos2(700.0, 400.0)), Color32::from_gray(230));
        for i in 0..200 {
            let (x, y) = ((i * 37 % 650) as f32, (i * 53 % 370) as f32);
            m.colored_vertex(pos2(x, y), Color32::from_rgba_premultiplied(20, 90, 60, 120));
            m.colored_vertex(pos2(x + 61.3, y + 11.1), Color32::TRANSPARENT);
            m.colored_vertex(pos2(x + 9.7, y + 48.9), Color32::from_rgb(200, 10, 10));
            let n = m.vertices.len() as u32;
            m.add_triangle(n - 3, n - 2, n - 1);
        }
        let m = mesh(m);
        let mut r = raster();
        let whole = paint(&mut r, &m, 700, 400);
        let mut part = vec![0x1234_5678u32; 700 * 400];
        let areas = [Area::new(13, 21, 333, 97), Area::new(400, 90, 699, 391)];
        r.paint(&m, 1.0, &areas, 0xFF00_0000, &mut part, 700);
        for y in 0..400 {
            for x in 0..700 {
                let i = (y * 700 + x) as usize;
                let inside = areas.iter().any(|a| x >= a.x0 && x < a.x1 && y >= a.y0 && y < a.y1);
                assert_eq!(part[i], if inside { whole[i] } else { 0x1234_5678 }, "{x} {y}");
            }
        }
    }
}
