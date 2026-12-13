use std::fs;
use std::path::{Path, PathBuf};

use bramble_gui::ui::{self, Fonts, Rect, alpha, rounded, text_centered};
use bramble_gui::window::{ALT, CMD, Event, Key, Menu, MenuItem, SEAMLESS, SHIFT, Window};
use bramble_gui::{Screen, image, rgb};

const PALETTE: [u32; 20] = [
    rgb(0, 0, 0),
    rgb(127, 127, 127),
    rgb(136, 0, 21),
    rgb(237, 28, 36),
    rgb(255, 127, 39),
    rgb(255, 242, 0),
    rgb(34, 177, 76),
    rgb(0, 162, 232),
    rgb(63, 72, 204),
    rgb(163, 73, 164),
    rgb(255, 255, 255),
    rgb(195, 195, 195),
    rgb(185, 122, 87),
    rgb(255, 174, 201),
    rgb(255, 201, 14),
    rgb(239, 228, 176),
    rgb(181, 230, 29),
    rgb(153, 217, 234),
    rgb(112, 146, 190),
    rgb(200, 191, 231),
];
const SIZES: [i32; 4] = [1, 3, 5, 8];
const ZOOMS: [i32; 5] = [1, 2, 4, 6, 8];
const PAPER: u32 = rgb(255, 255, 255);
const UNDO_MAX: usize = 16;
const MAX_SIDE: i32 = 4096;
const TOLERANCE: i32 = 40;

const BAR: f32 = 80.0;
const STATUS: f32 = 24.0;
const MARGIN: f32 = 10.0;
const ROW: f32 = 26.0;

struct Pal {
    workspace: u32,
    shadow: u32,
    picked: u32,
    picked_edge: u32,
    swatch_edge: u32,
}

const LIGHT_PAL: Pal = Pal {
    workspace: rgb(203, 213, 228),
    shadow: rgb(176, 188, 206),
    picked: rgb(204, 228, 247),
    picked_edge: rgb(122, 176, 226),
    swatch_edge: rgb(160, 160, 164),
};

const DARK_PAL: Pal = Pal {
    workspace: rgb(40, 40, 43),
    shadow: rgb(20, 20, 22),
    picked: rgb(38, 70, 112),
    picked_edge: rgb(64, 120, 196),
    swatch_edge: rgb(110, 110, 114),
};

fn pal() -> &'static Pal {
    if ui::dark() { &DARK_PAL } else { &LIGHT_PAL }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Pencil,
    Brush,
    Fill,
    Eraser,
    Picker,
    Magnifier,
    Line,
    Rect,
    Ellipse,
    Round,
}

const TOOLS: [Tool; 6] = [Tool::Pencil, Tool::Brush, Tool::Fill, Tool::Eraser, Tool::Picker, Tool::Magnifier];
const SHAPES: [Tool; 4] = [Tool::Line, Tool::Rect, Tool::Ellipse, Tool::Round];

impl Tool {
    fn name(self) -> &'static str {
        match self {
            Tool::Pencil => "Pencil",
            Tool::Brush => "Brush",
            Tool::Fill => "Fill with colour",
            Tool::Eraser => "Eraser",
            Tool::Picker => "Colour picker",
            Tool::Magnifier => "Magnifier",
            Tool::Line => "Line",
            Tool::Rect => "Rectangle",
            Tool::Ellipse => "Oval",
            Tool::Round => "Rounded rectangle",
        }
    }

    fn shape(self) -> bool {
        matches!(self, Tool::Line | Tool::Rect | Tool::Ellipse | Tool::Round)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Tool(Tool),
    Size(usize),
    Slot(usize),
    Swatch(usize),
    FillShapes,
    Rotate,
    Flip,
    ZoomOut,
    ZoomIn,
}

struct Layout {
    items: Vec<(Hit, Rect)>,
    groups: Vec<(&'static str, i32, i32)>,
    seps: Vec<i32>,
}

fn layout(win: &Window) -> Layout {
    let p = |v: f32| win.px(v);
    let (row, gap, top) = (p(ROW), p(4.0), p(6.0));
    let r2 = top + row + gap;
    let mut items = Vec::new();
    let mut groups = Vec::new();
    let mut seps = Vec::new();
    let mut x = p(8.0);
    let close = |x: &mut i32, start: i32, name: &'static str, groups: &mut Vec<(&'static str, i32, i32)>, seps: &mut Vec<i32>| {
        groups.push((name, start, *x));
        seps.push(*x + p(8.0));
        *x += p(17.0);
    };

    let start = x;
    items.push((Hit::Rotate, Rect::new(x, top, p(64.0), row)));
    items.push((Hit::Flip, Rect::new(x, r2, p(64.0), row)));
    x += p(64.0);
    close(&mut x, start, "Image", &mut groups, &mut seps);

    let start = x;
    for (i, t) in TOOLS.iter().enumerate() {
        items.push((Hit::Tool(*t), Rect::new(x + (i as i32 % 3) * (row + gap), if i < 3 { top } else { r2 }, row, row)));
    }
    x += 3 * row + 2 * gap;
    close(&mut x, start, "Tools", &mut groups, &mut seps);

    let start = x;
    for (i, t) in SHAPES.iter().enumerate() {
        items.push((Hit::Tool(*t), Rect::new(x + (i as i32 % 2) * (row + gap), if i < 2 { top } else { r2 }, row, row)));
    }
    x += 2 * row + 2 * gap;
    items.push((Hit::FillShapes, Rect::new(x, top + (2 * row + gap - row) / 2, p(44.0), row)));
    x += p(44.0);
    close(&mut x, start, "Shapes", &mut groups, &mut seps);

