use bramble_gui::ui::{self, Fonts, Rect, rounded, text_centered};
use bramble_gui::window::{self, CMD, Event, Key, NO_TITLE, SEAMLESS, Window};
use bramble_gui::{Screen, rgb};

const KEYS: [[&str; 4]; 5] = [["C", "±", "%", "÷"], ["7", "8", "9", "×"], ["4", "5", "6", "−"], ["1", "2", "3", "+"], ["0", "0", ".", "="]];

#[derive(Default)]
struct Calc {
    shown: String,
    acc: Option<f64>,
    op: Option<char>,
    fresh: bool,
    pressed: Option<(usize, usize)>,
}

fn format(v: f64) -> String {
    if !v.is_finite() {
        return String::from("Error");
    }
    if v != 0.0 && (v.abs() >= 1e15 || v.abs() < 1e-9) {
        return format!("{v:e}");
    }
    let mut s = format!("{v:.10}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { String::from("0") } else { s }
}

impl Calc {
    fn has_entry(&self) -> bool {
        !self.fresh && !self.shown.is_empty() && self.shown != "0"
    }

    fn value(&self) -> f64 {
        self.shown.parse().unwrap_or(0.0)
    }

    fn apply(&mut self) {
        let v = self.value();
        let r = match (self.acc, self.op) {
            (Some(a), Some('+')) => a + v,
            (Some(a), Some('−')) => a - v,
            (Some(a), Some('×')) => a * v,
            (Some(a), Some('÷')) => a / v,
            _ => v,
        };
        self.shown = format(r);
        self.acc = Some(r);
    }

    fn press(&mut self, k: &str) {
        if self.shown.is_empty() {
            self.shown = String::from("0");
        }
        match k {
            "C" if self.has_entry() => {
                self.shown = String::from("0");
                self.fresh = true;
            }
            "C" => *self = Calc { shown: String::from("0"), ..Calc::default() },
            "±" => self.shown = format(-self.value()),
            "%" => self.shown = format(self.value() / 100.0),
            "+" | "−" | "×" | "÷" => {
                if self.op.is_some() && !self.fresh {
                    self.apply();
                } else {
                    self.acc = Some(self.value());
                }
                self.op = k.chars().next();
                self.fresh = true;
            }
            "=" => {
                self.apply();
                self.op = None;
                self.fresh = true;
            }
            "." => {
                if self.fresh {
                    self.shown = String::from("0");
                    self.fresh = false;
                }
                if !self.shown.contains('.') {
                    self.shown.push('.');
                }
            }
            "⌫" => {
                if !self.fresh {
                    self.shown.pop();
                    if self.shown.is_empty() || self.shown == "-" {
                        self.shown = String::from("0");
                    }
                }
            }
            d => {
                if self.fresh || self.shown == "0" || self.shown == "Error" {
                    self.shown.clear();
                    self.fresh = false;
                }
                if self.shown.len() < 16 {
                    self.shown.push_str(d);
                }
            }
        }
    }
}

struct Layout {
    display: Rect,
    cells: Vec<(usize, usize, Rect)>,
}

fn layout(w: i32, h: i32, s: f32) -> Layout {
    let pad = (8.0 * s) as i32;
    let gap = (6.0 * s) as i32;
    let display_h = (h as f32 * 0.24) as i32;
    let display = Rect::new(pad, pad, w - 2 * pad, display_h);
    let top = pad + display_h + gap;
    let cw = (w - 2 * pad - 3 * gap) / 4;
    let ch = (h - top - pad - 4 * gap) / 5;
    let mut cells = Vec::new();
    for (r, row) in KEYS.iter().enumerate() {
        for c in 0..4 {
            if r == 4 && c == 1 {
                continue;
            }
            let span = if r == 4 && c == 0 { 2 } else { 1 };
            let x = pad + c as i32 * (cw + gap);
            let y = top + r as i32 * (ch + gap);
            cells.push((r, c, Rect::new(x, y, cw * span + gap * (span - 1), ch)));
            let _ = row;
        }
    }
    Layout { display, cells }
}

fn draw(win: &mut Window, fonts: &mut Fonts, calc: &Calc) {
    let s = win.scale;
    let (w, h) = (win.screen.w, win.screen.h);
    let screen: &mut Screen = &mut win.screen;
    screen.fill(0, 0, w, h, rgb(36, 36, 38));
    let l = layout(w, h, s);
    let shown = if calc.shown.is_empty() { "0" } else { &calc.shown };
    let mut size = l.display.h as f32 * 0.5;
    while size > 10.0 && fonts.regular.measure(size, shown) > l.display.w - (8.0 * s) as i32 {
        size -= 1.0;
    }
    let tw = fonts.regular.measure(size, shown);
    let (ascent, _) = fonts.regular.metrics(size);
    screen.text(&mut fonts.regular, l.display.x + l.display.w - tw, l.display.y + l.display.h - (10.0 * s) as i32, size, shown, rgb(250, 250, 250));
    let _ = ascent;
    for &(r, c, rect) in &l.cells {
        let label = if (r, c) == (0, 0) && !calc.has_entry() { "AC" } else { KEYS[r][c] };
        let op = c == 3;
        let fn_row = r == 0 && c < 3;
        let active = op && calc.op.is_some_and(|o| o.to_string() == label) && calc.fresh && label != "=";
        let mut fill = if op { rgb(255, 159, 10) } else if fn_row { rgb(165, 165, 168) } else { rgb(80, 80, 84) };
        let mut ink = if fn_row { rgb(20, 20, 20) } else { rgb(250, 250, 250) };
        if active {
            fill = rgb(250, 250, 250);
            ink = rgb(255, 159, 10);
        }
        if calc.pressed == Some((r, c)) {
            fill = ui::shade(fill, 40);
        }
        rounded(screen, rect, rect.h.min(rect.w) as f32 / 2.0, fill);
        if !symbol(screen, rect, label, ink) {
            text_centered(screen, &mut fonts.regular, rect, rect.h as f32 * 0.42, label, ink);
        }
    }
}

fn symbol(s: &mut Screen, r: Rect, label: &str, ink: u32) -> bool {
    let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
    let k = r.h.min(r.w) as f32 * 0.17;
    let t = (r.h as f32 * 0.06).max(1.5);
    match label {
        "+" => {
            ui::line(s, cx - k, cy, cx + k, cy, t, ink);
            ui::line(s, cx, cy - k, cx, cy + k, t, ink);
        }
        "−" => ui::line(s, cx - k, cy, cx + k, cy, t, ink),
        "×" => {
            let d = k * 0.75;
            ui::line(s, cx - d, cy - d, cx + d, cy + d, t, ink);
            ui::line(s, cx - d, cy + d, cx + d, cy - d, t, ink);
        }
        "÷" => {
            ui::line(s, cx - k, cy, cx + k, cy, t, ink);
            ui::circle(s, cx, cy - k * 0.65, t * 0.75, ink);
            ui::circle(s, cx, cy + k * 0.65, t * 0.75, ink);
        }
        "=" => {
            ui::line(s, cx - k, cy - k * 0.35, cx + k, cy - k * 0.35, t, ink);
            ui::line(s, cx - k, cy + k * 0.35, cx + k, cy + k * 0.35, t, ink);
        }
        "±" => {
            ui::line(s, cx - k * 0.7, cy - k * 0.35, cx + k * 0.7, cy - k * 0.35, t * 0.8, ink);
            ui::line(s, cx, cy - k * 1.05, cx, cy + k * 0.35, t * 0.8, ink);
            ui::line(s, cx - k * 0.7, cy + k * 0.75, cx + k * 0.7, cy + k * 0.75, t * 0.8, ink);
        }
        _ => return false,
    }
    true
}

fn hit(win: &Window, x: i32, y: i32) -> Option<(usize, usize)> {
    layout(win.screen.w, win.screen.h, win.scale).cells.iter().find(|(_, _, r)| r.contains(x, y)).map(|&(r, c, _)| (r, c))
}

fn key_label(key: Key) -> Option<&'static str> {
    Some(match key {
        Key::Char(c) => match c {
            '0' => "0",
            '1' => "1",
            '2' => "2",
            '3' => "3",
            '4' => "4",
            '5' => "5",
            '6' => "6",
            '7' => "7",
            '8' => "8",
            '9' => "9",
            '.' | ',' => ".",
            '+' => "+",
            '-' => "−",
            '*' | 'x' => "×",
            '/' => "÷",
            '%' => "%",
            '=' => "=",
            'c' | 'C' => "C",
            _ => return None,
        },
        Key::Enter => "=",
        Key::Esc => "C",
        Key::Back | Key::Delete => "⌫",
        _ => return None,
    })
}

