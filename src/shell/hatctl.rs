use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::commands::{Ctx, Out};
use crate::hat::{self, TOUCH_DOWN, TOUCH_MOVE, TOUCH_UP, ili9486, xpt2046};
use crate::timer;

const USAGE: &str = "usage: ctl hat [status | on | off | test | touch [N] | detect | calibrate | speed MHZ | orientation 0-3 | colour rgb|bgr | invert on|off] | ctl hdmi [regs | status]\n";
const SLICE_ROWS: u16 = 4;
const SLICE_GAP_US: u64 = 1_000;
const RETRY_US: u64 = 5_000;
const POLL_US: u64 = 10_000;
const WAIT_US: u64 = 30_000_000;

fn say(ctx: &mut Ctx, out: &mut Out, text: &str) {
    ctx.emit(out, text.as_bytes());
}

fn paint(ctx: &mut Ctx, f: &dyn Fn(u16, u16) -> u32) -> Result<(), String> {
    let mut y = 0u16;
    let mut waited = 0u64;
    while y < ili9486::HEIGHT {
        if ctx.poll() {
            return Err(String::from("stopped"));
        }
        let r = ili9486::Rect { x: 0, y, w: ili9486::WIDTH, h: SLICE_ROWS.min(ili9486::HEIGHT - y) };
        let mut fetch = |dy: u16, line: &mut [u32]| {
            for (x, px) in line.iter_mut().enumerate() {
                *px = f(x as u16, y + dy);
            }
            true
        };
        match hat::push(r, &mut fetch) {
            Ok(n) => {
                y += n;
                ctx.sleep_until(timer::deadline_us(SLICE_GAP_US));
            }
            Err(crate::syscall::EAGAIN) => {
                waited += RETRY_US;
                if waited > WAIT_US {
                    return Err(String::from("the panel did not get ready"));
                }
                ctx.sleep_until(timer::deadline_us(RETRY_US));
            }
            Err(hat::ENODEV) => return Err(String::from("the 3.5-inch screen is off; turn it on with ctl hat on")),
            Err(_) => return Err(hat::status_text().lines().next().unwrap_or("").into()),
        }
    }
    Ok(())
}

fn bars(x: u16, y: u16) -> u32 {
    let c = ili9486::test_pixel(x, y) as u32;
    ((c & 0xF800) << 8) | ((c & 0x07E0) << 5) | ((c & 0x001F) << 3)
}

fn target(tx: u16, ty: u16) -> impl Fn(u16, u16) -> u32 {
    move |x, y| {
        let (dx, dy) = ((x as i32 - tx as i32).abs(), (y as i32 - ty as i32).abs());
        if (dx <= 1 && dy <= 14) || (dy <= 1 && dx <= 14) { 0x000000 } else { 0xFFFFFF }
    }
}

fn next_tap(ctx: &mut Ctx) -> Option<(u16, u16)> {
    let until = timer::deadline_us(WAIT_US);
    let mut got = None;
    while timer::now() < until && !ctx.poll() {
        match hat::raw_touch() {
            Ok(Some(p)) => got = Some(p),
            Ok(None) if got.is_some() => return got,
            Err(_) => return None,
            _ => {}
        }
        ctx.sleep_until(timer::deadline_us(POLL_US));
    }
    None
}

fn touches(ctx: &mut Ctx, out: &mut Out, count: usize) -> i32 {
    say(ctx, out, &format!("Touch the screen; printing the next {count} touches (Ctrl-C stops).\n"));
    let until = timer::deadline_us(WAIT_US);
    let mut seen = 0;
    while seen < count && timer::now() < until && !ctx.poll() {
        let v = hat::touch();
        if v < 0 && v != crate::syscall::EAGAIN {
            say(ctx, out, "The 3.5-inch screen is off; turn it on with ctl hat on.\n");
            return 1;
        }
        if v > 0 {
            let (kind, x, y) = (v >> 32, (v >> 16) & 0xFFFF, v & 0xFFFF);
            let (rx, ry) = hat::last_raw();
            let what = match kind {
                TOUCH_DOWN => "down",
                TOUCH_MOVE => "move",
                TOUCH_UP => "up",
                _ => "?",
            };
            say(ctx, out, &format!("{what} at {x} {y} (raw {rx} {ry})\n"));
            if kind == TOUCH_UP {
                seen += 1;
            }
        }
        ctx.sleep_until(timer::deadline_us(POLL_US));
    }
    if seen == 0 {
        say(ctx, out, "No touches seen.\n");
    }
    ctx.end(0)
}

