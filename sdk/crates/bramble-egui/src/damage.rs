//! What changed since the last frame.
//!
//! egui describes the whole window every time. The list of shapes is compared with the last one;
//! shapes that are the same are not drawn again, and when all are the same nothing is.

use egui::epaint::{ClippedShape, Shape};
use egui::{Rect, TextureId};
use std::collections::HashMap;
use std::sync::Arc;

use crate::raster::{Area, Touched};

type Changed = HashMap<TextureId, Touched>;

const AREAS_MAX: usize = 6;

/// The same picture? Text and meshes are shared from frame to frame, so most answers are a
/// comparison of two addresses.
fn same(a: &Shape, b: &Shape) -> bool {
    match (a, b) {
        (Shape::Text(x), Shape::Text(y)) if Arc::ptr_eq(&x.galley, &y.galley) => {
            x.pos == y.pos
                && x.angle == y.angle
                && x.underline == y.underline
                && x.fallback_color == y.fallback_color
                && x.override_text_color == y.override_text_color
                && x.opacity_factor == y.opacity_factor
        }
        (Shape::Mesh(x), Shape::Mesh(y)) => Arc::ptr_eq(x, y) || x == y,
        (Shape::PaintChunk(x), Shape::PaintChunk(y)) => {
            Arc::ptr_eq(x, y) || (x.len() == y.len() && x.iter().zip(y.iter()).all(|(a, b)| same_clipped(a, b)))
        }
        (Shape::Vec(x), Shape::Vec(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b)),
        // What a callback draws is its own business.
        (Shape::Callback(_), Shape::Callback(_)) => false,
        _ => a == b,
    }
}

fn same_clipped(a: &ClippedShape, b: &ClippedShape) -> bool {
    a.clip_rect == b.clip_rect && a.transform_after_tessellation == b.transform_after_tessellation && same(&a.shape, &b.shape)
}

fn uses(s: &Shape, changed: &Changed) -> bool {
    match s {
        Shape::Vec(v) => v.iter().any(|s| uses(s, changed)),
        Shape::PaintChunk(v) => v.iter().any(|s| uses(&s.shape, changed)),
        Shape::Mesh(_) | Shape::Rect(_) => changed.contains_key(&s.texture_id()),
        _ => false,
    }
}

/// Where a shape can draw, in points.
fn bounds(s: &ClippedShape) -> Rect {
    let r = s.transform_after_tessellation * s.shape.visual_bounding_rect();
    // Soft edges reach a pixel further, and text is moved to whole pixels.
    r.expand(1.5).intersect(s.clip_rect)
}

fn pixels(r: Rect, ppp: f32) -> Area {
    if !r.is_positive() || r.any_nan() {
        return Area::default();
    }
    let f = |v: f32| (v * ppp).clamp(-1.0e6, 1.0e6);
    Area::new(f(r.min.x).floor() as i32, f(r.min.y).floor() as i32, f(r.max.x).ceil() as i32, f(r.max.y).ceil() as i32)
}

/// Where a shape shows the changed part of its picture: only that part when the picture lies
/// straight on the screen, everything otherwise.
fn redraw(s: &ClippedShape, textures: &Changed, ppp: f32) -> Area {
    let all = pixels(bounds(s), ppp);
    let (on, uv) = match &s.shape {
        Shape::Rect(r) => match &r.brush {
            Some(b) => (r.rect, b.uv),
            None => return all,
        },
        Shape::Mesh(m) if m.vertices.len() == 4 => {
            let mut on = Rect::NOTHING;
            let mut uv = Rect::NOTHING;
            for v in &m.vertices {
                on.extend_with(v.pos);
                uv.extend_with(v.uv);
            }
            let straight = m.vertices.iter().all(|v| {
                (v.pos.x == on.min.x && v.uv.x == uv.min.x || v.pos.x == on.max.x && v.uv.x == uv.max.x)
                    && (v.pos.y == on.min.y && v.uv.y == uv.min.y || v.pos.y == on.max.y && v.uv.y == uv.max.y)
            });
            if !straight {
                return all;
            }
            (on, uv)
        }
        _ => return all,
    };
    let Some(t) = textures.get(&s.shape.texture_id()) else { return all };
    if t.part.is_empty() {
        return Area::default();
    }
    if !(uv.is_positive() && on.is_positive()) || uv.min.x < 0.0 || uv.min.y < 0.0 || uv.max.x > 1.0 || uv.max.y > 1.0 {
        return all;
    }
    // A texel further on each side: scaled pictures mix neighbours.
    let at = |x: i32, y: i32| {
        let u = (x as f32 / t.w as f32 - uv.min.x) / uv.width();
        let v = (y as f32 / t.h as f32 - uv.min.y) / uv.height();
        on.min + egui::vec2(u * on.width(), v * on.height())
    };
    let part = Rect::from_min_max(at(t.part.x0 - 1, t.part.y0 - 1), at(t.part.x1 + 1, t.part.y1 + 1));
    pixels((s.transform_after_tessellation * part).expand(0.5 / ppp).intersect(s.clip_rect), ppp).and(&all)
}

