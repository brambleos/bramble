#![allow(dead_code)]

extern crate alloc;

#[path = "../../../src/gfx/bmp.rs"]
mod bmp;
#[path = "../../../src/gfx/gif.rs"]
mod gif;
#[path = "../../../src/gfx/image.rs"]
mod image;
#[path = "../../../src/gfx/inflate.rs"]
mod inflate;
#[path = "../../../src/gfx/jpeg.rs"]
mod jpeg;
#[path = "../../../src/gfx/png.rs"]
mod png;

mod smp {
    pub fn online() -> usize {
        1
    }

    pub fn parallel(n: usize, f: &(dyn Fn(usize) + Sync)) {
        (0..n).for_each(f);
    }
}

use std::panic::{self, AssertUnwindSafe};
use std::time::{Duration, Instant};
use std::{env, fs, process};

use image::{Image, decode, probe, resize, resize_fill, resize_fit};

#[inline(always)]
pub fn div255(x: u32) -> u32 {
    (x + 1 + (x >> 8)) >> 8
}

pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let m = |c: u8| div255(c as u32 * a as u32);
    (a as u32) << 24 | m(r) << 16 | m(g) << 8 | m(b)
}

fn read_ref(path: &str) -> Option<Image> {
    let d = fs::read(path).ok()?;
    if d.len() < 12 || &d[..4] != b"ARGB" {
        return None;
    }
    let w = u32::from_le_bytes(d[4..8].try_into().ok()?);
    let h = u32::from_le_bytes(d[8..12].try_into().ok()?);
    let px: Vec<u32> = d[12..].chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    (px.len() == w as usize * h as usize).then_some(Image { w, h, px })
}

fn write_ref(path: &str, img: &Image) {
    let mut d = Vec::with_capacity(12 + img.px.len() * 4);
    d.extend_from_slice(b"ARGB");
    d.extend_from_slice(&img.w.to_le_bytes());
    d.extend_from_slice(&img.h.to_le_bytes());
    for p in &img.px {
        d.extend_from_slice(&p.to_le_bytes());
    }
    let _ = fs::write(path, d);
}

struct Diff {
    mae: [f64; 4],
    max: u32,
    exact: bool,
}

fn diff(a: &Image, b: &Image) -> Option<Diff> {
    if a.w != b.w || a.h != b.h || a.px.len() != b.px.len() {
        return None;
    }
    let mut sum = [0u64; 4];
    let mut max = 0;
    for (&x, &y) in a.px.iter().zip(&b.px) {
        for (c, s) in sum.iter_mut().enumerate() {
            let sh = 24 - 8 * c;
            let d = ((x >> sh) & 255).abs_diff((y >> sh) & 255);
            *s += d as u64;
            max = max.max(d);
        }
    }
    let n = a.px.len().max(1) as f64;
    Some(Diff { mae: sum.map(|s| s as f64 / n), max, exact: a.px == b.px })
}

fn check(dir: &str) -> bool {
    let Ok(manifest) = fs::read_to_string(format!("{dir}/manifest.txt")) else {
        eprintln!("no manifest in {dir}");
        return false;
    };
    let (mut pass, mut fail) = (0, 0);
    for line in manifest.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 4 {
            continue;
        }
        let (kind, file, ww, wh) = (f[0], f[1], f[2].parse().unwrap_or(0), f[3].parse().unwrap_or(0));
        let refp = f.get(4).copied().unwrap_or("-");
        let tol: f64 = f.get(5).and_then(|t| t.parse().ok()).unwrap_or(0.0);
        let data = fs::read(format!("{dir}/{file}")).unwrap_or_default();
        let t = Instant::now();
        let res = decode(&data, ww, wh);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        let pr = probe(&data);
        let (ok, note) = match (kind, &res) {
            ("err", Err(e)) => (true, format!("error as expected: {e}")),
            ("err", Ok(_)) => (false, "decoded but expected an error".into()),
            (_, Err(e)) => (false, format!("decode failed: {e}")),
            (_, Ok(img)) => {
                let mut ok = true;
                let mut note = String::new();
                if let Some((_, pw, ph)) = pr {
                    let k = image::shift(pw, ph, ww, wh);
                    if (img.w, img.h) != (pw.div_ceil(1 << k), ph.div_ceil(1 << k)) {
                        ok = false;
                        note += &format!("size {}x{} vs probe {}x{} want {}x{}; ", img.w, img.h, pw, ph, ww, wh);
                    }
                } else {
                    ok = false;
                    note += "probe failed; ";
                }
                if kind == "ok" {
                    note += &format!("{}x{}", img.w, img.h);
                } else {
                    match read_ref(&format!("{dir}/{refp}")).and_then(|r| diff(img, &r)) {
                        None => {
                            ok = false;
                            note += "reference missing or size differs";
                        }
                        Some(d) => {
                            let worst = d.mae.iter().cloned().fold(0.0, f64::max);
                            if kind == "exact" {
                                ok &= d.exact;
                            } else {
                                ok &= worst <= tol;
                            }
                            note += &format!(
                                "{}x{} mae a/r/g/b {:.3}/{:.3}/{:.3}/{:.3} max {}",
                                img.w, img.h, d.mae[0], d.mae[1], d.mae[2], d.mae[3], d.max
                            );
                        }
                    }
                }
                (ok, note)
            }
        };
        if ok {
            pass += 1;
        } else {
            fail += 1;
        }
        println!("{} {:5} {:42} {:>5}x{:<5} {:8.2}ms  {}  [{}]", if ok { "ok  " } else { "FAIL" }, kind, file, ww, wh, ms, note, refp);
    }
    println!("check: {pass} passed, {fail} failed");
    fail == 0
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }
}