    let start = x;
    for i in 0..SIZES.len() {
        items.push((Hit::Size(i), Rect::new(x + (i as i32 % 2) * (row + gap), if i < 2 { top } else { r2 }, row, row)));
    }
    x += 2 * row + gap;
    close(&mut x, start, "Size", &mut groups, &mut seps);

    let start = x;
    for slot in 0..2 {
        items.push((Hit::Slot(slot), Rect::new(x, top, p(52.0), 2 * row + gap)));
        x += p(56.0);
    }
    x += p(6.0);
    let (sw, step) = (p(20.0), p(23.0));
    for i in 0..PALETTE.len() {
        items.push((Hit::Swatch(i), Rect::new(x + (i as i32 % 10) * step, top + p(3.0) + (i as i32 / 10) * p(24.0), sw, sw)));
    }
    x += 9 * step + sw;
    groups.push(("Colours", start, x));
    Layout { items, groups, seps }
}

fn status_items(win: &Window) -> [(Hit, Rect); 2] {
    let (w, h) = (win.screen.w, win.screen.h);
    let sh = win.px(STATUS);
    let b = win.px(18.0);
    let y = h - sh + (sh - b) / 2;
    [(Hit::ZoomOut, Rect::new(w - win.px(112.0), y, b, b)), (Hit::ZoomIn, Rect::new(w - win.px(30.0), y, b, b))]
}

enum Stroke {
    Paint { color: u32, last: (i32, i32) },
    Shape { stroke: u32, fill: Option<u32>, start: (i32, i32), base: Screen },
    Resize { right: bool, bottom: bool, size: (i32, i32) },
}

struct Paint {
    canvas: Screen,
    fresh: bool,
    tool: Tool,
    back: Tool,
    size: usize,
    colors: [u32; 2],
    slot: usize,
    fill_shapes: bool,
    zoom: usize,
    scroll: (i32, i32),
    stroke: Option<Stroke>,
    undo: Vec<Screen>,
    redo: Vec<Screen>,
    path: Option<PathBuf>,
    edited: bool,
    status: String,
    cursor: Option<(i32, i32)>,
}

fn copy(s: &Screen) -> Screen {
    Screen { w: s.w, h: s.h, px: s.px.clone() }
}

fn bmp(s: &Screen) -> Vec<u8> {
    let row = (s.w as usize * 3).div_ceil(4) * 4;
    let size = 54 + row * s.h as usize;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&s.w.to_le_bytes());
    out.extend_from_slice(&s.h.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    for y in (0..s.h).rev() {
        let start = out.len();
        for x in 0..s.w {
            let c = s.px[(y * s.w + x) as usize];
            out.extend_from_slice(&[c as u8, (c >> 8) as u8, (c >> 16) as u8]);
        }
        out.resize(start + row, 0);
    }
    out
}

fn new_path() -> PathBuf {
    let dir = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| String::from("/"))).join("Pictures");
    let _ = fs::create_dir_all(&dir);
    for n in 1.. {
        let p = dir.join(format!("Sketch {n}.bmp"));
        if !p.exists() {
            return p;
        }
    }
    dir.join("Sketch.bmp")
}

fn load(path: &Path) -> Result<Screen, String> {
    let data = fs::read(path).map_err(|e| format!("Could not open {}: {e}", path.display()))?;
    let (_, w, h) = image::probe(&data).ok_or_else(|| format!("{} is not a PNG, JPEG, BMP or GIF picture", path.display()))?;
    let max = MAX_SIDE as u32;
    let (ww, wh) = if w > max || h > max {
        let k = w.max(h).div_ceil(max);
        (w / k, h / k)
    } else {
        (0, 0)
    };
    let img = image::decode(&data, ww, wh).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    Ok(Screen::from_image(&img, PAPER))
}

fn stamp(c: &mut Screen, x: i32, y: i32, n: i32, color: u32) {
    c.fill(x - (n - 1) / 2, y - (n - 1) / 2, n, n, color);
}

