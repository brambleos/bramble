// The echo test app (n-cmdtab2).
//
// It exists to be looked at, not used: every key it receives is drawn on its
// window, so a screendump is the record of what the desktop delivered. The
// background is white while the key came with no Cmd held and red while Cmd
// was held for it - the switcher's release is what the colour proves - and
// the modifier bits travel as a small line of hex under the key.

use std::fs;

use bramble_draw::metrics::M;
use bramble_draw::{Face, Surface, font, theme};
use bramble_gui::window::{CMD, Event, Window};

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
    let Ok(text) = fs::read_to_string("/proc/bramble/desktop") else {
        return;
    };
    for line in text.lines() {
        match line.split_once('=') {
            Some(("dark", v)) => {
                theme::set_dark(v == "1");
            }
            Some(("accent", v)) => {
                theme::set_accent(u32::from_str_radix(v, 16).unwrap_or(0x00_7A_FF) | 0xFF00_0000);
            }
            _ => {}
        }
    }
}

fn key_name(k: &bramble_gui::window::Key) -> String {
    match k {
        bramble_gui::window::Key::Char(c) => format!("'{c}'"),
        bramble_gui::window::Key::Enter => "Enter".into(),
        bramble_gui::window::Key::Back => "Back".into(),
        bramble_gui::window::Key::Tab => "Tab".into(),
        bramble_gui::window::Key::Esc => "Esc".into(),
        bramble_gui::window::Key::Left => "Left".into(),
        bramble_gui::window::Key::Right => "Right".into(),
        bramble_gui::window::Key::Up => "Up".into(),
        bramble_gui::window::Key::Down => "Down".into(),
        bramble_gui::window::Key::Home => "Home".into(),
        bramble_gui::window::Key::End => "End".into(),
        bramble_gui::window::Key::PageUp => "PageUp".into(),
        bramble_gui::window::Key::PageDown => "PageDown".into(),
        bramble_gui::window::Key::Delete => "Delete".into(),
        bramble_gui::window::Key::F(n) => format!("F{n}"),
    }
}

fn draw(win: &mut Window, key: &str, mods: u32, red: bool) {
    if win.screen.w <= 1 || win.screen.h <= 1 {
        return;
    }
    let m = M::scaled(win.scale);
    let mut s = Surface {
        w: win.screen.w,
        h: win.screen.h,
        px: std::mem::take(&mut win.screen.px),
    };
    let b = s.bounds();
    let t = theme::get();
    // The background is the release proof: white, no Cmd held for the key;
    // red, the key arrived while Cmd was still down.
    s.fill(b, if red { 0xFF_E0_30_30 } else { 0xFF_F4_F4_F6 });
    let ink: u32 = 0xFF_1A_1A_1A;
    let cx = b.w / 2;
    let kw = font::measure(Face::Bold, m.font, key);
    let ky = b.h / 2 - m.p(18.0);
    font::draw(&mut s, (cx - kw / 2) as f32, ky, Face::Bold, m.font, key, ink, b);
    let line = format!("mods {mods:#04x}");
    let lw = font::measure(Face::Regular, m.small, &line);
    let ly = ky + m.p(30.0) + (m.p(20.0) + font::metrics(Face::Regular, m.small).0) / 2;
    font::draw(&mut s, (cx - lw / 2) as f32, ly, Face::Regular, m.small, &line, t.dim, b);
    win.screen.px = s.px;
    win.present();
}

fn main() {
    if !load_fonts() {
        eprintln!("echo: cannot load the system fonts");
        std::process::exit(1);
    }
    read_theme();
    let mut win = match Window::open("Echo", 340, 200) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("echo: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    let mut key = String::from("(waiting)");
    let mut mods: u32 = 0;
    let mut red = false;
    println!("echo: window up; reading keys");
    loop {
        if let Some(e) = win.next(500) {
            match e {
                Event::Key { key: k, mods: m } => {
                    let name = key_name(&k);
                    println!("echo: key {name} mods={m:#04x}");
                    key = name;
                    mods = m;
                    red = m & CMD != 0;
                }
                Event::Resize { .. } | Event::Shown(true) | Event::Open => {}
                Event::Close => break,
                _ => continue,
            }
        }
        draw(&mut win, &key, mods, red);
    }
}
