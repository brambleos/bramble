use std::time::{Duration, Instant};

use bramble_gui::image::{self, Format};

const SEEDS: [(&str, &[u8], Format); 5] = [
    ("seed.png", include_bytes!("seeds/seed.png"), Format::Png),
    ("seed.jpg", include_bytes!("seeds/seed.jpg"), Format::Jpeg),
    ("odd.jpg", include_bytes!("seeds/odd.jpg"), Format::Jpeg),
    ("seed.gif", include_bytes!("seeds/seed.gif"), Format::Gif),
    ("seed.bmp", include_bytes!("seeds/seed.bmp"), Format::Bmp),
];
const ROUNDS: usize = 4000;
const SLOW: Duration = Duration::from_secs(2);

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn mutate(seed: &[u8], r: &mut Rng) -> Vec<u8> {
    let mut d = seed.to_vec();
    for _ in 0..1 + r.below(8) {
        match r.below(6) {
            0 => {
                let at = r.below(d.len());
                d[at] = r.next() as u8;
            }
            1 => {
                let at = r.below(d.len());
                d[at] ^= 1 << r.below(8);
            }
            2 => d.truncate(r.below(d.len())),
            3 => {
                let at = r.below(d.len());
                let n = r.below(16);
                d.splice(at..at, (0..n).map(|_| r.next() as u8));
            }
            4 => {
                let at = r.below(d.len());
                d[at] = [0x00, 0xFF, 0x7F, 0x80][r.below(4)];
            }
            _ => {
                if d.len() > 2 {
                    let at = r.below(d.len() - 1);
                    let n = r.below(d.len() - at).min(64);
                    d.drain(at..at + n);
                }
            }
        }
        if d.is_empty() {
            break;
        }
    }
    d
}

fn decode_all(d: &[u8]) {
    let _ = image::probe(d);
    let _ = image::decode(d, 0, 0);
    if let Ok(img) = image::decode(d, 13, 9) {
        assert_eq!(img.px.len(), img.w as usize * img.h as usize);
        let _ = image::resize_fit(&img, 7, 5);
        let _ = image::resize_fill(&img, 5, 7);
    }
}

#[test]
fn seeds_decode() {
    for (name, data, format) in SEEDS {
        let (f, w, h) = image::probe(data).unwrap_or_else(|| panic!("{name} was not recognised"));
        assert_eq!(f, format, "{name}");
        let img = image::decode(data, 0, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((img.w, img.h), (w, h), "{name}");
        assert_eq!(img.px.len(), (w * h) as usize, "{name}");
    }
}

#[test]
fn damaged_pictures_fail_cleanly() {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let rounds = std::env::var("FUZZ_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(ROUNDS);
    for (name, data, _) in SEEDS {
        for round in 0..rounds {
            let d = mutate(data, &mut r);
            let started = Instant::now();
            decode_all(&d);
            assert!(started.elapsed() < SLOW, "{name} round {round} took {:?}", started.elapsed());
        }
    }
}

#[test]
fn headers_claiming_huge_sizes_fail_cleanly() {
    let mut bmp = include_bytes!("seeds/seed.bmp").to_vec();
    bmp[18..22].copy_from_slice(&30000u32.to_le_bytes());
    bmp[22..26].copy_from_slice(&30000u32.to_le_bytes());
    assert!(image::decode(&bmp, 0, 0).is_err());
    let mut png = include_bytes!("seeds/seed.png").to_vec();
    png[16..20].copy_from_slice(&60000u32.to_be_bytes());
    png[20..24].copy_from_slice(&60000u32.to_be_bytes());
    assert!(image::decode(&png, 0, 0).is_err());
}

fn with_preview(small: &[u8], orient: u16) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II*\0");
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&(orient as u32).to_le_bytes());
    tiff.extend_from_slice(&26u32.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    for (tag, v) in [(0x0201u16, 56u32), (0x0202, small.len() as u32)] {
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&v.to_le_bytes());
    }
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.extend_from_slice(small);
    let mut file = vec![0xFF, 0xD8, 0xFF, 0xE1];
    file.extend_from_slice(&((tiff.len() + 8) as u16).to_be_bytes());
    file.extend_from_slice(b"Exif\0\0");
    file.extend_from_slice(&tiff);
    file.extend_from_slice(&small[2..]);
    file
}

#[test]
fn exif_preview_is_found() {
    let small = include_bytes!("seeds/odd.jpg");
    for orient in [1, 3, 6, 8] {
        let file = with_preview(small, orient);
        let got = image::preview(&file, 1, 1).expect("the embedded preview");
        let want = image::decode(&file, 0, 0).expect("the picture");
        assert_eq!((got.w, got.h, &got.px), (want.w, want.h, &want.px), "orientation {orient}");
        assert!(image::preview(&file, 4096, 4096).is_none());
        assert!(image::preview(&file[..40], 1, 1).is_none());
    }
    assert!(image::preview(small, 1, 1).is_none());
}
