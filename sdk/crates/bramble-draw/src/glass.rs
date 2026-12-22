//! Liquid Glass: the material the desktop's surfaces and the apps' chrome are
//! cut from.
//!
//! A sheet of glass is not a colour. Three things go on at once, and the drawing
//! here is built around them:
//!
//!  * the body tints and dimly lights what is behind it, so the backdrop still
//!    reads through - [`Sheet::mix`] is how much of the sheet's own colour goes
//!    in, and the backdrop arrives already gathered by the caller;
//!  * a band in from every edge gathers light, and the rim is brighter down the
//!    sides, where a sheet catches the room, than along the top;
//!  * a soft shade inside the bottom edge, which is what gives a flat fill the
//!    look of something with thickness lying on top of something else.
//!
//! The numbers come from [`theme::Sheet`], so the same shape reads as one
//! material in light and in dark glass: in dark the body is a lift of black, in
//! light a lift of white, and the rim is a line of white either way - what
//! changes is how much of it is let through.
//!
//! What is behind the sheet is the caller's business. The windowserver blurs a
//! plate of the screen and hands that to [`sheet`]; an app, which cannot reach
//! behind its own window, hands over the panel colour it was given and gets the
//! rims, the shade and the hairline it can see. Both go through the same
//! [`lines`], which is the point of the module.
//!
//! The rounded edge, the rim and the shade are analytic, and that is the other
//! half of the design. One [`Row`] per line of the shape says where that line
//! starts and ends, how much of its end pixels the sheet covers, and how bright
//! and how dark its line is; the table is worked out once per shape, ink and
//! interface scale and cached in [`MASKS`]. A pixel is therefore a lookup and a
//! blend and never a distance call. Where a row is straight - nearly all of them
//! - the rim and the shade are the same for the whole row and only the first and
//! last few columns need any arithmetic at all.

use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::lock::Lock;
use crate::metrics::M;
use crate::theme::{self, Sheet};
use crate::{Rect, Surface, blend, with_alpha};

/// How wide the rim and the shade are, in design pixels.
const BAND: f32 = 5.0;
/// What is left of the rim's strength once its bright line is past; it fades to
/// nothing over [`BAND`].
const GLOW: f32 = 0.28;
/// The rim down the sides, and the shade there, against the same figure along
/// the top and bottom edges.
const SIDE_RIM: u32 = 45;
const SIDE_SHADE: u32 = 22;

/// The same numbers under another name, so a call site can say which of the two
/// things it means: the ink a sheet is cut from, or the shape it is cut to.
pub type Ink = Sheet;

/// Glass over a backdrop drawn to be frosted: the wallpaper, or a picture of it.
pub fn ink() -> Ink {
    theme::sheet()
}

/// Glass laid over a backdrop that has been frosted and dimmed already, which
/// wants less of the sheet's own colour on top of what is already there. `dim`
/// is how much of the tint is left, in percent.
pub fn ink_over(dim: u32) -> Ink {
    theme::sheet_over(dim)
}

/// One line of a shape.
#[derive(Clone, Copy)]
struct Row {
    /// The first column the sheet touches, and the first it covers whole. The
    /// right end mirrors the left.
    x0: i32,
    solid: i32,
    /// Where the coverage of the columns between the two starts in
    /// [`Shape::cover`]. A line near the top of a corner crosses many pixels at a
    /// shallow angle, so one softened pixel an end is not enough.
    cover: usize,
    /// The rim and the shade along this line, 0..=255. Both already carry the
    /// ink's strength; the sides are added per pixel at the line's ends only.
    rim: u32,
    shade: u32,
}

struct Shape {
    w: i32,
    h: i32,
    radius: u32,
    ink: u64,
    band: i32,
    mask: Arc<Mask>,
}

/// The lines of a shape and the coverage of its corner pixels, 1..=254.
struct Mask {
    rows: Vec<Row>,
    cover: Vec<u8>,
}

/// The cached shapes. Six is the Dock, the bar's menus, a tile, the Spotlight
/// capsule, the Apps view panel and one to spare; they are only ever replaced
/// when the interface scale or the theme changes under them.
static MASKS: Lock<Vec<Shape>> = Lock::new(Vec::new());