fn squares(c: &mut Screen, a: (i32, i32), b: (i32, i32), n: i32, color: u32) {
    let (mut x, mut y) = a;
    let (dx, dy) = ((b.0 - a.0).abs(), -(b.1 - a.1).abs());
    let (sx, sy) = ((b.0 - a.0).signum(), (b.1 - a.1).signum());
    let mut err = dx + dy;
    loop {
        stamp(c, x, y, n, color);
        if (x, y) == b {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

fn centre(p: (i32, i32)) -> (f32, f32) {
    (p.0 as f32 + 0.5, p.1 as f32 + 0.5)
}

fn sd_box(x: f32, y: f32, c: (f32, f32), h: (f32, f32), r: f32) -> f32 {
    let qx = (x - c.0).abs() - h.0 + r;
    let qy = (y - c.1).abs() - h.1 + r;
    let (ox, oy) = (qx.max(0.0), qy.max(0.0));
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

fn sd_ellipse(x: f32, y: f32, c: (f32, f32), r: (f32, f32)) -> f32 {
    let (dx, dy) = (x - c.0, y - c.1);
    let (a, b) = (r.0 * r.0, r.1 * r.1);
    let f = dx * dx / a + dy * dy / b;
    let (gx, gy) = (2.0 * dx / a, 2.0 * dy / b);
    (f - 1.0) / (gx * gx + gy * gy).sqrt().max(1e-4)
}

fn shape(c: &mut Screen, tool: Tool, a: (i32, i32), b: (i32, i32), width: f32, stroke: u32, fill: Option<u32>) {
    if tool == Tool::Line {
        let (p, q) = (centre(a), centre(b));
        ui::line(c, p.0, p.1, q.0, q.1, width, stroke);
        return;
    }
    let (x0, x1) = (a.0.min(b.0), a.0.max(b.0) + 1);
    let (y0, y1) = (a.1.min(b.1), a.1.max(b.1) + 1);
    let mid = ((x0 + x1) as f32 / 2.0, (y0 + y1) as f32 / 2.0);
    let half = ((x1 - x0) as f32 / 2.0, (y1 - y0) as f32 / 2.0);
    let radius = half.0.min(half.1).min(10.0 + width);
    for y in y0.max(0)..y1.min(c.h) {
        for x in x0.max(0)..x1.min(c.w) {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let d = match tool {
                Tool::Ellipse => sd_ellipse(px, py, mid, half),
                Tool::Round => sd_box(px, py, mid, half, radius),
                _ => sd_box(px, py, mid, half, 0.0),
            };
            if let Some(f) = fill {
                let k = (-(d + width) + 0.5).clamp(0.0, 1.0);
                if k > 0.0 {
                    c.blend_at(x, y, alpha(f, (k * 255.0) as u32));
                }
            }
            let k = (0.5 - d).clamp(0.0, 1.0).min((d + width + 0.5).clamp(0.0, 1.0));
            if k > 0.0 {
                c.blend_at(x, y, alpha(stroke, (k * 255.0) as u32));
            }
        }
    }
}

fn near(a: u32, b: u32) -> bool {
    let d = |s: u32| (((a >> s) & 255) as i32 - ((b >> s) & 255) as i32).abs();
    d(0).max(d(8)).max(d(16)) <= TOLERANCE
}

fn flood(c: &mut Screen, x: i32, y: i32, color: u32) -> bool {
    if x < 0 || y < 0 || x >= c.w || y >= c.h {
        return false;
    }
    let target = c.at(x, y);
    if target == color {
        return false;
    }
    let w = c.w as usize;
    let mut seen = vec![false; c.px.len()];
    let mut stack = vec![(x, y)];
    while let Some((x, y)) = stack.pop() {
        let row = y as usize * w;
        let open = |i: i32, seen: &[bool], px: &[u32]| !seen[row + i as usize] && near(px[row + i as usize], target);
        if !open(x, &seen, &c.px) {
            continue;
        }
        let (mut l, mut r) = (x, x);
        while l > 0 && open(l - 1, &seen, &c.px) {
            l -= 1;
        }
        while r + 1 < c.w && open(r + 1, &seen, &c.px) {
            r += 1;
        }
        for i in l..=r {
            seen[row + i as usize] = true;
            c.px[row + i as usize] = color;
        }
        for ny in [y - 1, y + 1] {
            if ny < 0 || ny >= c.h {
                continue;
            }
            let nrow = ny as usize * w;
            let mut run = false;
            for i in l..=r {
                let ok = !seen[nrow + i as usize] && near(c.px[nrow + i as usize], target);
                if ok && !run {
                    stack.push((i, ny));
                }
                run = ok;
            }
        }
    }
    let (h, wi) = (c.h as usize, c.w as usize);
    let mut out = Vec::new();
    for y in 0..h {
        for x in 0..wi {
            let i = y * wi + x;
            if seen[i] {
                continue;
            }
            let edge = (x > 0 && seen[i - 1]) || (x + 1 < wi && seen[i + 1]) || (y > 0 && seen[i - wi]) || (y + 1 < h && seen[i + wi]);
            if !edge {
                continue;
            }
            let mut far = None;
            let mut best = 0;
            for (dx, dy) in [(-1i32, -1i32), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                if nx < 0 || ny < 0 || nx >= wi as i32 || ny >= h as i32 {
                    continue;
                }
                let n = ny as usize * wi + nx as usize;
                if seen[n] {
                    continue;
                }
                let d = spread(c.px[n], target);
                if d > best {
                    best = d;
                    far = Some(c.px[n]);
                }
            }
            if spread(c.px[i], target) >= best {
                far = Some(c.px[i]);
            }
            if let Some(e) = far {
                out.push((i, fringe(c.px[i], target, e, color)));
            }
        }
    }
    for (i, v) in out {
        c.px[i] = v;
    }
    true
}

fn spread(a: u32, b: u32) -> i32 {
    [0, 8, 16].iter().map(|&s| (((a >> s) & 255) as i32 - ((b >> s) & 255) as i32).abs()).sum()
}

fn fringe(p: u32, target: u32, edge: u32, fill: u32) -> u32 {
    let ch = |v: u32, s: u32| ((v >> s) & 255) as f32;
    let (mut dot, mut len) = (0.0, 0.0);
    for s in [0, 8, 16] {
        let d = ch(edge, s) - ch(target, s);
        dot += (ch(p, s) - ch(target, s)) * d;
        len += d * d;
    }
    if len < 300.0 {
        return p;
    }
    let k = (dot / len).clamp(0.0, 1.0);
    let mut out = 0xFF00_0000;
    for s in [0, 8, 16] {
        let v = ch(edge, s) * k + ch(fill, s) * (1.0 - k);
        out |= (v.round().clamp(0.0, 255.0) as u32) << s;
    }
    out
}

fn rotate(c: &Screen) -> Screen {
    let mut o = Screen::new(c.h, c.w, PAPER);
    for y in 0..c.h {
        for x in 0..c.w {
            o.px[(x * o.w + (c.h - 1 - y)) as usize] = c.px[(y * c.w + x) as usize];
        }
    }
    o
}

fn flip(c: &mut Screen) {
    for row in c.px.chunks_mut(c.w as usize) {
        row.reverse();
    }
}

impl Paint {
    fn z(&self) -> i32 {
        ZOOMS[self.zoom]
    }

    fn origin(&self, win: &Window) -> (i32, i32) {
        (win.px(MARGIN) - self.scroll.0, win.px(BAR) + win.px(MARGIN) - self.scroll.1)
    }

    fn view(&self, win: &Window) -> (i32, i32) {
        (win.screen.w, win.screen.h - win.px(BAR) - win.px(STATUS))
    }

    fn to_canvas(&self, win: &Window, x: i32, y: i32) -> (i32, i32) {
        let (ox, oy) = self.origin(win);
        ((x - ox).div_euclid(self.z()), (y - oy).div_euclid(self.z()))
    }

    fn clamp_scroll(&mut self, win: &Window) {
        let (vw, vh) = self.view(win);
        let m = 3 * win.px(MARGIN);
        let max_x = (self.canvas.w * self.z() + m - vw).max(0);
        let max_y = (self.canvas.h * self.z() + m - vh).max(0);
        self.scroll = (self.scroll.0.clamp(0, max_x), self.scroll.1.clamp(0, max_y));
    }

    fn set_zoom(&mut self, win: &Window, zoom: usize, at: Option<(i32, i32)>) {
        let zoom = zoom.min(ZOOMS.len() - 1);
        if zoom == self.zoom {
            return;
        }
        let (vw, vh) = self.view(win);
        let (sx, sy) = at.unwrap_or((vw / 2, win.px(BAR) + vh / 2));
        let (cx, cy) = self.to_canvas(win, sx, sy);
        self.zoom = zoom;
        let z = self.z();
        self.scroll = (win.px(MARGIN) + cx * z - sx, win.px(BAR) + win.px(MARGIN) + cy * z - sy);
        self.clamp_scroll(win);
    }

    fn keep(&mut self, before: Screen) {
        self.undo.push(before);
        if self.undo.len() > UNDO_MAX {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.fresh = false;
    }

    fn save_undo(&mut self) {
        self.keep(copy(&self.canvas));
    }

    fn changed(&mut self) {
        self.edited = true;
        self.status.clear();
    }

    fn handle(&self, win: &Window, x: i32, y: i32) -> Option<(bool, bool)> {
        let (ox, oy) = self.origin(win);
        let (w, h) = (self.canvas.w * self.z(), self.canvas.h * self.z());
        let t = win.px(7.0);
        let spots = [((ox + w, oy + h), (true, true)), ((ox + w, oy + h / 2), (true, false)), ((ox + w / 2, oy + h), (false, true))];
        spots.into_iter().find(|((hx, hy), _)| (x - hx - t / 2).abs() <= t && (y - hy - t / 2).abs() <= t).map(|(_, k)| k)
    }

    fn title(&self) -> String {
        let name = self.path.as_ref().and_then(|p| p.file_name()).map_or_else(|| String::from("Untitled"), |n| n.to_string_lossy().into_owned());
        if self.edited { format!("{name} — Edited") } else { name }
    }

    fn open(&mut self, path: PathBuf) {
        match load(&path) {
            Ok(c) => {
                self.save_undo();
                self.canvas = c;
                self.path = Some(path);
                self.edited = false;
                self.scroll = (0, 0);
                self.status.clear();
            }
            Err(e) => self.status = e,
        }
    }

    fn save(&mut self, again: bool) {
        let keep = self.path.as_ref().filter(|p| !again && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("bmp"))).cloned();
        let path = keep.unwrap_or_else(new_path);
        self.status = match fs::write(&path, bmp(&self.canvas)) {
            Ok(()) => {
                self.edited = false;
                let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                self.path = Some(path);
                format!("Saved {name}")
            }
            Err(e) => format!("Could not save: {e}"),
        };
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.canvas, prev));
            self.changed();
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.canvas, next));
            self.changed();
        }
    }

    fn paint_to(&mut self, color: u32, from: (i32, i32), to: (i32, i32)) {
        let n = SIZES[self.size];
        match self.tool {
            Tool::Pencil => squares(&mut self.canvas, from, to, n, color),
            Tool::Eraser => squares(&mut self.canvas, from, to, n * 2 + 2, self.colors[1]),
            _ => {
                let (a, b) = (centre(from), centre(to));
                let w = (n * 2 + 2) as f32;
                if from == to {
                    ui::circle(&mut self.canvas, a.0, a.1, w / 2.0, color);
                } else {
                    ui::line(&mut self.canvas, a.0, a.1, b.0, b.1, w, color);
                }
            }
        }
    }

    fn down(&mut self, win: &Window, x: i32, y: i32, button: u8, mods: u32) -> bool {
        if button == 1
            && let Some((right, bottom)) = self.handle(win, x, y)
        {
            self.stroke = Some(Stroke::Resize { right, bottom, size: (self.canvas.w, self.canvas.h) });
            return true;
        }
        let p = self.to_canvas(win, x, y);
        let second = button != 1 || mods & ALT != 0;
        let ci = usize::from(second);
        match self.tool {
            Tool::Magnifier => {
                let z = if second { self.zoom.saturating_sub(1) } else { self.zoom + 1 };
                self.set_zoom(win, z, Some((x, y)));
            }
            Tool::Picker => {
                if p.0 < 0 || p.1 < 0 || p.0 >= self.canvas.w || p.1 >= self.canvas.h {
                    return false;
                }
                self.colors[ci] = self.canvas.at(p.0, p.1) | 0xFF00_0000;
                self.tool = self.back;
            }
            Tool::Fill => {
                let before = copy(&self.canvas);
                if flood(&mut self.canvas, p.0, p.1, self.colors[ci]) {
                    self.keep(before);
                    self.changed();
                }
            }
            t if t.shape() => {
                if button != 1 {
                    return false;
                }
                self.save_undo();
                let fill = (self.fill_shapes && t != Tool::Line).then_some(self.colors[1 - ci]);
                self.stroke = Some(Stroke::Shape { stroke: self.colors[ci], fill, start: p, base: copy(&self.canvas) });
                self.changed();
            }
            _ => {
                self.save_undo();
                let color = self.colors[ci];
                self.paint_to(color, p, p);
                if button == 1 {
                    self.stroke = Some(Stroke::Paint { color, last: p });
                }
                self.changed();
            }
        }
        true
    }

    fn drag(&mut self, win: &Window, x: i32, y: i32) -> bool {
        let p = self.to_canvas(win, x, y);
        let width = SIZES[self.size] as f32;
        let tool = self.tool;
        let z = self.z();
        let (ox, oy) = self.origin(win);
        match self.stroke.take() {
            Some(Stroke::Paint { color, last }) => {
                if p != last {
                    self.paint_to(color, last, p);
                }
                self.stroke = Some(Stroke::Paint { color, last: p });
            }
            Some(Stroke::Shape { stroke, fill, start, base }) => {
                self.canvas.px.copy_from_slice(&base.px);
                shape(&mut self.canvas, tool, start, p, width, stroke, fill);
                self.stroke = Some(Stroke::Shape { stroke, fill, start, base });
            }
            Some(Stroke::Resize { right, bottom, size }) => {
                let w = if right { ((x - ox) / z).clamp(1, MAX_SIDE) } else { size.0 };
                let h = if bottom { ((y - oy) / z).clamp(1, MAX_SIDE) } else { size.1 };
                self.stroke = Some(Stroke::Resize { right, bottom, size: (w, h) });
            }
            None => return false,
        }
        true
    }

    fn up(&mut self, win: &Window) -> bool {
        match self.stroke.take() {
            Some(Stroke::Resize { size, .. }) => {
                if size != (self.canvas.w, self.canvas.h) {
                    self.save_undo();
                    let mut c = Screen::new(size.0, size.1, self.colors[1]);
                    let n = size.0.min(self.canvas.w) as usize;
                    for y in 0..size.1.min(self.canvas.h) {
                        let (s, d) = ((y * self.canvas.w) as usize, (y * size.0) as usize);
                        c.px[d..d + n].copy_from_slice(&self.canvas.px[s..s + n]);
                    }
                    self.canvas = c;
                    self.clamp_scroll(win);
                    self.changed();
                }
                true
            }
            Some(_) => true,
            None => false,
        }
    }

    fn click(&mut self, win: &Window, hit: Hit, button: u8) {
        match hit {
            Hit::Tool(t) => {
                if t == Tool::Picker && self.tool != Tool::Picker {
                    self.back = self.tool;
                }
                self.tool = t;
            }
            Hit::Size(i) => self.size = i,
            Hit::Slot(i) => self.slot = i,
            Hit::Swatch(i) => self.colors[if button == 1 { self.slot } else { 1 }] = PALETTE[i],
            Hit::FillShapes => self.fill_shapes = !self.fill_shapes,
            Hit::Rotate => {
                self.save_undo();
                self.canvas = rotate(&self.canvas);
                self.clamp_scroll(win);
                self.changed();
            }
            Hit::Flip => {
                self.save_undo();
                flip(&mut self.canvas);
                self.changed();
            }
            Hit::ZoomOut => self.set_zoom(win, self.zoom.saturating_sub(1), None),
            Hit::ZoomIn => self.set_zoom(win, self.zoom + 1, None),
        }
    }
}

