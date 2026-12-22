use std::fs;

use bramble_draw::art::{self, Look};
use bramble_draw::brand;
use bramble_draw::metrics::M;
use bramble_draw::ui::{self, draw_centered};
use bramble_draw::{Face, Rect, Surface, font, theme};
use bramble_gui::sys::syscall;
use bramble_gui::window::{CMD, Event, Key, NO_TITLE, SEAMLESS, Window};

const DESK_OPEN: u64 = 1038;
const FONT_DIR: &str = "/System/Library/Fonts/";
const FONTS: [&str; 4] = ["UI-Regular.ttf", "UI-Bold.ttf", "Mono-Regular.ttf", "Mono-Bold.ttf"];

fn load_fonts() -> bool {
    let mut sources: Vec<&'static [u8]> = Vec::new();
    for name in FONTS {
        match fs::read(format!("{FONT_DIR}{name}")) {
            Ok(b) => sources.push(Box::leak(b.into_boxed_slice())),
            Err(_) => return false,
        }
    }
    font::install(&sources);
    true
}

fn read_theme() {
    let Ok(text) = fs::read_to_string("/proc/bramble/desktop") else { return };
    for line in text.lines() {
        match line.split_once('=') {
            Some(("dark", v)) => {
                theme::set_dark(v == "1");
            }
            Some(("style", v)) => {
                theme::set_style(theme::Style::of((v.trim() == "1") as u8));
            }
            Some(("accent", v)) => theme::set_accent(u32::from_str_radix(v, 16).unwrap_or(0x00_7A_FF) | 0xFF00_0000),
            _ => {}
        }
    }
}

struct Facts {
    version: String,
    board: String,
    ram: u64,
    display: String,
}

fn facts() -> Facts {
    let text = fs::read_to_string("/proc/bramble/sysinfo").unwrap_or_default();
    let mut f = Facts { version: String::new(), board: String::new(), ram: 0, display: String::new() };
    for line in text.lines() {
        let mut it = line.split('\t');
        match (it.next(), it.next(), it.next()) {
            (Some("version"), Some(v), _) => f.version = v.to_string(),
            (Some("board"), Some(v), _) => f.board = v.to_string(),
            (Some("ram"), Some(v), _) => f.ram = v.parse().unwrap_or(0),
            (Some("display"), Some(w), Some(h)) => f.display = format!("{w} × {h}"),
            (Some("section"), _, _) => break,
            _ => {}
        }
    }
    f
}

fn rects(m: &M, w: i32, h: i32) -> (Rect, Rect) {
    let bw = m.p(176.0);
    let x = (w - bw) / 2;
    (Rect::new(x, h - m.p(76.0), bw, m.p(24.0)), Rect::new(x, h - m.p(44.0), bw, m.p(24.0)))
}

fn draw(win: &mut Window, f: &Facts, logged: &mut bool, pressed: Option<usize>) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let mut s = Surface { w: win.screen.w, h: win.screen.h, px: std::mem::take(&mut win.screen.px) };
    let b = s.bounds();
    let t = theme::get();
    s.fill(b, t.window);
    let clip = s.bounds();
    let cx = b.w / 2;
    let look = if t.dark { Look::Dark } else { Look::Light };
    let logo_w = b.w as f32 * 0.7;
    let logo_h = logo_w * brand::LOGO.height / brand::LOGO.width;
    let top = m.p(18.0) as f32;
    art::wordmark(&mut s, cx as f32 - logo_w / 2.0, top, logo_h, look);
    let mut y = (top + logo_h) as i32 + m.p(28.0);
    draw_centered(&mut s, cx, y, Face::Regular, m.small, &format!("Version {}", f.version), t.dim, clip);
    y += m.p(28.0);
    let rows = [("Board", f.board.clone()), ("Memory", ui::mem_size(f.ram)), ("Display", f.display.clone())];
    for (label, value) in rows {
        let lw = font::measure(Face::Bold, m.small, label);
        font::draw(&mut s, (cx - m.p(6.0) - lw) as f32, y, Face::Bold, m.small, label, t.text, clip);
        let v = ui::ellipsize(Face::Regular, m.small, &value, b.w / 2 - m.p(16.0));
        font::draw(&mut s, (cx + m.p(6.0)) as f32, y, Face::Regular, m.small, &v, t.dim, clip);
        y += m.p(17.0);
    }
    let (system, more) = rects(&m, b.w, b.h);
    ui::button_state(&mut s, &m, system, "System Information…", true, pressed == Some(0), true);
    ui::button_state(&mut s, &m, more, "More Info…", false, pressed == Some(1), true);
    if !*logged {
        *logged = true;
        println!("about: buttons {} {} and {} {}", system.x + system.w / 2, system.y + system.h / 2, more.x + more.w / 2, more.y + more.h / 2);
    }
    win.screen.px = s.px;
    win.present();
}

fn button_at(win: &Window, x: i32, y: i32) -> Option<usize> {
    let m = M::scaled(win.scale);
    let (system, more) = rects(&m, win.screen.w, win.screen.h);
    if system.contains(x, y) {
        Some(0)
    } else if more.contains(x, y) {
        Some(1)
    } else {
        None
    }
}

fn act(i: usize) {
    open(if i == 0 { "app:System Information" } else { "settings:about" });
}

fn open(url: &str) {
    syscall(DESK_OPEN, url.as_ptr() as u64, url.len() as u64, 0, 0);
}

fn main() {
    if !load_fonts() {
        eprintln!("about: cannot load the system fonts");
        std::process::exit(1);
    }
    read_theme();
    let mut win = match Window::open("", 290, 276) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("about: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    win.set_style(SEAMLESS | NO_TITLE);
    let f = facts();
    let mut logged = false;
    let mut pressed = None;
    let mut lit = None;
    draw(&mut win, &f, &mut logged, lit);
    while win.open {
        let Some(e) = win.next(5000) else { continue };
        win.apply(&e);
        match e {
            Event::Close => break,
            Event::Resize { .. } => {
                logged = false;
                draw(&mut win, &f, &mut logged, lit);
            }
            Event::Focus(_) => {
                read_theme();
                draw(&mut win, &f, &mut logged, lit);
            }
            Event::Down { x, y, .. } => {
                pressed = button_at(&win, x, y);
                lit = pressed;
                if lit.is_some() {
                    draw(&mut win, &f, &mut logged, lit);
                }
            }
            Event::Move { x, y, held: true } if pressed.is_some() => {
                let now = if button_at(&win, x, y) == pressed { pressed } else { None };
                if now != lit {
                    lit = now;
                    draw(&mut win, &f, &mut logged, lit);
                }
            }
            Event::Up { x, y, .. } => {
                if let Some(i) = pressed.take() {
                    lit = None;
                    draw(&mut win, &f, &mut logged, lit);
                    if button_at(&win, x, y) == Some(i) {
                        act(i);
                    }
                }
            }
            Event::Key { key: Key::Enter, mods } if mods & CMD == 0 => act(0),
            Event::Menu(_) => {
                if let Event::Key { key: Key::Char('w' | 'q'), mods } = e.shortcut()
                    && mods & CMD != 0
                {
                    break;
                }
            }
            Event::Key { key: Key::Char('w' | 'q'), mods } if mods & CMD != 0 => break,
            _ => {}
        }
    }
    win.close();
}
