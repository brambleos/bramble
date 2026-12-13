use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bramble_gui::sys::{syscall, syscall6};
use bramble_gui::window::{self, Event, Window};

const WIN_SURFACE: u64 = 1047;
const WIN_SWAP: u64 = 1048;
const WIN_TITLE: u64 = 1029;
const SYS_MUNMAP: u64 = 215;
const EINVAL: i64 = -22;
const EFAULT: i64 = -14;
const ENOMEM: i64 = -12;
const RED: u32 = 0xFFE0_1010;
const FRAMES: [u32; 2] = [0xFF20_50D0, 0xFF20_B050];
const MARKS: [u32; 4] = [0xFFFF_00FF, 0xFF00_FFFF, 0xFFFF_FF00, 0xFF00_FF00];
const MARK: i32 = 24;

fn open(title: &str, w: i32, h: i32) -> Window {
    let mut win = match Window::open(title, w, h) {
        Ok(w) => w,
        Err(e) => {
            println!("surftest: no window ({e})");
            std::process::exit(2);
        }
    };
    settle(&mut win);
    win
}

fn settle(win: &mut Window) -> bool {
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        if let Some(Event::Resize { .. }) = win.next(100) {
            while win.next(0).is_some() {}
            return true;
        }
    }
    false
}

fn closed(win: &mut Window) -> bool {
    while let Some(e) = win.next(0) {
        if e == Event::Close {
            return true;
        }
    }
    !win.open
}

#[derive(Clone, Copy)]
struct Raw {
    id: u32,
    base: u64,
    w: i32,
    h: i32,
    bytes: u64,
}

impl Raw {
    fn open(win: &Window) -> Raw {
        let (w, h) = (win.screen.w, win.screen.h);
        let base = syscall6(WIN_SURFACE, win.id as u64, w as u64, h as u64, w as u64, 0, 0);
        if base < 0 {
            println!("surftest: no shared surface ({base})");
            std::process::exit(3);
        }
        Raw { id: win.id, base: base as u64, w, h, bytes: ((w * h * 4) as u64).next_multiple_of(4096) }
    }

    fn buffer(&self, i: u64) -> &'static mut [u32] {
        unsafe { std::slice::from_raw_parts_mut((self.base + i * self.bytes) as *mut u32, (self.w * self.h) as usize) }
    }

    fn swap(&self, i: u64) -> i64 {
        syscall6(WIN_SWAP, self.id as u64, i, self.w as u64, self.h as u64, 0, 0)
    }
}

fn swap_or_exit(raw: &Raw, back: u64) -> u64 {
    let next = raw.swap(back);
    if next < 0 {
        println!("surftest: swap failed ({next})");
        std::process::exit(4);
    }
    next as u64
}

fn spin(us: u64) {
    let until = Instant::now() + Duration::from_micros(us);
    while Instant::now() < until {
        std::hint::spin_loop();
    }
}

fn bench(seconds: u64, copy: bool) {
    let mut win = open(if copy { "Bench (copied)" } else { "Bench (shared)" }, 480, 360);
    win.set_shared(!copy);
    let start = Instant::now();
    let mut frames = 0u32;
    while start.elapsed() < Duration::from_secs(seconds) && !closed(&mut win) {
        let (w, h) = (win.screen.w, win.screen.h);
        for y in 0..h {
            let c = 0xFF00_0000 | ((frames.wrapping_mul(3).wrapping_add(y as u32) & 0xFF) << 16) | ((frames & 0xFF) << 8) | 0x60;
            win.screen.px[(y * w) as usize..((y + 1) * w) as usize].fill(c);
        }
        win.present();
        frames += 1;
    }
    let secs = start.elapsed().as_secs_f32();
    println!("surftest: bench {frames} frames in {secs:.1} s, {:.1} fps, {}", frames as f32 / secs, if win.shared() { "shared" } else { "copied" });
}