fn pt(scale: f32, points: f32) -> i32 {
    (points * scale + 0.5) as i32
}

fn icon(s: &mut Screen, tool: Tool, r: Rect, u: f32, ink: u32, bg: u32) {
    let (cx, cy) = r.center();
    let (cx, cy) = (cx as f32, cy as f32);
    let l = |s: &mut Screen, a: (f32, f32), b: (f32, f32), w: f32, c: u32| ui::line(s, cx + a.0 * u, cy + a.1 * u, cx + b.0 * u, cy + b.1 * u, w * u, c);
    match tool {
        Tool::Pencil => {
            l(s, (-3.5, 3.5), (5.5, -5.5), 3.6, rgb(255, 201, 14));
            l(s, (3.5, -3.5), (5.5, -5.5), 3.6, rgb(255, 174, 201));
            l(s, (-6.5, 6.5), (-4.0, 4.0), 1.6, ink);
        }
        Tool::Brush => {
            l(s, (0.5, -0.5), (6.5, -6.5), 2.2, rgb(185, 122, 87));
            ui::circle(s, cx - 2.5 * u, cy + 2.5 * u, 3.2 * u, ink);
            l(s, (-5.0, 5.0), (-7.0, 7.0), 1.6, ink);
        }
        Tool::Fill => {
            let pts = [(-1.0, -7.0), (6.0, 0.0), (-1.0, 7.0), (-8.0, 0.0)];
            for i in 0..4 {
                l(s, pts[i], pts[(i + 1) % 4], 1.5, ink);
            }
            l(s, (-7.0, 0.0), (5.0, 0.0), 1.2, ink);
            ui::circle(s, cx + 6.5 * u, cy + 4.5 * u, 2.0 * u, rgb(0, 162, 232));
        }
        Tool::Eraser => {
            l(s, (-3.0, 3.0), (3.5, -3.5), 7.0, rgb(255, 174, 201));
            l(s, (-5.0, 5.0), (-3.0, 3.0), 7.0, rgb(112, 146, 190));
        }
        Tool::Picker => {
            l(s, (-6.5, 6.5), (2.0, -2.0), 1.8, ink);
            l(s, (1.0, -1.0), (4.5, -4.5), 3.6, ink);
            ui::circle(s, cx + 5.0 * u, cy - 5.0 * u, 2.6 * u, ink);
        }
        Tool::Magnifier => {
            ui::circle(s, cx - 1.5 * u, cy - 1.5 * u, 5.5 * u, ink);
            ui::circle(s, cx - 1.5 * u, cy - 1.5 * u, 4.0 * u, bg);
            l(s, (2.5, 2.5), (7.0, 7.0), 2.4, ink);
        }
        Tool::Line => l(s, (-7.0, 6.0), (7.0, -6.0), 1.6, ink),
        Tool::Rect | Tool::Round => {
            let b = Rect::new((cx - 8.0 * u) as i32, (cy - 6.0 * u) as i32, (16.0 * u) as i32, (12.0 * u) as i32);
            let rad = if tool == Tool::Round { 4.0 * u } else { 0.0 };
            rounded(s, b, rad, ink);
            let t = (1.5 * u).max(1.0) as i32;
            rounded(s, Rect::new(b.x + t, b.y + t, b.w - 2 * t, b.h - 2 * t), (rad - t as f32).max(0.0), bg);
        }
        Tool::Ellipse => {
            ui::circle(s, cx, cy, 7.0 * u, ink);
            ui::circle(s, cx, cy, 5.5 * u, bg);
        }
    }
}

