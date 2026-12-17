//! Prints the cost of the desktop's pixel loops on this machine.
//!
//! `cargo run --release --bin drawbench` runs the host (ARM) build. For the
//! Wyse numbers run the goldmont-plus build: `cargo run --release --bin
//! drawbench --target x86_64-apple-darwin` (under Rosetta; read the ratios
//! between rows, not the absolute nanoseconds). `--only blit` filters.

use std::hint::black_box;

use bramble_draw::{Rect, Surface, rgba};
use drawbench_host::*;

const PX_SCREEN: u64 = (SCREEN_W as u64) * (SCREEN_H as u64);
const PX_WIN: u64 = (WIN_W as u64) * (WIN_H as u64);
const REPS: u32 = 25;

struct Row {
    name: String,
    pixels: u64,
    us: f64,
    threads: usize,
}

impl Row {
    fn ns_px(&self) -> f64 {
        self.us * 1e3 / self.pixels as f64
    }
}

/// Measure one pass of `f`, `reps` times, and report the shortest: the host has
/// scheduler noise, and the floor is the code.
fn time(reps: u32, mut f: impl FnMut()) -> f64 {
    f();
    let mut best = u128::MAX;
    for _ in 0..reps {
        let t = std::time::Instant::now();
        f();
        let d = t.elapsed().as_nanos();
        if d < best {
            best = d;
        }
    }
    best as f64 / 1e3
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let only = args.iter().position(|a| a == "--only").map(|i| args[i + 1].clone());
    let cores = std::thread::available_parallelism().map(|v| v.get()).unwrap_or(1);
    let f = Frame::new();
    let screen = f.screen;
    let mut rows: Vec<Row> = Vec::new();
    let mut add = |name: &str, pixels: u64, threads: usize, us: f64| rows.push(Row { name: name.into(), pixels, us, threads });

    let mut dst = Surface::new(SCREEN_W, SCREEN_H, 0);
    let opaque = flat(SCREEN_W, SCREEN_H, 0xFF7A_6B5C);
    let half = flat(SCREEN_W, SCREEN_H, rgba(20, 24, 30, 128));

    // The surface operations, a screen each, on one core.
    add("fill", PX_SCREEN, 1, time(REPS, || op_fill(&mut dst, screen, 0xFF22_3344)));
    add("copy_from", PX_SCREEN, 1, time(REPS, || op_copy_from(&mut dst, &f.wall, screen)));
    add("blit opaque src", PX_SCREEN, 1, time(REPS, || op_blit(&mut dst, &opaque, 0, 0, screen)));
    add("blit half alpha", PX_SCREEN, 1, time(REPS, || op_blit(&mut dst, &half, 0, 0, screen)));
    add("blit window", PX_WIN, 1, time(REPS, || op_blit(&mut dst, &f.window, f.win.x, f.win.y, screen)));
    add("  blit window, pixel loop", PX_WIN, 1, time(REPS, || { f.blit_loop(&mut dst); black_box(&dst); }));
    add("blend_fill veil160", PX_SCREEN, 1, time(REPS, || op_blend_fill(&mut dst, screen, f.veil)));
    add("  blend_fill, pixel loop", PX_SCREEN, 1, time(REPS, || { f.fill_loop(&mut dst); black_box(&dst); }));
    add("blend_fill black128", PX_SCREEN, 1, time(REPS, || op_blend_fill(&mut dst, screen, rgba(0, 0, 0, 128))));
    add("mask text", (760 * 22) as u64, 1, time(400, || op_mask(&mut dst, &f.text, 0xFF3C_434C, 12, 8, f.bar)));
    add("  mask text, pixel loop", (760 * 22) as u64, 1, time(400, || { f.mask_loop(&mut dst); black_box(&dst); }));
    add("rounded panel", (480 * 320) as u64, 1, time(200, || op_rounded(&mut dst, Rect::new(100, 100, 480, 320), 19.0, 0xFF2A_2E36, screen)));

    // The window server's own loops, one 1280x720 window.
    add("shadow band", f.shadow_band_px(), 1, time(REPS, || { f.shadow.draw(&mut dst, f.win, screen, RI as i32, false); black_box(&dst); }));
    add("  shadow band, pixel loop", f.shadow_band_px(), 1, time(REPS, || { f.shadow.draw_loop(&mut dst, f.win, screen, RI as i32, false); black_box(&dst); }));
    add("corners opaque", PX_WIN, 1, time(REPS, || { f.corners.blit(&mut dst, &f.window, f.win, screen, true); black_box(&dst); }));
    add("corners semi", PX_WIN, 1, time(REPS, || { f.corners.blit(&mut dst, &f.window, f.win, screen, false); black_box(&dst); }));

    // The Launchpad frost: shrink, box blur at quarter scale, grow back. The
    // blur is the window server's own veil.rs, compiled in.
    let mut small = veil::shrink(&f.back);
    add("frost shrink", PX_SCREEN, 1, time(10, || small = veil::shrink(&f.back)));
    let blur_clone = small.px.clone();
    for t in [1usize, 4] {
        let px = blur_clone.clone();
        add(&format!("frost blur {t}t"), (small.w * small.h) as u64, t, time(10, || {
            let mut s = veil::Small { w: small.w, h: small.h, px: px.clone() };
            veil::blur_on(&mut s, veil::RADIUS, veil::PASSES, t);
            black_box(&s);
        }));
    }
    let mut grown = vec![0u32; (SCREEN_W * SCREEN_H) as usize];
    add("frost grow 1t", PX_SCREEN, 1, time(10, || veil::grow_rows(&small, SCREEN_W, SCREEN_H, veil::DARK, &mut grown, 0, SCREEN_H)));
    add("frost grow 4t", PX_SCREEN, 4, time(10, || frost_grow(&small, grown.as_mut_ptr(), SCREEN_W, SCREEN_H, 4)));

    // The Launchpad's opening frame: the still desktop fading into the blurred
    // one, and the grid of icons zooming over it.
    let grid = {
        let mut g = Surface::new(SCREEN_W, SCREEN_H, 0);
        for i in 0..35 {
            let (x, y) = (190 + (i % 7) * 230, 160 + (i / 7) * 160);
            op_rounded(&mut g, Rect::new(x, y, 76, 76), 17.0, 0xFF30_80E0, screen);
            op_rounded(&mut g, Rect::new(x - 10, y + 88, 96, 14), 4.0, rgba(255, 255, 255, 192), screen);
        }
        g
    };
    let spans = veil::spans(&grid);
    let (zw, zh) = (SCREEN_W as f32 * 1.05, SCREEN_H as f32 * 1.05);
    let (zl, zt) = ((SCREEN_W as f32 - zw) / 2.0, (SCREEN_H as f32 - zh) / 2.0);
    add("launchpad fade", PX_SCREEN, 1, time(REPS, || veil::mix_into(&mut dst, &f.wall, &f.back, 120, screen)));
    add("launchpad zoom", PX_SCREEN, 1, time(REPS, || veil::zoom_into(&mut dst, &grid, &spans, (zl, zt, zl + zw, zt + zh), 128, screen)));

    // The kernel's flush of the dirty rows into the firmware framebuffer.
    let mut fb = vec![0u32; (SCREEN_W * SCREEN_H) as usize];
    let rects = [(0, 0, SCREEN_W, SCREEN_H)];
    add("flush copy", PX_SCREEN, 1, time(REPS, || server::flush_rows(&mut fb, SCREEN_W as usize, &dst.px, SCREEN_W as usize, &rects, false)));
    add("flush swap", PX_SCREEN, 1, time(REPS, || server::flush_rows(&mut fb, SCREEN_W as usize, &dst.px, SCREEN_W as usize, &rects, true)));
    add("flush copy 4t", PX_SCREEN, 4, time(REPS, || server::flush_rows_on(&mut fb, SCREEN_W as usize, &dst.px, SCREEN_W as usize, &rects, false, 4)));
    add("flush swap 4t", PX_SCREEN, 4, time(REPS, || server::flush_rows_on(&mut fb, SCREEN_W as usize, &dst.px, SCREEN_W as usize, &rects, true, 4)));

    // A whole frame, as draw_base splits it over the online pool.
    for t in [1, 2, 4] {
        let mut g = Frame::new();
        let us = time(20, move || g.compose(t));
        add(&format!("frame compose {t}t"), PX_SCREEN, t, us);
    }

    println!(
        "drawbench: {} cores, screen {}x{}, window {}x{}, radius {} px",
        cores, SCREEN_W, SCREEN_H, WIN_W, WIN_H, RI as i32
    );
    println!("{:<26} {:>12} {:>10} {:>6} {:>4}", "loop", "ns/px", "us", "Mpx", "core");
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by(|a, b| rows[*b].ns_px().total_cmp(&rows[*a].ns_px()));
    for i in order {
        let r = &rows[i];
        if let Some(p) = &only && !r.name.contains(p.as_str()) {
            continue;
        }
        println!(
            "{:<26} {:>12.3} {:>10.1} {:>6.2} {:>4}",
            r.name,
            r.ns_px(),
            r.us,
            r.pixels as f64 / 1e6,
            r.threads
        );
    }

    // What one ordinary frame costs, from the parts measured above.
    let rate = |n: &str| rows.iter().find(|r| r.name == n).map(|r| r.ns_px()).unwrap();
    let model = [
        ("copy_from wallpaper", rate("copy_from"), PX_SCREEN),
        ("shadow band", rate("shadow band"), f.shadow_band_px()),
        ("blit window", rate("blit window"), PX_WIN),
        ("blend_fill menu bar", rate("blend_fill veil160"), (SCREEN_W * 37) as u64),
        ("mask menu text", rate("mask text"), (760 * 22 * 12) as u64),
        ("flush copy", rate("flush copy"), PX_SCREEN),
    ];
    let total: f64 = model.iter().map(|(_, r, p)| r * *p as f64).sum();
    println!("\none ordinary frame, one core (wallpaper, one window, menu bar, text, flush)");
    for (n, r, p) in model.iter().rev() {
        println!(
            "  {:<22} {:>7.3} ns/px {:>7.2} Mpx {:>8.0} us {:>6.1}%",
            n,
            r,
            *p as f64 / 1e6,
            r * *p as f64 / 1e3,
            r * *p as f64 / total * 100.0
        );
    }
    println!("  {:<22} {:>32.0} us", "total", total / 1e3);
}

/// The grow step of `launchpad.rs:786`, split over `threads` as it is there.
fn frost_grow(s: &veil::Small, out: *mut u32, w: i32, h: i32, threads: usize) {
    let bands = threads.max(1) * 2;
    let rows = (h + bands as i32 - 1) / bands as i32;
    let out = SendPtr::new(out as *const u32);
    pool::parallel(bands, &(move |i: usize| {
        let (y0, y1) = ((i as i32 * rows).min(h), ((i as i32 + 1) * rows).min(h));
        if y0 < y1 {
            let rows = unsafe { std::slice::from_raw_parts_mut((out.get() as *mut u32).add((y0 * w) as usize), ((y1 - y0) * w) as usize) };
            veil::grow_rows(s, w, h, veil::DARK, rows, y0, y1);
        }
    }));
}

fn flat(w: i32, h: i32, color: u32) -> Surface {
    let mut s = Surface::new(w, h, color);
    for p in s.px.iter_mut() {
        *p = color;
    }
    s
}
