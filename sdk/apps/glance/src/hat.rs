use std::time::Duration;

use bramble_draw::{Rect, Surface};
use bramble_gui::sys::syscall;

use crate::{App, Paint, load_fonts, now_ms, read_desktop, render};

const NR: u64 = 1060;
const OP_INFO: u64 = 0;
const OP_PRESENT: u64 = 1;
const OP_TOUCH: u64 = 2;
const EAGAIN: i64 = -11;
const ENODEV: i64 = -19;
const W: i32 = 480;
const H: i32 = 320;
const DOWN: i64 = 1;
const MOVE: i64 = 2;
const UP: i64 = 3;
const RETRIES: u32 = 4000;
const IDLE_MS: i64 = 40;
const HELD_MS: i64 = 15;

fn present(s: &Surface, r: Rect) -> bool {
    let (x0, y0) = (r.x.max(0), r.y.max(0));
    let (x1, y1) = ((r.x + r.w).min(W), (r.y + r.h).min(H));
    if x1 <= x0 || y1 <= y0 {
        return true;
    }
    let mut y = y0;
    let mut tries = 0;
    while y < y1 {
        let packed = x0 as u64 | (y as u64) << 16 | ((x1 - x0) as u64) << 32 | ((y1 - y) as u64) << 48;
        let at = s.px.as_ptr() as u64 + ((y * s.w + x0) as u64) * 4;
        let n = syscall(NR, OP_PRESENT, packed, at, s.w as u64);
        if n > 0 {
            y += n as i32;
            tries = 0;
        } else if n == ENODEV {
            return false;
        } else if n == EAGAIN && tries < RETRIES {
            tries += 1;
            std::thread::sleep(Duration::from_millis(2));
        } else {
            eprintln!("glance: the 3.5-inch screen refused a picture ({n})");
            return true;
        }
    }
    true
}

fn wait_for_screen(why: &str) {
    println!("glance: {why}; waiting for it to be turned on");
    while syscall(NR, OP_INFO, 0, 0, 0) < 0 {
        std::thread::sleep(Duration::from_secs(2));
    }
    println!("glance: the 3.5-inch screen is on");
}

pub fn run() -> ! {
    if syscall(NR, OP_INFO, 0, 0, 0) < 0 {
        wait_for_screen("the 3.5-inch screen is off");
    }
    if !load_fonts() {
        eprintln!("glance: cannot load the system fonts");
        std::process::exit(1);
    }
    read_desktop();
    let mut app = App::new();
    app.board.resize(W, H, 1.0);
    let mut s = Surface { w: W, h: H, px: vec![0; (W * H) as usize] };
    println!("glance: running full-screen on the 3.5-inch screen, {W} x {H}");
    let mut dirty = true;
    let mut first = true;
    loop {
        let mut touched = false;
        loop {
            let v = syscall(NR, OP_TOUCH, 0, 0, 0);
            if v == ENODEV {
                wait_for_screen("the 3.5-inch screen was turned off");
                dirty = true;
                first = true;
                break;
            }
            if v <= 0 {
                break;
            }
            let (kind, x, y) = (v >> 32, ((v >> 16) & 0xFFFF) as i32, (v & 0xFFFF) as i32);
            touched = true;
            match kind {
                DOWN => dirty |= app.click(x, y),
                MOVE => {
                    if let Some((px, py, _)) = app.press
                        && ((x - px).abs() > 12 || (y - py).abs() > 12)
                    {
                        app.press = None;
                    }
                }
                UP => app.press = None,
                _ => {}
            }
        }
        if app.sheet.is_none() && app.held() {
            dirty = true;
        }
        if let Some(sh) = app.sheet.as_mut()
            && sh.tick()
        {
            dirty = true;
        }
        dirty |= app.poll();
        let now = now_ms().div_euclid(1000);
        let what = if dirty {
            Paint::Full
        } else if now.div_euclid(60) != app.minute {
            Paint::Minute
        } else if app.config.seconds && now != app.second {
            Paint::Seconds
        } else {
            Paint::Nothing
        };
        let (what, rects) = render(&mut app, &mut s, what, 1.0);
        let shown = match what {
            Paint::Nothing => true,
            Paint::Minute | Paint::Seconds if !rects.is_empty() || matches!(what, Paint::Seconds) => rects.into_iter().all(|r| present(&s, r)),
            _ => present(&s, Rect { x: 0, y: 0, w: W, h: H }),
        };
        if !shown {
            wait_for_screen("the 3.5-inch screen was turned off");
            dirty = true;
            first = true;
            continue;
        }
        if first && !matches!(what, Paint::Nothing) {
            println!("glance: first picture sent to the 3.5-inch screen");
            first = false;
        }
        dirty = false;
        let wait = if app.press.is_some() || touched { HELD_MS } else { app.wake_ms().min(IDLE_MS) };
        std::thread::sleep(Duration::from_millis(wait.max(1) as u64));
    }
}