fn calibrate(ctx: &mut Ctx, out: &mut Out) -> i32 {
    let (w, h, m) = (ili9486::WIDTH, ili9486::HEIGHT, xpt2046::MARGIN as u16);
    let points = [(m, m), (w - m, m), (m, h - m)];
    let names = ["top left", "top right", "bottom left"];
    let mut taps = [(0u16, 0u16); 3];
    for (i, &(tx, ty)) in points.iter().enumerate() {
        if let Err(e) = paint(ctx, &target(tx, ty)) {
            say(ctx, out, &format!("Calibration stopped: {e}.\n"));
            return 1;
        }
        say(ctx, out, &format!("Tap the cross at the {} of the 3.5-inch screen.\n", names[i]));
        let Some(p) = next_tap(ctx) else {
            say(ctx, out, "No tap seen; calibration not changed.\n");
            return 1;
        };
        say(ctx, out, &format!("Raw {} {}\n", p.0, p.1));
        taps[i] = p;
    }
    let Some(cal) = xpt2046::Cal::from_taps(taps, w as i32, h as i32) else {
        say(ctx, out, "Those taps do not make sense together; calibration not changed. Try again and tap the centre of each cross.\n");
        return 1;
    };
    let _ = paint(ctx, &|_, _| 0x000000);
    match hat::change(|s| s.cal = cal) {
        Ok(_) => {
            crate::println!("hat: touch calibrated: x {}..{}, y {}..{}, axes {}", cal.x0, cal.x1, cal.y0, cal.y1, if cal.swap { "swapped" } else { "straight" });
            say(ctx, out, &format!("Calibrated: x {}..{}, y {}..{}, axes {}. Saved.\n", cal.x0, cal.x1, cal.y0, cal.y1, if cal.swap { "swapped" } else { "straight" }));
            ctx.end(0)
        }
        Err(e) => {
            say(ctx, out, &format!("Calibrated but not saved: {e}\n"));
            1
        }
    }
}

fn changed(ctx: &mut Ctx, out: &mut Out, r: Result<hat::Settings, String>) -> i32 {
    match r {
        Ok(_) => {
            say(ctx, out, &hat::status_text());
            ctx.end(0)
        }
        Err(e) => {
            say(ctx, out, &format!("ctl: {e}\n"));
            1
        }
    }
}

pub fn ctl(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let words: Vec<&str> = a.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["hat"] | ["hat", "status"] => {
            say(ctx, out, &hat::status_text());
            ctx.end(0)
        }
        ["hat", _, ..] if ctx.user.uid != 0 => {
            say(ctx, out, "ctl: only root can use the 3.5-inch screen from the shell; try sudo ctl hat ...\n");
            1
        }
        ["hat", "on"] => {
            let r = hat::change(|s| s.on = true);
            if r.is_ok() {
                say(ctx, out, "Glance shows on it at the next start, or now with: launchctl kickstart system/com.bramble.glance-hat\n");
            }
            changed(ctx, out, r)
        }
        ["hat", "off"] => changed(ctx, out, hat::change(|s| s.on = false)),
        ["hat", "test"] => match paint(ctx, &bars) {
            Ok(()) => {
                crate::println!("hat: colour bars drawn");
                say(ctx, out, "Colour bars drawn: white, yellow, cyan, green, magenta, red, blue, black from left to right, a grey ramp along the bottom and a black square at the top left.\n");
                ctx.end(0)
            }
            Err(e) => {
                say(ctx, out, &format!("ctl: {e}\n"));
                1
            }
        },
        ["hat", "touch"] => touches(ctx, out, 5),
        ["hat", "touch", n] => match n.parse::<usize>() {
            Ok(n) if (1..=100).contains(&n) => touches(ctx, out, n),
            _ => {
                say(ctx, out, USAGE);
                1
            }
        },
        ["hat", "detect"] => match hat::detect() {
            Ok(line) => {
                say(ctx, out, &format!("{line}\n"));
                ctx.end(0)
            }
            Err(e) => {
                say(ctx, out, &format!("ctl: {e}\n"));
                1
            }
        },
        ["hat", "calibrate"] => calibrate(ctx, out),
        ["hat", "speed", v] => match v.parse::<u32>() {
            Ok(m) if (1..=64).contains(&m) => changed(ctx, out, hat::change(|s| s.mhz = m)),
            _ => {
                say(ctx, out, "ctl: the speed is in MHz, from 1 to 64\n");
                1
            }
        },
        ["hat", "orientation", v] => match v.parse::<u8>() {
            Ok(o) if o < 4 => changed(ctx, out, hat::change(|s| s.mode = (s.mode & !ili9486::MODE_ORIENT) | o)),
            _ => {
                say(ctx, out, USAGE);
                1
            }
        },
        ["hat", "colour", v @ ("rgb" | "bgr")] => {
            let bgr = *v == "bgr";
            changed(ctx, out, hat::change(|s| s.mode = if bgr { s.mode | ili9486::MODE_BGR } else { s.mode & !ili9486::MODE_BGR }))
        }
        ["hat", "invert", v @ ("on" | "off")] => {
            let inv = *v == "on";
            changed(ctx, out, hat::change(|s| s.mode = if inv { s.mode | ili9486::MODE_INVERT } else { s.mode & !ili9486::MODE_INVERT }))
        }
        #[cfg(feature = "pi5")]
        ["hdmi"] | ["hdmi", "regs"] => {
            say(ctx, out, &crate::sound::hdmi5::regs_text());
            ctx.end(0)
        }
        #[cfg(feature = "pi5")]
        ["hdmi", "status"] => {
            say(ctx, out, &crate::sound::hdmi5::status());
            ctx.end(0)
        }
        _ => {
            say(ctx, out, USAGE);
            1
        }
    }
}