fn main() {
    let mut win = match Window::open("Calculator", 232, 340) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("calculator: cannot open a window ({e}); run it from the desktop");
            std::process::exit(1);
        }
    };
    let Some(mut fonts) = Fonts::system() else {
        eprintln!("calculator: cannot load the system fonts");
        std::process::exit(1);
    };
    win.set_style(SEAMLESS | NO_TITLE);
    let mut calc = Calc { shown: String::from("0"), ..Calc::default() };
    while win.open {
        let Some(e) = win.next(-1) else { continue };
        let redraw = match e {
            Event::Resize { .. } => true,
            Event::Down { x, y, button: 1, .. } => {
                calc.pressed = hit(&win, x, y);
                calc.pressed.is_some()
            }
            Event::Up { x, y, .. } => {
                let was = calc.pressed.take();
                if let Some(k) = was.filter(|&k| hit(&win, x, y) == Some(k)) {
                    calc.press(KEYS[k.0][k.1]);
                }
                was.is_some()
            }
            Event::Key { key: Key::Char('c'), mods } if mods & CMD != 0 => {
                window::set_clipboard(&calc.shown);
                false
            }
            Event::Key { key: Key::Char('v'), mods } if mods & CMD != 0 => {
                let text = window::clipboard();
                if let Ok(v) = text.trim().parse::<f64>() {
                    calc.shown = format(v);
                    calc.fresh = false;
                }
                true
            }
            Event::Key { key, mods } if mods & CMD == 0 => match key_label(key) {
                Some(k) => {
                    calc.press(k);
                    true
                }
                None => false,
            },
            _ => false,
        };
        if redraw && win.open {
            draw(&mut win, &mut fonts, &calc);
            win.present();
        }
    }
}