fn shape(w: i32, h: i32, radius: f32, ink: &Ink, m: &M) -> (Arc<Mask>, i32) {
    // The corners are bent another way in Liquid Glass, so the look is part of it.
    let id = ink.id() ^ u64::from(theme::glass());
    let line = (m.stroke(1.0) as i32).max(1);
    // A square sheet (radius 0) is legal: it just has no corner band, so the
    // rim and shade fade over the narrowest band that is still a band.
    let r = radius.max(0.0).min((w.min(h) / 2) as f32);
    let band = m.p(BAND).clamp(2, (r as i32).max(2));
    if let Some(s) = MASKS.lock().iter().find(|s| s.w == w && s.h == h && s.radius == radius.to_bits() && s.ink == id && s.band == band) {
        return (s.mask.clone(), s.band);
    }
    let mut cover = Vec::new();
    let rows = (0..h).map(|y| row(w, h, r, band, line, y, ink, &mut cover)).collect();
    let mask = Arc::new(Mask { rows, cover });
    let mut masks = MASKS.lock();
    if let Some(s) = masks.iter().find(|s| s.w == w && s.h == h && s.radius == radius.to_bits() && s.ink == id && s.band == band) {
        return (s.mask.clone(), s.band);
    }
    while masks.len() >= 6 {
        masks.remove(0);
    }
    masks.push(Shape { w, h, radius: radius.to_bits(), ink: id, band, mask: mask.clone() });
    (mask, band)
}

/// The line of a rounded rectangle at height `y`. Where the shape is straight
/// the line is the full width; in the corner bands it pulls in by the circle, and
/// the pixels the circle cuts are measured with the same function the hairline
/// is drawn with, so the two agree on where the edge is.
#[allow(clippy::too_many_arguments)]
fn row(w: i32, h: i32, r: f32, band: i32, line: i32, y: i32, ink: &Ink, cover: &mut Vec<u8>) -> Row {
    let at = cover.len();
    let (mut x0, mut solid) = (0, 0);
    let half = (w + 1) / 2;
    while solid < half {
        let c = (crate::rounded_coverage(w, h, r, solid, y) * 255.0 + 0.5) as u8;
        match c {
            0 => x0 = solid + 1,
            255 => break,
            _ => cover.push(c),
        }
        solid += 1;
    }
    // Light gathers along the top edge and fades going down; the shade sits
    // inside the bottom edge. Both are squared so the line has no hard knee.
    // The light sits on both the top and the bottom edge: one bright line just
    // inside the hairline, and a short glow behind it.
    let bottom = fade(h as f32 - 0.5 - y as f32, band as f32);
    let light = glow(y.min(h - 1 - y), line, band);
    Row {
        x0,
        solid,
        cover: at,
        rim: (light * ink.rim as f32) as u32,
        shade: (bottom * bottom * ink.shade as f32) as u32,
    }
}

/// The rim's light `d` whole pixels in from an edge, 0..=1: nothing under the
/// hairline, all of it on the line beside that, then the glow.
#[inline]
fn glow(d: i32, line: i32, band: i32) -> f32 {
    if d < line {
        0.0
    } else if d < 2 * line {
        1.0
    } else {
        let f = fade((d - line) as f32 + 0.5, band as f32);
        GLOW * f * f
    }
}

/// How strong a line is `d` in from the edge it belongs to.
#[inline]
fn fade(d: f32, band: f32) -> f32 {
    (1.0 - d / band).max(0.0)
}

/// Lay a sheet of glass over what is already in `dst`.
///
/// `back` is the plate - the same size as `at`, holding the desktop behind the
/// panel, blurred - and `at` is the panel in `dst`'s own coordinates. The cost
/// is one pass over the panel with one blend per pixel, which is what the flat
/// translucent fill it replaces cost, plus a few columns at either end of each
/// line where the rim and the shade have to fade in from the side of the shape.
pub fn sheet(dst: &mut Surface, back: &Surface, at: Rect, radius: f32, m: &M, ink: &Ink) {
    sheet_part(dst, back, back.bounds(), at, radius, m, ink)
}