/// Areas that do not overlap, a few at most.
#[derive(Default)]
pub struct Areas(Vec<Area>);

impl Areas {
    pub fn add(&mut self, a: Area) {
        if a.is_empty() {
            return;
        }
        let mut a = a;
        // Take in every area it touches; that can make it touch more.
        while let Some(i) = self.0.iter().position(|b| !a.and(b).is_empty()) {
            a = a.join(&self.0.swap_remove(i));
        }
        self.0.push(a);
        if self.0.len() > AREAS_MAX {
            // The pair that grows least together.
            let mut best = (i64::MAX, 0, 1);
            for i in 0..self.0.len() {
                for j in i + 1..self.0.len() {
                    let (x, y) = (&self.0[i], &self.0[j]);
                    let more = x.join(y).pixels() - x.pixels() - y.pixels();
                    if more < best.0 {
                        best = (more, i, j);
                    }
                }
            }
            let b = self.0.swap_remove(best.2);
            let a = self.0.swap_remove(best.1);
            self.add(a.join(&b));
        }
    }

    pub fn list(&self) -> &[Area] {
        &self.0
    }
}

/// The areas that differ between two frames.
pub fn changed(old: &[ClippedShape], new: &[ClippedShape], textures: &Changed, ppp: f32, window: Area) -> Areas {
    let mut out = Areas::default();
    if old.len() == new.len() {
        for (a, b) in old.iter().zip(new) {
            if !same_clipped(a, b) {
                out.add(pixels(bounds(a), ppp).and(&window));
                out.add(pixels(bounds(b), ppp).and(&window));
            } else if !textures.is_empty() && uses(&b.shape, textures) {
                out.add(redraw(b, textures, ppp).and(&window));
            }
        }
        return out;
    }
    let mut add = |s: &ClippedShape| out.add(pixels(bounds(s), ppp).and(&window));
    let head = old.iter().zip(new).take_while(|(a, b)| same_clipped(a, b)).count();
    let most = old.len().min(new.len()) - head;
    let tail = old.iter().rev().zip(new.iter().rev()).take(most).take_while(|(a, b)| same_clipped(a, b)).count();
    old[head..old.len() - tail].iter().for_each(&mut add);
    new[head..new.len() - tail].iter().for_each(&mut add);
    if !textures.is_empty() {
        let kept = new[..head].iter().chain(&new[new.len() - tail..]);
        kept.filter(|s| uses(&s.shape, textures)).for_each(|s| out.add(redraw(s, textures, ppp).and(&window)));
    }
    out
}