fn picked(s: &mut Screen, r: Rect, on: bool, u: f32) {
    if on {
        rounded(s, r, 5.0 * u, pal().picked_edge);
        rounded(s, r.inset(1), 4.0 * u, pal().picked);
    }
}

fn plain(s: &mut Screen, r: Rect, u: f32) {
    rounded(s, r, 5.0 * u, ui::theme().line);
    rounded(s, r.inset(1), 4.0 * u, ui::theme().button);
}

fn swatch(s: &mut Screen, r: Rect, color: u32) {
    s.fill(r.x, r.y, r.w, r.h, pal().swatch_edge);
    s.fill(r.x + 1, r.y + 1, r.w - 2, r.h - 2, PAPER);
    s.fill(r.x + 2, r.y + 2, r.w - 4, r.h - 4, color);
}

fn draw_canvas(s: &mut Screen, c: &Screen, at: (i32, i32), z: i32, top: i32, bottom: i32) {
    let (ox, oy) = at;
    let (y0, y1) = (oy.max(top), (oy + c.h * z).min(bottom));
    let (x0, x1) = (ox.max(0), (ox + c.w * z).min(s.w));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for y in y0..y1 {
        let src = ((y - oy) / z * c.w) as usize;
        let dst = (y * s.w) as usize;
        if z == 1 {
            let a = src + (x0 - ox) as usize;
            s.px[dst + x0 as usize..dst + x1 as usize].copy_from_slice(&c.px[a..a + (x1 - x0) as usize]);
        } else {
            for x in x0..x1 {
                s.px[dst + x as usize] = c.px[src + ((x - ox) / z) as usize];
            }
        }
    }
}