/// The same, with the plate covering more than the panel: `src` is the part of
/// `back` that lies under it. One plate behind a grid of tiles serves the whole
/// grid, which is one gather and one blur instead of one per tile.
pub fn sheet_part(dst: &mut Surface, back: &Surface, src: Rect, at: Rect, radius: f32, m: &M, ink: &Ink) {
    pass(dst, Back::Plate(back, src), at, radius, m, ink)
}

/// A sheet laid over another sheet: the same plate, but the pixels already in
/// `dst` stay where the new shape does not cover them. A tile cut out of the
/// Control Centre's panel uses this - at the tile's rounded corners the panel
/// underneath must hold, where the tile's own sheet has not reached.
pub fn sheet_over(dst: &mut Surface, back: &Surface, at: Rect, radius: f32, m: &M, ink: &Ink) {
    pass(dst, Back::PlateOver(back, back.bounds()), at, radius, m, ink)
}

/// Some lines of [`sheet_over`], counted from the top of `at`, so that several
/// cores can share a large sheet. The hairline is not drawn: [`edge`] does that
/// once, when all the lines are there.
pub fn sheet_over_rows(dst: &mut Surface, back: &Surface, at: Rect, radius: f32, m: &M, ink: &Ink, lines: core::ops::Range<i32>) {
    fill(dst, Back::PlateOver(back, back.bounds()), at, radius, m, ink, lines)
}

/// The hairline round a sheet.
pub fn edge(dst: &mut Surface, at: Rect, radius: f32, m: &M, ink: &Ink) {
    if ink.edge > 0 {
        dst.rounded_border(at, radius, m.stroke(1.0), with_alpha(ink.edge_ink(), ink.edge));
    }
}

/// The same over a wider plate: `src` is the part of `back` under `at`.
pub fn sheet_over_part(dst: &mut Surface, back: &Surface, src: Rect, at: Rect, radius: f32, m: &M, ink: &Ink) {
    pass(dst, Back::PlateOver(back, src), at, radius, m, ink)
}

/// The lines of a sheet - the tint, the rim, the shade, the hairline - over
/// content that is already the backdrop. The Apps view panel is drawn with
/// this: the Launchpad frosted the desktop behind it when it built the view,
/// and the panel sits in the middle of that, so the pixels underneath are the
/// blurred copy already and only the sheet itself has to be laid on.
pub fn lines(dst: &mut Surface, at: Rect, radius: f32, m: &M, ink: &Ink) {
    pass(dst, Back::Same, at, radius, m, ink)
}