fn mutate(r: &mut Rng, src: &[u8]) -> Vec<u8> {
    let mut d = src.to_vec();
    for _ in 0..1 + r.below(6) {
        if d.is_empty() {
            break;
        }
        let at = if r.below(2) == 0 { r.below(d.len().min(128)) } else { r.below(d.len()) };
        match r.below(9) {
            0..=2 => d[at] ^= 1 << r.below(8),
            3 => d[at] = r.next() as u8,
            4 => d[at] = [0, 0xFF, 0x7F, 0x80][r.below(4)],
            5 => d.truncate(at),
            6 => {
                let n = r.below(64).min(d.len() - at);
                d.drain(at..at + n);
            }
            7 => {
                let n = r.below(64);
                let ins: Vec<u8> = (0..n).map(|_| r.next() as u8).collect();
                d.splice(at..at, ins);
            }
            _ => {
                let n = r.below(32).min(d.len() - at);
                let chunk = d[at..at + n].to_vec();
                let to = r.below(d.len());
                d.splice(to..to, chunk);
            }
        }
    }
    if d.len() >= 33 && d.starts_with(b"\x89PNG") {
        let c = crc32(&d[12..29]);
        d[29..33].copy_from_slice(&c.to_be_bytes());
    }
    d
}

fn crc32(d: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in d {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn fuzz(dir: &str, iters: usize, seed: u64) -> bool {
    let mut seeds = Vec::new();
    if let Ok(rd) = fs::read_dir(format!("{dir}/seeds")) {
        let mut names: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        names.sort();
        for p in names {
            if let Ok(d) = fs::read(&p) {
                seeds.push((p.file_name().unwrap_or_default().to_string_lossy().to_string(), d));
            }
        }
    }
    if seeds.is_empty() {
        eprintln!("no seeds in {dir}/seeds");
        return false;
    }
    panic::set_hook(Box::new(|_| {}));
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let (mut panics, mut slow, mut decoded, mut errors) = (0, 0, 0, 0);
    let mut worst = (Duration::ZERO, String::new());
    for i in 0..iters {
        let (name, src) = &seeds[i % seeds.len()];
        let d = mutate(&mut r, src);
        let (ww, wh) = match r.below(4) {
            0 => (0, 0),
            1 => (1, 1),
            2 => (r.below(64) as u32, r.below(64) as u32),
            _ => (r.below(2000) as u32, r.below(2000) as u32),
        };
        let t = Instant::now();
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            let _ = probe(&d);
            match decode(&d, ww, wh) {
                Ok(img) => {
                    let _ = resize_fit(&img, 37, 23);
                    true
                }
                Err(_) => false,
            }
        }));
        let el = t.elapsed();
        if el > worst.0 {
            worst = (el, name.clone());
        }
        if el > Duration::from_secs(2) {
            slow += 1;
            let _ = fs::write(format!("{dir}/slow-{i}.bin"), &d);
        }
        match res {
            Ok(true) => decoded += 1,
            Ok(false) => errors += 1,
            Err(e) => {
                panics += 1;
                let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                println!("PANIC iter {i} seed {name}: {msg}");
                let _ = fs::write(format!("{dir}/crash-{i}.bin"), &d);
            }
        }
    }
    let _ = panic::take_hook();
    println!(
        "fuzz: {iters} iterations over {} seeds: {decoded} decoded, {errors} rejected, {panics} panics, {slow} over 2 s, slowest {:.1} ms ({})",
        seeds.len(),
        worst.0.as_secs_f64() * 1e3,
        worst.1
    );
    panics == 0 && slow == 0
}