fn dashed(s: &mut Screen, x: i32, y: i32, w: i32, h: i32, color: u32) {
    for i in (0..w).step_by(4) {
        s.fill(x + i, y, 2, 1, color);
        s.fill(x + i, y + h - 1, 2, 1, color);
    }
    for i in (0..h).step_by(4) {
        s.fill(x, y + i, 1, 2, color);
        s.fill(x + w - 1, y + i, 1, 2, color);
    }
}

fn draw(win: &mut Window, fonts: &mut Fonts, paint: &Paint) {
    let u = win.scale;
    let lay = layout(win);
    let status = status_items(win);
    let (bar, sh) = (win.px(BAR), win.px(STATUS));
    let (ox, oy) = paint.origin(win);
    let z = paint.z();
    let t = ui::theme();
    let (w, h) = (win.screen.w, win.screen.h);
    let s = &mut win.screen;
    s.fill(0, bar, w, h - bar - sh, pal().workspace);
    let (cw, ch) = (paint.canvas.w * z, paint.canvas.h * z);
    s.fill(ox + 2, oy + 2, cw + 1, ch + 1, pal().shadow);
    draw_canvas(s, &paint.canvas, (ox, oy), z, bar, h - sh);
    let k = pt(u, 7.0);
    for (hx, hy) in [(ox + cw, oy + ch), (ox + cw, oy + ch / 2), (ox + cw / 2, oy + ch)] {
        s.fill(hx, hy, k, k, rgb(90, 90, 96));
        s.fill(hx + 1, hy + 1, k - 2, k - 2, PAPER);
    }
    if let Some(Stroke::Resize { size, .. }) = &paint.stroke {
        dashed(s, ox, oy, size.0 * z, size.1 * z, rgb(60, 60, 66));
    }

    s.fill(0, 0, w, bar, t.window);
    s.fill(0, bar - 1, w, 1, t.line);
    for x in &lay.seps {
        s.fill(*x, pt(u, 8.0), 1, bar - pt(u, 16.0), t.line);
    }
    let small = 11.0 * u;
    let tiny = 10.0 * u;
    for (name, x0, x1) in &lay.groups {
        let r = Rect::new(*x0, bar - pt(u, 18.0), x1 - x0, pt(u, 14.0));
        text_centered(s, &mut fonts.regular, r, tiny, name, t.dim);
    }
    for (hit, r) in &lay.items {
        match *hit {
            Hit::Tool(tool) => {
                let on = paint.tool == tool;
                picked(s, *r, on, u);
                icon(s, tool, *r, u, t.text, if on { pal().picked } else { t.window });
            }
            Hit::Size(i) => {
                picked(s, *r, paint.size == i, u);
                let (cx, cy) = r.center();
                let th = (SIZES[i] as f32 * u * 0.75).max(1.0) as i32;
                s.fill(cx - pt(u, 8.0), cy - th / 2, pt(u, 16.0), th, t.text);
            }
            Hit::FillShapes => {
                if paint.fill_shapes {
                    picked(s, *r, true, u);
                } else {
                    plain(s, *r, u);
                }
                text_centered(s, &mut fonts.regular, *r, small, "Fill", t.text);
            }
            Hit::Rotate | Hit::Flip => {
                plain(s, *r, u);
                text_centered(s, &mut fonts.regular, *r, small, if *hit == Hit::Rotate { "Rotate" } else { "Flip" }, t.text);
            }
            Hit::Slot(i) => {
                picked(s, *r, paint.slot == i, u);
                let d = pt(u, 26.0);
                swatch(s, Rect::new(r.x + (r.w - d) / 2, r.y + pt(u, 5.0), d, d), paint.colors[i]);
                let lr = Rect::new(r.x, r.y + r.h - pt(u, 22.0), r.w, pt(u, 18.0));
                text_centered(s, &mut fonts.regular, lr, tiny, if i == 0 { "Colour 1" } else { "Colour 2" }, t.text);
            }
            Hit::Swatch(i) => swatch(s, *r, PALETTE[i]),
            Hit::ZoomOut | Hit::ZoomIn => {}
        }
    }

    s.fill(0, h - sh, w, sh, t.window);
    s.fill(0, h - sh, w, 1, t.line);
    let (a, _) = fonts.regular.metrics(small);
    let base = h - sh + (sh + a) / 2 - pt(u, 1.0);
    let x = pt(u, 12.0);
    if let Some((cx, cy)) = paint.cursor {
        s.text(&mut fonts.regular, x, base, small, &format!("{cx}, {cy} px"), t.text);
    }
    s.text(&mut fonts.regular, x + pt(u, 110.0), base, small, &format!("{} × {} px", paint.canvas.w, paint.canvas.h), t.text);
    s.text(&mut fonts.regular, x + pt(u, 230.0), base, small, paint.tool.name(), t.dim);
    if !paint.status.is_empty() {
        s.text(&mut fonts.regular, x + pt(u, 370.0), base, small, &paint.status, t.dim);
    }
    for (hit, r) in &status {
        plain(s, *r, u);
        text_centered(s, &mut fonts.regular, *r, small, if *hit == Hit::ZoomIn { "+" } else { "−" }, t.text);
    }
    let (zo, zi) = (status[0].1, status[1].1);
    let zr = Rect::new(zo.x + zo.w, zo.y, zi.x - zo.x - zo.w, zo.h);
    text_centered(s, &mut fonts.regular, zr, small, &format!("{}%", z * 100), t.text);
}