/// The shapes that can draw inside the areas.
pub fn touching(shapes: &[ClippedShape], areas: &[Area], ppp: f32) -> Vec<ClippedShape> {
    let hit = |s: &&ClippedShape| {
        let b = pixels(bounds(s), ppp);
        areas.iter().any(|a| !a.and(&b).is_empty())
    };
    shapes.iter().filter(hit).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, pos2, vec2};

    fn rect(x: f32, y: f32, c: Color32) -> ClippedShape {
        ClippedShape {
            clip_rect: Rect::EVERYTHING,
            shape: Shape::rect_filled(Rect::from_min_size(pos2(x, y), vec2(10.0, 10.0)), 0.0, c),
            transform_after_tessellation: Default::default(),
        }
    }

    const WINDOW: Area = Area { x0: 0, y0: 0, x1: 1000, y1: 1000 };

    #[test]
    fn the_same_frame_changes_nothing() {
        let f = vec![rect(0.0, 0.0, Color32::RED), rect(50.0, 50.0, Color32::BLUE)];
        assert!(changed(&f, &f.clone(), &Changed::new(), 1.0, WINDOW).list().is_empty());
    }

    #[test]
    fn a_moved_shape_changes_both_places() {
        let a = vec![rect(0.0, 0.0, Color32::RED), rect(50.0, 50.0, Color32::BLUE)];
        let b = vec![rect(0.0, 0.0, Color32::RED), rect(200.0, 50.0, Color32::BLUE)];
        let c = changed(&a, &b, &Changed::new(), 1.0, WINDOW);
        assert_eq!(c.list().len(), 2);
        assert!(c.list().iter().all(|a| a.y0 >= 48 && a.y1 <= 62));
    }

    #[test]
    fn an_added_shape_leaves_the_rest_alone() {
        let a = vec![rect(0.0, 0.0, Color32::RED), rect(50.0, 50.0, Color32::BLUE)];
        let b = vec![rect(0.0, 0.0, Color32::RED), rect(300.0, 300.0, Color32::GREEN), rect(50.0, 50.0, Color32::BLUE)];
        let c = changed(&a, &b, &Changed::new(), 1.0, WINDOW);
        assert_eq!(c.list(), &[Area::new(298, 298, 312, 312)]);
    }

    #[test]
    fn areas_never_overlap_and_stay_few() {
        let mut a = Areas::default();
        for i in 0..60 {
            a.add(Area::new(i * 91 % 700, i * 47 % 500, i * 91 % 700 + 30, i * 47 % 500 + 20));
            assert!(a.list().len() <= AREAS_MAX);
            for (i, x) in a.list().iter().enumerate() {
                assert!(a.list()[i + 1..].iter().all(|y| x.and(y).is_empty()));
            }
        }
    }

    #[test]
    fn a_changed_line_of_a_picture_is_all_that_is_drawn_and_it_is_enough() {
        use crate::{pool::Pool, raster::Raster};
        use egui::epaint::{ImageDelta, Mesh, TextureId};
        use egui::{ColorImage, TextureOptions, TexturesDelta};
        let id = TextureId::User(5);
        let (w, h) = (300usize, 400usize);
        let send = |r: &mut Raster, px: &[Color32]| {
            let mut t = TexturesDelta::default();
            t.set.entry(id).or_default().push(ImageDelta::full(ColorImage::new([w, h], px.to_vec()), TextureOptions::LINEAR));
            r.set_textures(&t);
            t.clear();
        };
        let before: Vec<Color32> = (0..w * h).map(|i| Color32::from_gray((i * 7 % 251) as u8)).collect();
        let mut after = before.clone();
        for y in 130..141 {
            for x in 40..90 {
                after[y * w + x] = Color32::RED;
            }
        }
        for (ppp, size) in [(1.0, vec2(300.0, 400.0)), (1.25, vec2(240.0, 320.0)), (1.0, vec2(431.0, 507.0))] {
            let mut m = Mesh::with_texture(id);
            m.add_rect_with_uv(Rect::from_min_size(pos2(10.0, 20.0), size), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            let meshes = [egui::ClippedPrimitive { clip_rect: Rect::EVERYTHING, primitive: egui::epaint::Primitive::Mesh(m.clone()) }];
            let shapes = vec![ClippedShape { clip_rect: Rect::EVERYTHING, shape: Shape::mesh(m), transform_after_tessellation: Default::default() }];
            let window = Area::new(0, 0, 600, 600);
            let paint = |r: &mut Raster, areas: &[Area], out: &mut [u32]| {
                r.paint(&meshes, ppp, areas, 0xFF00_0000, out, 600);
            };
            let mut r = Raster::new(Pool::with_threads(2));
            send(&mut r, &before);
            let mut seen = vec![0u32; 600 * 600];
            paint(&mut r, &[window], &mut seen);
            send(&mut r, &before);
            assert!(changed(&shapes, &shapes, &r.touched, ppp, window).list().is_empty(), "the same picture again");
            send(&mut r, &after);
            let areas = changed(&shapes, &shapes, &r.touched, ppp, window);
            assert!(areas.list().iter().map(Area::pixels).sum::<i64>() < 4000);
            paint(&mut r, areas.list(), &mut seen);
            let mut whole = vec![0u32; 600 * 600];
            paint(&mut r, &[window], &mut whole);
            assert!(seen == whole);
            assert!(whole.iter().any(|p| *p == 0xFFFF_0000));
        }
    }
}