/// Where the light under a sheet comes from: a plate gathered for the panel,
/// the pixels already in the surface (a backdrop the desktop frosted itself),
/// or a plate that lies over another sheet and must not open holes in it.
enum Back<'a> {
    Plate(&'a Surface, Rect),
    PlateOver(&'a Surface, Rect),
    Same,
}

fn pass(dst: &mut Surface, back: Back, at: Rect, radius: f32, m: &M, ink: &Ink) {
    let at = at.intersect(&dst.bounds());
    if at.is_empty() {
        return;
    }
    if let Back::Plate(b, src) | Back::PlateOver(b, src) = &back {
        if src.x < 0 || src.y < 0 || src.right() > b.w || src.bottom() > b.h || src.w < at.w || src.h < at.h {
            return;
        }
    }
    fill(dst, back, at, radius, m, ink, 0..at.h);
    edge(dst, at, radius, m, ink);
}

fn fill(dst: &mut Surface, back: Back, at: Rect, radius: f32, m: &M, ink: &Ink, lines: core::ops::Range<i32>) {
    let at = at.intersect(&dst.bounds());
    if at.is_empty() {
        return;
    }
    let lines = lines.start.max(0)..lines.end.min(at.h);
    if let Back::Plate(b, src) | Back::PlateOver(b, src) = &back {
        if src.x < 0 || src.y < 0 || src.right() > b.w || src.bottom() > b.h || src.w < at.w || src.h < at.h {
            return;
        }
    }
    let (mask, band) = shape(at.w, at.h, radius, ink, m);
    let line = (m.stroke(1.0) as i32).max(1);
    let clip = dst.bounds();
    // A plate-backed sheet owns its rectangle: the pixels of that rectangle
    // outside the rounded shape get cleared here, so the corners are open on
    // whatever the surface lies over instead of holding the plate unshaped -
    // or, on a reused surface, holding yesterday's fill.
    if matches!(back, Back::Plate(..)) {
        for y in lines.clone() {
            let oy = at.y + y;
            if oy < clip.y || oy >= clip.bottom() {
                continue;
            }
            let base = ((oy - clip.y) as usize) * (dst.w as usize) + (at.x - clip.x) as usize;
            dst.px[base..base + at.w as usize].fill(0);
        }
    }
    let body = ink.body | 0xFF00_0000;
    let lit = ink.rim_ink() | 0xFF00_0000;
    let dark = ink.shade_ink() | 0xFF00_0000;
    let mix = ink.mix;
    for y in lines {
        let row = mask.rows[y as usize];
        let end = at.w - row.x0;
        let (ox, oy) = (at.x, at.y + y);
        let dy = oy - clip.y;
        if dy < 0 || dy >= clip.h {
            continue;
        }
        let base = (dy as usize) * (dst.w as usize) + (ox - clip.x) as usize;
        for i in row.x0..end {
            let o = base + i as usize;
            let near = (i - row.x0).min(end - 1 - i);
            // Only the ends of a line see the sides of the shape; along the
            // middle the line carries its own rim and its own shade.
            let (rim, shade) = if near < band {
                let side = (fade(near as f32 + 0.5, band as f32) * 100.0) as u32;
                (row.rim.max((glow(near, line, band) * (SIDE_RIM * ink.rim) as f32) as u32 / 100), row.shade.max(side * SIDE_SHADE * ink.shade / 10_000))
            } else {
                (row.rim, row.shade)
            };
            // The whole sheet's colour first, as if it covered the pixel: the
            // light behind it, the tint, the shade, the rim. A plate is the
            // screen, so it is opaque; what the surface already holds keeps its
            // own see-through and the tint closes it as far as the tint goes.
            let mut p = match &back {
                Back::Plate(b, src) | Back::PlateOver(b, src) => b.px[((y + src.y) as usize) * (b.w as usize) + (src.x + i) as usize] | 0xFF00_0000,
                Back::Same => dst.px[o],
            };
            if mix > 0 {
                p = blend(p, with_alpha(body, mix));
            }
            if shade > 0 {
                p = blend(p, with_alpha(dark, shade));
            }
            if rim > 0 {
                p = blend(p, with_alpha(lit, rim));
            }
            // Then its share of the pixel, where the corner cuts it. Surfaces are
            // premultiplied: the colour is scaled together with the alpha, never
            // the alpha alone, or the compositor adds the backdrop to a colour
            // that is already full and the sum runs over into the next channel -
            // the black and coloured dots the corners had.
            if near < row.solid - row.x0 {
                let cov = u32::from(mask.cover[row.cover + near as usize]);
                p = with_alpha(p, cov);
                if !matches!(back, Back::Plate(..)) {
                    p += with_alpha(dst.px[o], 255 - cov);
                }
            }
            dst.px[o] = p;
        }
    }
}

/// The corners glass is drawn with: a plain panel, the Dock, and the smaller
/// tiles and capsules, all scaled with the interface like everything else.
pub fn radius(m: &M, design: f32) -> f32 {
    m.f(design.max(1.0))
}

pub fn panel(m: &M) -> f32 {
    radius(m, ink().radius)
}

pub fn dock(m: &M) -> f32 {
    radius(m, 31.0)
}

pub fn tile(m: &M) -> f32 {
    radius(m, 22.0)
}

/// A menu, which is small and holds rows close to its edge.
pub fn menu(m: &M) -> f32 {
    radius(m, 18.0)
}

pub fn capsule(h: i32) -> f32 {
    h as f32 / 2.0
}