fn menus(paint: &Paint) -> Vec<Menu> {
    vec![
        Menu::new("File", vec![MenuItem::key("New", 'n'), MenuItem::separator(), MenuItem::key("Save", 's'), MenuItem::key("Save As…", 'S')]),
        Menu::new("Edit", vec![MenuItem::key("Undo", 'z').enabled(!paint.undo.is_empty()), MenuItem::key("Redo", 'Z').enabled(!paint.redo.is_empty())]),
        Menu::new("View", vec![MenuItem::key("Zoom In", '='), MenuItem::key("Zoom Out", '-'), MenuItem::key("Actual Size", '0')]),
    ]
}

fn hit_at(win: &Window, x: i32, y: i32) -> Option<Hit> {
    if y < win.px(BAR) {
        return layout(win).items.into_iter().find(|(_, r)| r.contains(x, y)).map(|(h, _)| h);
    }
    if y >= win.screen.h - win.px(STATUS) {
        return status_items(win).into_iter().find(|(_, r)| r.contains(x, y)).map(|(h, _)| h);
    }
    None
}

fn key(paint: &mut Paint, win: &Window, key: Key, mods: u32) -> bool {
    let cmd = mods & CMD != 0;
    match key {
        Key::Char('z' | 'Z') if cmd && mods & SHIFT != 0 => paint.redo(),
        Key::Char('z') if cmd => paint.undo(),
        Key::Char('y') if cmd => paint.redo(),
        Key::Char('s' | 'S') if cmd => paint.save(mods & SHIFT != 0),
        Key::Char('n') if cmd => {
            paint.save_undo();
            paint.canvas.px.fill(PAPER);
            paint.path = None;
            paint.edited = false;
            paint.status.clear();
        }
        Key::Char('=' | '+') if cmd => paint.set_zoom(win, paint.zoom + 1, None),
        Key::Char('-') if cmd => paint.set_zoom(win, paint.zoom.saturating_sub(1), None),
        Key::Char('0') if cmd => paint.set_zoom(win, 0, None),
        Key::Char(c) if !cmd => {
            let tool = match c {
                'p' => Tool::Pencil,
                'b' => Tool::Brush,
                'f' => Tool::Fill,
                'e' => Tool::Eraser,
                'i' => Tool::Picker,
                'm' => Tool::Magnifier,
                'l' => Tool::Line,
                'r' => Tool::Rect,
                'o' => Tool::Ellipse,
                'u' => Tool::Round,
                'x' => {
                    paint.colors.swap(0, 1);
                    return true;
                }
                '1'..='4' => {
                    paint.size = c as usize - '1' as usize;
                    return true;
                }
                _ => return false,
            };
            paint.click(win, Hit::Tool(tool), 1);
        }
        Key::Up | Key::Down | Key::Left | Key::Right => {
            let d = win.px(40.0);
            match key {
                Key::Up => paint.scroll.1 -= d,
                Key::Down => paint.scroll.1 += d,
                Key::Left => paint.scroll.0 -= d,
                _ => paint.scroll.0 += d,
            }
            paint.clamp_scroll(win);
        }
        _ => return false,
    }
    true
}

