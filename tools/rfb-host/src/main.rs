//! Runs the server's own rfb.rs on the Mac, with a made-up desktop, so that viewers written by
//! other people can be pointed at it. `rfb-host serve PORT RAWFILE` writes the picture it shows
//! to RAWFILE (u32 little end 0x00RRGGBB) and prints every message it gets; `rfb-host speed`
//! measures the encoders.

#[path = "../../../system/launchd/src/rfb.rs"]
mod rfb;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Instant;

use cipher::{Array, BlockCipherEncrypt, KeyInit};

const W: usize = 1000;
const H: usize = 700;

fn answer(pw: &[u8], c: &[u8; 16]) -> [u8; 16] {
    let mut k = [0u8; 8];
    for (k, p) in k.iter_mut().zip(pw) {
        *k = p.reverse_bits();
    }
    let d = des::Des::new_from_slice(&k).unwrap();
    let mut out = *c;
    for half in out.chunks_exact_mut(8) {
        let mut b = Array::try_from(&half[..]).unwrap();
        d.encrypt_block(&mut b);
        half.copy_from_slice(&b);
    }
    out
}

/// Flat areas, text-like strokes, a ramp, noise and a photo-like part: something for every branch.
fn picture(seed: u32) -> Vec<u32> {
    let mut r = seed | 1;
    let mut f = vec![0x2a3440u32; W * H];
    for y in 0..H {
        for x in 0..W {
            r ^= r << 13;
            r ^= r >> 17;
            r ^= r << 5;
            let (xu, yu) = (x as u32, y as u32);
            f[y * W + x] = match (x / 200, y / 175) {
                (0, 0) => 0xff_ffff,
                (1, 0) => if (x * 7 + y * 3) % 11 < 3 { 0x10_1010 } else { 0xf6_f6f6 },
                (2, 0) => [0xe0_2020, 0x20_e020, 0x20_20e0][x / 9 % 3],
                (3, 0) => 0x01_0101 * (xu * 255 / W as u32),
                (4, 0) => [1u32, 0x1234, 0xff00ff, 0x808080, 0xabcdef, 7, 0x00ff80][(r % 7) as usize],
                (0, 1) => r & 0xff_ffff,
                (1, 1) => if x == 300 { 0xff0000 } else { 0x00_80ff },
                (2, 1) | (3, 1) | (2, 2) | (3, 2) => {
                    let g = |a: u32, s: u32| ((((a as f32) / (s as f32)).sin() * 100.0) as i32 + 128 + (r % 9) as i32).clamp(0, 255) as u32;
                    g(xu + yu, 40) << 16 | g(xu * 2 + 50, 70) << 8 | g(yu, 30)
                }
                (4, 1) => (xu % 200) << 8 | (yu % 175),
                _ => 0x2a3440,
            };
        }
    }
    f
}

fn serve(port: u16, file: &str) {
    let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
    println!("listening");
    for (n, s) in l.incoming().enumerate() {
        let mut s = s.unwrap();
        let frame = picture(77 + n as u32);
        let raw: Vec<u8> = frame.iter().flat_map(|p| p.to_le_bytes()).collect();
        std::fs::write(file, raw).unwrap();
        let challenge: [u8; 16] = core::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(n as u8));
        let ok = rfb::login(&mut s, None, &challenge, |c, a| answer(b"bramble1", c) == *a);
        println!("{n} login {ok:?}");
        if !matches!(ok, Ok(true)) {
            continue;
        }
        if rfb::init(&mut s, W as u32, H as u32, "Rfb Host").is_err() {
            continue;
        }
        let (mut reader, mut enc, mut buf) = (rfb::Reader::default(), rfb::Encoder::new(), [0u8; 4096]);
        let mut first = true;
        'one: loop {
            let got = match s.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(got) => got,
            };
            reader.feed(&buf[..got]);
            loop {
                match reader.next() {
                    Ok(None) => break,
                    Err(e) => {
                        println!("{n} closed: {e}");
                        break 'one;
                    }
                    Ok(Some(rfb::Msg::Format(f))) => {
                        println!("{n} {f:?}");
                        enc.format(f);
                    }
                    Ok(Some(rfb::Msg::Encodings(e))) => {
                        enc.encodings(&e);
                        println!("{n} encodings {e:?} -> {}", enc.name());
                    }
                    Ok(Some(rfb::Msg::Update { whole, area: (x, y, w, h) })) => {
                        if !whole && !first {
                            continue;
                        }
                        let (x, y) = (x.min(W as i32), y.min(H as i32));
                        let (w, h) = (w.min(W as i32 - x), h.min(H as i32 - y));
                        let mut out = Vec::new();
                        let pointer = (first && enc.cursor).then(|| rfb::Pointer { w: 9, h: 3, hot: (4, 1), px: vec![0xffff_0000; 27] });
                        first = false;
                        let t = Instant::now();
                        // Cut the area into uneven parts: tiles that do not start on the screen's grid.
                        let (a, b) = (w * 37 / 100, h * 53 / 100);
                        enc.update(&frame, W, &[(x, y, a, b), (x + a, y, w - a, b), (x, y + b, w, h - b)], pointer.as_ref(), &mut out);
                        println!("{n} picture {w}x{h} {} {} bytes {:.1} ms", enc.name(), out.len(), t.elapsed().as_secs_f64() * 1e3);
                        if s.write_all(&out).is_err() {
                            break 'one;
                        }
                    }
                    Ok(Some(rfb::Msg::Cut(t))) => {
                        println!("{n} cut {:?}", String::from_utf8_lossy(&t));
                        let mut out = Vec::new();
                        rfb::cut(b"from the server", &mut out);
                        let _ = s.write_all(&out);
                    }
                    Ok(Some(m)) => println!("{n} {m:?}"),
                }
            }
        }
        println!("{n} gone");
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("serve") => serve(a[2].parse().unwrap(), &a[3]),
        Some("speed") => {
            let f = picture(5);
            for e in [rfb::RAW, rfb::HEXTILE, rfb::ZRLE, rfb::TIGHT, -100] {
                let mut enc = rfb::Encoder::new();
                enc.encodings(&if e == -100 { vec![rfb::TIGHT, -26] } else { vec![e] });
                let mut out = Vec::new();
                let t = Instant::now();
                for _ in 0..10 {
                    out.clear();
                    enc.update(&f, W, &[(0, 0, W as i32, H as i32)], None, &mut out);
                }
                println!("{:8} {:8} bytes {:6.1} ms", if e == -100 { "Tight+J" } else { enc.name() }, out.len(), t.elapsed().as_secs_f64() * 100.0);
            }
        }
        _ => eprintln!("rfb-host serve PORT RAWFILE | speed"),
    }
}
