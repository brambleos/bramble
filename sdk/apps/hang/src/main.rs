use std::fs;

use bramble_draw::metrics::M;
use bramble_draw::{Face, Surface, font, theme};
use bramble_gui::window::Window;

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
            Some(("style", v)) => {
                theme::set_style(theme::Style::of((v.trim() == "1") as u8));
            }
            Some(("accent", v)) => {
                theme::set_accent(u32::from_str_radix(v, 16).unwrap_or(0x00_7A_FF) | 0xFF00_0000);
            }
            _ => {}
        }
    }
}

/// Paint one frame so the window is on screen and its title is set, using the
/// same draw path as a normal app.
fn draw(win: &mut Window) {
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
    s.fill(b, t.window);
    let clip = b;
    let cx = b.w / 2;
    let cy = b.h / 2;
    let title = "This app is hung";
    let sub = "It never reads its events again.";
    let sub2 = "Use Force Quit to close it.";
    let tw = font::measure(Face::Bold, m.font, title);
    font::draw(&mut s, (cx - tw / 2) as f32, cy - m.p(24.0), Face::Bold, m.font, title, t.text, clip);
    let sw = font::measure(Face::Regular, m.small, sub);
    font::draw(&mut s, (cx - sw / 2) as f32, cy + m.p(2.0), Face::Regular, m.small, sub, t.dim, clip);
    let s2w = font::measure(Face::Regular, m.small, sub2);
    font::draw(&mut s, (cx - s2w / 2) as f32, cy + m.p(18.0), Face::Regular, m.small, sub2, t.dim, clip);
    win.screen.px = s.px;
    win.present();
}

fn main() {
    if !load_fonts() {
        eprintln!("hang: cannot load the system fonts");
        std::process::exit(1);
    }
    read_theme();
    let mut win = match Window::open("Hung", 340, 210) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("hang: cannot open a window ({e})");
            std::process::exit(1);
        }
    };
    // One frame, then stop reading the event queue entirely. The window stays
    // on screen (and in the Force Quit list) but the process is wedged: it will
    // never process a close, a key, or an exit request, so only a real kill
    // (Force Quit) can end it.
    draw(&mut win);
    println!("hang: window up; now hung (ignoring all events)");
    // A real endless loop with no sleep: the process spins on its own core and
    // never reads the event queue again, so it is genuinely wedged.
    loop {
        std::hint::spin_loop();
    }
}
