mod bridge;
mod client;
mod draw;
mod keymap;
mod shared;
mod surface;
mod sys;
mod wire;

use bramble_gui::window::{self, Event, Key, Menu, MenuItem, Wake};

use bridge::Bridge;

const WATCH_MAX: usize = 16;
const ZOOM: u32 = 2;

fn key_code(k: Key) -> (u32, u32) {
    match k {
        Key::Char(c) => (0, c as u32),
        Key::Enter => (1, 13),
        Key::Back => (2, 0),
        Key::Tab => (3, 9),
        Key::Esc => (4, 0),
        Key::Left => (5, 0),
        Key::Right => (6, 0),
        Key::Up => (7, 0),
        Key::Down => (8, 0),
        Key::Home => (9, 0),
        Key::End => (10, 0),
        Key::PageUp => (11, 0),
        Key::PageDown => (12, 0),
        Key::Delete => (13, 0),
        Key::F(n) => (13 + n as u32, 0),
    }
}

fn event(b: &mut Bridge, win: u32, e: Event) {
    match e {
        Event::Resize { w, h, scale } => b.resized(win, w, h, scale as f64),
        Event::Close => b.close_request(win),
        Event::Move { x, y, .. } => {
            b.motion(win, x, y);
        }
        Event::Down { x, y, button, .. } => b.button(win, x, y, button, true),
        Event::Up { x, y, button, .. } => b.button(win, x, y, button, false),
        Event::Wheel { x, y, dy } => b.wheel(win, x, y, dy),
        Event::Key { key, mods } => {
            let (kind, c) = key_code(key);
            b.key(win, kind, mods, c);
        }
        Event::Focus(on) => b.focused(win, on),
        Event::Menu(id) if id == 'w' as u32 => b.close_request(win),
        Event::Menu(ZOOM) => b.zoom_focused(),
        _ => {}
    }
}

fn main() {
    let uid = sys::uid();
    let dir = std::env::var("XDG_RUNTIME_DIR").ok().filter(|d| d.starts_with('/')).unwrap_or_else(|| format!("/run/user/{uid}"));
    sys::mkdir(&dir, 0o700);
    let name = std::env::var("WAYLAND_DISPLAY").ok().filter(|n| !n.is_empty() && !n.contains('/')).unwrap_or_else(|| String::from("wayland-0"));
    let path = format!("{dir}/{name}");
    sys::unlink(&path);
    let listen = match sys::listen(&path) {
        Ok(fd) => fd,
        Err(e) => {
            eprintln!("wayland: cannot listen on {path} (error {e})");
            std::process::exit(1);
        }
    };
    let mut b = Bridge::new(listen);
    b.run = dir;
    window::set_app_menus(&[Menu::new("Window", vec![MenuItem::key("Close Window", 'w'), MenuItem::new("Zoom", ZOOM)])]);
    println!("wayland: listening on {path}, screen {}x{} at scale {:.2}", b.screen.0, b.screen.1, b.scale);
    loop {
        b.accept();
        b.poll();
        b.tick(sys::now_ms());
        b.render();
        b.flush();
        let fds = b.fds();
        let mut timeout = b.timeout(sys::now_ms());
        if fds.len() > WATCH_MAX && !(0..=10).contains(&timeout) {
            timeout = 10;
        }
        match window::wait(timeout, &fds[..fds.len().min(WATCH_MAX)]) {
            Wake::Event(win, e) => event(&mut b, win, e),
            Wake::Ready | Wake::Idle => {}
        }
    }
}