fn tear(seconds: u64, single: bool) {
    let mut win = open(if single { "Tear (one buffer)" } else { "Tear" }, 320, 240);
    let raw = Raw::open(&win);
    let stop = Arc::new(AtomicBool::new(false));
    let titles = {
        let (stop, id) = (stop.clone(), win.id as u64);
        std::thread::spawn(move || {
            let mut redraws = 0u32;
            while !stop.load(Ordering::Relaxed) {
                let title: &[u8] = if redraws % 2 == 0 { b"Tear " } else { b"Tear" };
                syscall(WIN_TITLE, id, title.as_ptr() as u64, title.len() as u64, 0);
                redraws += 1;
                std::thread::sleep(Duration::from_millis(7));
            }
            redraws
        })
    };
    let swaps = single.then(|| {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                swap_or_exit(&raw, 0);
                std::thread::sleep(Duration::from_millis(10));
            }
        })
    });
    let start = Instant::now();
    let (mut back, mut frames) = (0u64, 0usize);
    while start.elapsed() < Duration::from_secs(seconds) && !closed(&mut win) {
        let buf = raw.buffer(back);
        buf.fill(RED);
        spin(20_000);
        buf.fill(FRAMES[frames % 2]);
        if !single {
            back = swap_or_exit(&raw, back);
        }
        frames += 1;
    }
    stop.store(true, Ordering::Relaxed);
    let redraws = titles.join().unwrap_or(0);
    if let Some(s) = swaps {
        let _ = s.join();
    }
    println!("surftest: tear {frames} frames, {redraws} redraws, {}", if single { "one buffer" } else { "two buffers" });
}

fn marks(win: &mut Window, tint: u32) {
    let (w, h) = (win.screen.w, win.screen.h);
    win.screen.px.fill(tint);
    for (i, &c) in MARKS.iter().enumerate() {
        let (x0, y0) = (if i % 2 == 0 { 0 } else { w - MARK }, if i < 2 { 0 } else { h - MARK });
        for y in y0.max(0)..(y0 + MARK).min(h) {
            win.screen.px[(y * w + x0.max(0)) as usize..(y * w + (x0 + MARK).min(w)) as usize].fill(c);
        }
    }
}

