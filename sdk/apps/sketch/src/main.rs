use std::fs;
use std::path::PathBuf;

use bramble_gui::ui::{self, Fonts, LIGHT, Rect, rounded, text_centered};
use bramble_gui::window::{CMD, Event, Key, Window};
use bramble_gui::{Screen, rgb};

const COLORS: [u32; 9] = [
    rgb(28, 28, 30),
    rgb(255, 59, 48),
    rgb(255, 149, 0),
    rgb(255, 204, 0),
    rgb(52, 199, 89),
    rgb(0, 122, 255),
    rgb(88, 86, 214),
    rgb(175, 82, 222),
    rgb(142, 142, 147),
];
const SIZES: [f32; 3] = [2.0, 6.0, 14.0];
const PAPER: u32 = rgb(255, 255, 255);
const UNDO_MAX: usize = 12;

struct Sketch {
    canvas: Screen,
    color: usize,
    size: usize,
    eraser: bool,
    last: Option<(f32, f32)>,
    undo: Vec<Screen>,
    status: String,
    edited: bool,
}

enum Tool {
    Color(usize),
    Size(usize),
    Eraser,
    Clear,
    Save,
}

fn toolbar_h(win: &Window) -> i32 {
    win.px(44.0)
}

fn tools(win: &Window) -> Vec<(Tool, Rect)> {
    let h = toolbar_h(win);
    let d = win.px(24.0);
    let y = (h - d) / 2;
    let mut x = win.px(12.0);
    let mut v = Vec::new();
    for i in 0..COLORS.len() {
        v.push((Tool::Color(i), Rect::new(x, y, d, d)));
        x += d + win.px(6.0);
    }
    x += win.px(10.0);
    for i in 0..SIZES.len() {
        v.push((Tool::Size(i), Rect::new(x, y, d, d)));
        x += d + win.px(4.0);
    }
    x += win.px(10.0);
    let bw = win.px(58.0);
    v.push((Tool::Eraser, Rect::new(x, y, bw, d)));
    x += bw + win.px(6.0);
    v.push((Tool::Clear, Rect::new(x, y, bw, d)));
    x += bw + win.px(6.0);
    v.push((Tool::Save, Rect::new(x, y, bw, d)));
    v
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

fn save_path() -> PathBuf {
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

impl Sketch {
    fn grow(&mut self, w: i32, h: i32) {
        if w <= self.canvas.w && h <= self.canvas.h {
            return;
        }
        let mut c = Screen::new(w.max(self.canvas.w), h.max(self.canvas.h), PAPER);
        c.blit(&self.canvas, 0, 0);
        self.canvas = c;
    }

    fn ink(&self) -> u32 {
        if self.eraser { PAPER } else { COLORS[self.color] }
    }

    fn width(&self, scale: f32) -> f32 {
        let base = SIZES[self.size] * scale;
        if self.eraser { base * 2.5 } else { base }
    }

    fn save(&mut self, view: (i32, i32)) {
        let mut out = Screen::new(view.0.min(self.canvas.w), view.1.min(self.canvas.h), PAPER);
        out.blit(&self.canvas, 0, 0);
        let path = save_path();
        self.status = match fs::write(&path, bmp(&out)) {
            Ok(()) => {
                self.edited = false;
                format!("Saved {}", path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()))
            }
            Err(e) => format!("Could not save: {e}"),
        };
    }
}

fn draw(win: &mut Window, fonts: &mut Fonts, sk: &Sketch) {
    let scale = win.scale;
    let px = |p: f32| (p * scale + 0.5) as i32;
    let th = toolbar_h(win);
    let list = tools(win);
    let (w, h) = (win.screen.w, win.screen.h);
    let t = LIGHT;
    let s = &mut win.screen;
    s.blit(&sk.canvas, 0, th);
    s.fill(0, th + sk.canvas.h, w, h, PAPER);
    s.fill(0, 0, w, th, t.window);
    s.fill(0, th - 1, w, 1, t.line);
    let small = 11.0 * win.scale;
    for (tool, r) in &list {
        match tool {
            Tool::Color(i) => {
                let (cx, cy) = r.center();
                if *i == sk.color && !sk.eraser {
                    ui::circle(s, cx as f32, cy as f32, r.w as f32 / 2.0, t.accent);
                    ui::circle(s, cx as f32, cy as f32, r.w as f32 / 2.0 - 2.0 * win.scale, t.window);
                }
                ui::circle(s, cx as f32, cy as f32, r.w as f32 / 2.0 - 4.0 * win.scale, COLORS[*i]);
            }
            Tool::Size(i) => {
                if *i == sk.size {
                    rounded(s, *r, 6.0 * win.scale, t.button_hi);
                }
                let (cx, cy) = r.center();
                ui::circle(s, cx as f32, cy as f32, (SIZES[*i] * win.scale / 2.0).max(1.5), t.text);
            }
            Tool::Eraser | Tool::Clear | Tool::Save => {
                let (label, on) = match tool {
                    Tool::Eraser => ("Eraser", sk.eraser),
                    Tool::Clear => ("Clear", false),
                    _ => ("Save", false),
                };
                rounded(s, *r, 6.0 * win.scale, if on { t.accent } else { t.button });
                if !on {
                    let b = *r;
                    let line = t.line;
                    for (x, y, ww, hh) in [(b.x, b.y, b.w, 1), (b.x, b.y + b.h - 1, b.w, 1)] {
                        s.fill(x + px(4.0), y, ww - px(8.0), hh, line);
                    }
                }
                text_centered(s, &mut fonts.regular, *r, small, label, if on { t.accent_text } else { t.text });
            }
        }
    }
    if !sk.status.is_empty() {
        let tw = fonts.regular.measure(small, &sk.status);
        let (a, _) = fonts.regular.metrics(small);
        s.text(&mut fonts.regular, w - tw - px(12.0), (th + a) / 2 - px(1.0), small, &sk.status, t.dim);
    }
}

fn main() {
    let mut win = match Window::open("Sketch", 760, 520) {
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
    let mut sk = Sketch { canvas: Screen::new(1, 1, PAPER), color: 0, size: 1, eraser: false, last: None, undo: Vec::new(), status: String::new(), edited: false };
    while win.open {
        let Some(e) = win.next(-1) else { continue };
        let th = toolbar_h(&win);
        let view = (win.screen.w, win.screen.h - th);
        match e {
            Event::Resize { w, h, .. } => sk.grow(w, h - th),
            Event::Close => break,
            Event::Down { x, y, button: 1, .. } if y < th => {
                let hit = tools(&win).into_iter().find(|(_, r)| r.contains(x, y)).map(|(t, _)| t);
                match hit {
                    Some(Tool::Color(i)) => {
                        sk.color = i;
                        sk.eraser = false;
                    }
                    Some(Tool::Size(i)) => sk.size = i,
                    Some(Tool::Eraser) => sk.eraser = !sk.eraser,
                    Some(Tool::Clear) => {
                        sk.undo.push(Screen { w: sk.canvas.w, h: sk.canvas.h, px: sk.canvas.px.clone() });
                        sk.canvas.px.fill(PAPER);
                        sk.status.clear();
                    }
                    Some(Tool::Save) => sk.save(view),
                    None => continue,
                }
            }
            Event::Down { x, y, button: 1, .. } => {
                sk.undo.push(Screen { w: sk.canvas.w, h: sk.canvas.h, px: sk.canvas.px.clone() });
                if sk.undo.len() > UNDO_MAX {
                    sk.undo.remove(0);
                }
                let p = (x as f32, (y - th) as f32);
                let (ink, width) = (sk.ink(), sk.width(win.scale));
                ui::circle(&mut sk.canvas, p.0, p.1, width / 2.0, ink);
                sk.last = Some(p);
                sk.edited = true;
                sk.status.clear();
            }
            Event::Move { x, y, held: true } => {
                let Some(l) = sk.last else { continue };
                let p = (x as f32, (y - th) as f32);
                let (ink, width) = (sk.ink(), sk.width(win.scale));
                ui::line(&mut sk.canvas, l.0, l.1, p.0, p.1, width, ink);
                sk.last = Some(p);
            }
            Event::Up { .. } => {
                if sk.last.take().is_none() {
                    continue;
                }
            }
            Event::Key { key: Key::Char('z'), mods } if mods & CMD != 0 => {
                let Some(prev) = sk.undo.pop() else { continue };
                sk.canvas = prev;
            }
            Event::Key { key: Key::Char('s'), mods } if mods & CMD != 0 => sk.save(view),
            Event::Key { key: Key::Char('e'), .. } => sk.eraser = !sk.eraser,
            Event::Key { key: Key::Char(c @ '1'..='9'), mods } if mods & CMD == 0 => {
                sk.color = c as usize - '1' as usize;
                sk.eraser = false;
            }
            _ => continue,
        }
        draw(&mut win, &mut fonts, &sk);
        win.present();
    }
}