fn main() {
    let mut win = match Window::open("Sketch", 860, 560) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("sketch: cannot open a window ({e}); run it from the desktop");
            std::process::exit(1);
        }
    };
    let Some(mut fonts) = Fonts::system() else {
        eprintln!("sketch: cannot load the system fonts");
        std::process::exit(1);
    };
    let mut paint = Paint {
        canvas: Screen::new(640, 400, PAPER),
        fresh: true,
        tool: Tool::Pencil,
        back: Tool::Pencil,
        size: 1,
        colors: [PALETTE[0], PALETTE[10]],
        slot: 0,
        fill_shapes: false,
        zoom: 0,
        scroll: (0, 0),
        stroke: None,
        undo: Vec::new(),
        redo: Vec::new(),
        path: None,
        edited: false,
        status: String::new(),
        cursor: None,
    };
    if let Some(p) = std::env::args().nth(1).or_else(bramble_gui::window::opened) {
        paint.open(PathBuf::from(p));
        paint.undo.clear();
    }
    let mut title = String::new();
    win.accept_drops();
    win.set_style(SEAMLESS);
    ui::sync_appearance();
    let (mut pending, mut full) = (false, false);
    while win.open {
        win.set_menus(&menus(&paint));
        let Some(e) = win.next(-1).map(Event::shortcut) else { continue };
        if matches!(e, Event::Focus(_)) && ui::sync_appearance() {
            draw(&mut win, &mut fonts, &paint);
        }
        let (bar, sh) = (win.px(BAR), win.px(STATUS));
        let toolbar = |p: &Paint| (p.tool, p.size, p.colors, p.slot, p.fill_shapes);
        let before = toolbar(&paint);
        let pointer = matches!(e, Event::Move { .. });
        let redraw = match e {
            Event::Resize { w, h, .. } => {
                if paint.fresh && paint.path.is_none() {
                    let m = win.px(MARGIN);
                    let cw = (w - 4 * m).clamp(64, MAX_SIDE);
                    let ch = (h - bar - sh - 4 * m).clamp(64, MAX_SIDE);
                    paint.canvas = Screen::new(cw, ch, PAPER);
                }
                paint.clamp_scroll(&win);
                true
            }
            Event::Close => break,
            Event::Open | Event::Drop { .. } => {
                let mut got = None;
                while let Some(p) = bramble_gui::window::opened() {
                    got = Some(p);
                }
                if let Some(p) = got {
                    paint.open(PathBuf::from(p));
                }
                true
            }
            Event::Down { x, y, button, mods, .. } => match hit_at(&win, x, y) {
                Some(hit) => {
                    paint.click(&win, hit, button);
                    true
                }
                None if y >= bar && y < win.screen.h - sh => paint.down(&win, x, y, button, mods),
                None => false,
            },
            Event::Move { x, y, held } => {
                let inside = y >= bar && y < win.screen.h - sh;
                let c = paint.to_canvas(&win, x, y);
                let cursor = (inside && c.0 >= 0 && c.1 >= 0 && c.0 < paint.canvas.w && c.1 < paint.canvas.h).then_some(c);
                let moved = cursor != paint.cursor;
                paint.cursor = cursor;
                (held && paint.drag(&win, x, y)) || moved
            }
            Event::Up { .. } => paint.up(&win),
            Event::Wheel { dy, .. } => {
                paint.scroll.1 -= dy * win.px(40.0);
                paint.clamp_scroll(&win);
                true
            }
            Event::Key { key: k, mods } => key(&mut paint, &win, k, mods),
            _ => false,
        };
        if redraw {
            pending = true;
            full |= !(pointer && toolbar(&paint) == before);
        }
        if !pending || win.more() {
            continue;
        }
        pending = false;
        let want = paint.title();
        if want != title {
            win.set_title(&want);
            title = want;
        }
        draw(&mut win, &mut fonts, &paint);
        if full {
            win.present();
        } else {
            win.present_rect(0, bar, win.screen.w, win.screen.h - bar);
        }
        full = false;
    }
}