fn timing(dir: &str) {
    let Ok(list) = fs::read_to_string(format!("{dir}/timing.txt")) else {
        return;
    };
    for line in list.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 4 {
            continue;
        }
        let (file, ww, wh, reps): (&str, u32, u32, usize) = (f[0], f[1].parse().unwrap_or(0), f[2].parse().unwrap_or(0), f[3].parse().unwrap_or(3));
        let Ok(data) = fs::read(format!("{dir}/{file}")) else {
            continue;
        };
        let mut best = f64::MAX;
        let mut dims = (0, 0);
        for _ in 0..reps {
            let t = Instant::now();
            if let Ok(img) = decode(&data, ww, wh) {
                dims = (img.w, img.h);
            }
            best = best.min(t.elapsed().as_secs_f64() * 1e3);
        }
        println!("time {:36} want {:>4}x{:<4} -> {:>4}x{:<4} {:8.1} ms (best of {reps})", file, ww, wh, dims.0, dims.1, best);
        if f.get(4) == Some(&"fit") || f.get(4) == Some(&"fill") {
            let (tw, th) = (f.get(5).and_then(|v| v.parse().ok()).unwrap_or(1920), f.get(6).and_then(|v| v.parse().ok()).unwrap_or(1080));
            if let Ok(img) = decode(&data, tw, th) {
                let t = Instant::now();
                let out = if f[4] == "fit" { resize_fit(&img, tw, th) } else { resize_fill(&img, tw, th) };
                println!(
                    "time {:36} {} {}x{} -> {}x{}            {:8.1} ms",
                    file,
                    f[4],
                    img.w,
                    img.h,
                    out.w,
                    out.h,
                    t.elapsed().as_secs_f64() * 1e3
                );
            }
        }
    }
}

fn img(w: u32, h: u32, f: impl Fn(u32, u32) -> u32) -> Image {
    Image { w, h, px: (0..w * h).map(|i| f(i % w, i / w)).collect() }
}

fn area_ref(src: &Image, cx: f64, cy: f64, cw: f64, ch: f64, w: u32, h: u32) -> Image {
    let (sx, sy) = (cw / w as f64, ch / h as f64);
    img(w, h, |x, y| {
        let (x0, x1) = (cx + x as f64 * sx, cx + (x + 1) as f64 * sx);
        let (y0, y1) = (cy + y as f64 * sy, cy + (y + 1) as f64 * sy);
        let mut acc = [0f64; 4];
        let mut j = y0.floor() as u32;
        while (j as f64) < y1 {
            let wy = y1.min(j as f64 + 1.0) - y0.max(j as f64);
            let mut i = x0.floor() as u32;
            while (i as f64) < x1 {
                let wx = x1.min(i as f64 + 1.0) - x0.max(i as f64);
                let p = src.px[(j * src.w + i) as usize];
                for (c, a) in acc.iter_mut().enumerate() {
                    *a += ((p >> (24 - 8 * c)) & 255) as f64 * wx * wy;
                }
                i += 1;
            }
            j += 1;
        }
        let n = (x1 - x0) * (y1 - y0);
        acc.iter().enumerate().fold(0, |p, (c, &a)| p | ((a / n).round() as u32) << (24 - 8 * c))
    })
}

fn bilinear_ref(src: &Image, w: u32, h: u32) -> Image {
    let pos = |i: u32, s: u32, d: u32| {
        let p = ((i as f64 + 0.5) * s as f64 / d as f64 - 0.5).max(0.0);
        let j = (p.floor() as u32).min(s - 1);
        (j, (j + 1).min(s - 1), if j + 1 >= s { 0.0 } else { p - j as f64 })
    };
    img(w, h, |x, y| {
        let (x0, x1, fx) = pos(x, src.w, w);
        let (y0, y1, fy) = pos(y, src.h, h);
        let at = |i: u32, j: u32, c: usize| ((src.px[(j * src.w + i) as usize] >> (24 - 8 * c)) & 255) as f64;
        (0..4).fold(0, |p, c| {
            let v = (at(x0, y0, c) * (1.0 - fx) + at(x1, y0, c) * fx) * (1.0 - fy) + (at(x0, y1, c) * (1.0 - fx) + at(x1, y1, c) * fx) * fy;
            p | (v.round() as u32) << (24 - 8 * c)
        })
    })
}