fn resize(cycles: u32, hold: u64) {
    let mut win = open("Resize", 360, 240);
    for cycle in 0..cycles {
        win.zoom();
        if !settle(&mut win) {
            println!("surftest: no resize event after zoom {cycle}");
            std::process::exit(5);
        }
        for f in 0..6u32 {
            marks(&mut win, 0xFF30_3030 + f * 0x0101_01);
            if f % 2 == 0 {
                win.present();
            } else {
                let (w, h) = (win.screen.w, win.screen.h);
                win.present_rect(MARK, MARK, w - 2 * MARK, h - 2 * MARK);
            }
        }
        println!("surftest: size {}x{} {}", win.screen.w, win.screen.h, if win.shared() { "shared" } else { "copied" });
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(hold) && !closed(&mut win) {
        win.next(100);
    }
}

fn crash() {
    let mut win = open("Crash", 320, 240);
    let raw = Raw::open(&win);
    let mut back = 0u64;
    for f in 0..4 {
        raw.buffer(back).fill(FRAMES[f % 2]);
        back = raw.swap(back) as u64;
    }
    let half = (raw.w * raw.h / 2) as usize;
    raw.buffer(back)[..half].fill(RED);
    closed(&mut win);
    println!("surftest: crashing mid-frame");
    unsafe { core::ptr::write_volatile(8 as *mut u32, 1) };
    println!("surftest: still alive");
}

fn misuse() {
    let mut win = open("Misuse", 200, 150);
    let id = win.id as u64;
    let (w, h) = (win.screen.w as u64, win.screen.h as u64);
    let mut bad = 0;
    let mut check = |what: &str, got: i64, want: &dyn Fn(i64) -> bool| {
        let ok = want(got);
        println!("surftest: misuse {what} -> {got} {}", if ok { "ok" } else { "BAD" });
        bad += usize::from(!ok);
    };
    check("swap before a surface", syscall6(WIN_SWAP, id, 0, w, h, 0, 0), &|r| r == EINVAL);
    check("zero width", syscall6(WIN_SURFACE, id, 0, h, 0, 0, 0), &|r| r == EINVAL);
    check("too wide", syscall6(WIN_SURFACE, id, 9000, h, 9000, 0, 0), &|r| r == EINVAL);
    check("stride below width", syscall6(WIN_SURFACE, id, w, h, w - 1, 0, 0), &|r| r == EINVAL);
    check("more than the memory limit", syscall6(WIN_SURFACE, id, 8192, 8192, 8192, 0, 0), &|r| r == ENOMEM);
    check("someone else's window", syscall6(WIN_SURFACE, id + 1000, w, h, w, 0, 0), &|r| r == EINVAL);
    let base = syscall6(WIN_SURFACE, id, w, h, w, 0, 0);
    check("a good surface", base, &|r| r > 0);
    let bytes = (w * h * 4).next_multiple_of(4096);
    check("buffer index 2", syscall6(WIN_SWAP, id, 2, w, h, 0, 0), &|r| r == EINVAL);
    check("wider than the surface", syscall6(WIN_SWAP, id, 0, w + 1, h, 0, 0), &|r| r == EINVAL);
    check("rectangle at a bad address", syscall6(WIN_SWAP, id, 0, w, h, 16, 0), &|r| r == EFAULT);
    let far = [100_000u32, 100_000, 50, 50];
    check("rectangle outside the window", syscall6(WIN_SWAP, id, 0, w, h, far.as_ptr() as u64, 0), &|r| r == 1);
    check("a smaller picture", syscall6(WIN_SWAP, id, 1, w / 2, h / 2, 0, 0), &|r| r == 0);
    check("unmapped, then swapped", syscall(SYS_MUNMAP, base as u64, bytes * 2, 0, 0) + syscall6(WIN_SWAP, id, 0, w, h, 0, 0), &|r| r == 1);
    let raw = Raw::open(&win);
    raw.buffer(0).fill(FRAMES[1]);
    check("a new surface after unmapping", raw.swap(0), &|r| r == 1);
    check("legacy present after sharing", syscall6(1026, id, raw.buffer(0).as_ptr() as u64, w, h, w, 0), &|r| r == 0);
    check("swap after a legacy present", raw.swap(1), &|r| r == 0);
    closed(&mut win);
    println!("surftest: misuse {}", if bad == 0 { "all ok" } else { "FAILED" });
}

fn many(count: usize, seconds: u64) {
    let mut wins: Vec<Window> = (0..count).map(|i| open(&format!("Window {}", i + 1), 160 + 20 * i as i32, 120 + 10 * i as i32)).collect();
    let start = Instant::now();
    let mut frames = 0u32;
    while start.elapsed() < Duration::from_secs(seconds) {
        while let window::Wake::Event(id, e) = window::wait(0, &[]) {
            if let Some(win) = wins.iter_mut().find(|w| w.id == id) {
                win.apply(&e);
            }
        }
        for (i, win) in wins.iter_mut().enumerate() {
            let (w, h) = (win.screen.w, win.screen.h);
            let tint = 0xFF00_0000 | ((40 + 25 * i as u32) << 8) | 0x80;
            win.screen.px.fill(tint);
            let bar = (frames as i32 * 3) % h.max(1);
            win.screen.px[(bar * w) as usize..((bar + 1).min(h) * w) as usize].fill(0xFFFF_FFFF);
            if frames % 2 == 0 {
                win.present();
            } else {
                win.present_rect(0, 0, w, h / 2);
            }
        }
        frames += 1;
    }
    let shared = wins.iter().filter(|w| w.shared()).count();
    println!("surftest: many {count} windows, {frames} rounds, {shared} shared");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize, d: u64| args.get(i).and_then(|v| v.parse().ok()).unwrap_or(d);
    let flag = |f: &str| args.iter().any(|a| a == f);
    match args.first().map(String::as_str) {
        Some("bench") => bench(num(1, 8), flag("--copy")),
        Some("tear") => tear(num(1, 6), flag("--single")),
        Some("resize") => resize(num(1, 5) as u32, num(2, 4)),
        Some("crash") => crash(),
        Some("misuse") => misuse(),
        Some("many") => many(num(1, 8).min(8) as usize, num(2, 6)),
        _ => println!("usage: surftest bench|tear|resize|crash|misuse|many"),
    }
}