fn resize_tests() -> bool {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let random = |r: &mut Rng, w: u32, h: u32| {
        let px = (0..w * h)
            .map(|_| {
                let v = r.next();
                rgba(v as u8, (v >> 8) as u8, (v >> 16) as u8, if v >> 40 & 3 == 0 { (v >> 24) as u8 } else { 255 })
            })
            .collect();
        Image { w, h, px }
    };
    let mut ok = true;
    let mut report = |name: &str, pass: bool, note: String| {
        println!("{} resize {:40} {}", if pass { "ok  " } else { "FAIL" }, name, note);
        ok &= pass;
    };
    let flat = img(97, 61, |_, _| rgba(10, 200, 30, 180));
    for (w, h) in [(13, 7), (97, 61), (300, 50), (1, 1), (500, 400)] {
        let a = resize(&flat, w, h);
        report(&format!("flat {w}x{h}"), a.w == w && a.h == h && a.px.iter().all(|&p| p == flat.px[0]), String::new());
    }
    let src = random(&mut r, 64, 48);
    for (w, h) in [(32, 24), (16, 12), (21, 17), (63, 47), (5, 3), (40, 48), (64, 20)] {
        let a = resize(&src, w, h);
        let b = area_ref(&src, 0.0, 0.0, 64.0, 48.0, w, h);
        let d = diff(&a, &b);
        let pass = d.as_ref().is_some_and(|d| d.max <= 1);
        report(&format!("area 64x48 -> {w}x{h}"), pass, d.map(|d| format!("max err {}", d.max)).unwrap_or_default());
    }
    let small = random(&mut r, 9, 7);
    for (w, h) in [(18, 14), (40, 31), (9, 20), (100, 7)] {
        let a = resize(&small, w, h);
        let b = bilinear_ref(&small, w, h);
        let d = diff(&a, &b);
        let pass = d.as_ref().is_some_and(|d| d.max <= 1);
        report(&format!("bilinear 9x7 -> {w}x{h}"), pass, d.map(|d| format!("max err {}", d.max)).unwrap_or_default());
    }
    let pm = |i: &Image| i.px.iter().all(|&p| (p >> 16 & 255) <= p >> 24 && (p >> 8 & 255) <= p >> 24 && (p & 255) <= p >> 24);
    let a = resize(&src, 23, 71);
    report("premultiplied stays valid", pm(&a) && pm(&src), String::new());
    let wide = random(&mut r, 200, 100);
    let f = resize_fill(&wide, 50, 50);
    let b = area_ref(&wide, 50.0, 0.0, 100.0, 100.0, 50, 50);
    let d = diff(&f, &b);
    report("fill 200x100 -> 50x50 centre crop", d.as_ref().is_some_and(|d| d.max <= 1), d.map(|d| format!("max err {}", d.max)).unwrap_or_default());
    let tall = random(&mut r, 30, 90);
    let f = resize_fill(&tall, 60, 60);
    report("fill 30x90 -> 60x60 enlarges", f.w == 60 && f.h == 60, format!("{}x{}", f.w, f.h));
    let f = resize_fit(&wide, 80, 80);
    report("fit 200x100 in 80x80", (f.w, f.h) == (80, 40), format!("{}x{}", f.w, f.h));
    let f = resize_fit(&tall, 100, 100);
    report("fit 30x90 in 100x100 keeps 1:1", (f.w, f.h) == (30, 90) && f.px == tall.px, format!("{}x{}", f.w, f.h));
    let f = resize_fit(&tall, 100, 45);
    report("fit 30x90 in 100x45", (f.w, f.h) == (15, 45), format!("{}x{}", f.w, f.h));
    let bad = Image { w: 10, h: 10, px: vec![0; 3] };
    let f = resize_fit(&bad, 5, 5);
    report("malformed source gives blank", f.w == 5 && f.h == 5 && f.px.iter().all(|&p| p == 0), String::new());
    let big = resize(&flat, 100_000, 100_000);
    report("oversized request is clamped", big.w <= image::MAX_SIDE && (big.w as u64 * big.h as u64) <= image::MAX_PIXELS, format!("{}x{}", big.w, big.h));
    ok
}

fn main() {
    let a: Vec<String> = env::args().collect();
    let dir = a.get(2).map(|s| s.as_str()).unwrap_or("build/image-test");
    let ok = match a.get(1).map(|s| s.as_str()) {
        Some("check") => {
            let r = resize_tests();
            check(dir) && r
        }
        Some("fuzz") => fuzz(dir, a.get(3).and_then(|n| n.parse().ok()).unwrap_or(10_000), a.get(4).and_then(|n| n.parse().ok()).unwrap_or(1)),
        Some("time") => {
            timing(dir);
            true
        }
        Some("dump") if a.len() >= 6 => match fs::read(&a[2]).map_err(|_| "unreadable").and_then(|d| decode(&d, a[3].parse().unwrap_or(0), a[4].parse().unwrap_or(0))) {
            Ok(img) => {
                write_ref(&a[5], &img);
                println!("{}x{}", img.w, img.h);
                true
            }
            Err(e) => {
                println!("error: {e}");
                false
            }
        },
        _ => {
            eprintln!("usage: image-host check|fuzz|time DIR [ITERS SEED] | dump FILE W H OUT");
            false
        }
    };
    process::exit(if ok { 0 } else { 1 });
}
