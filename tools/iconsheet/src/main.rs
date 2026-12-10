use bramble_draw::fileicons::{FileKind, file_icon, kind_for, kind_icon};
use bramble_draw::{Face, Surface, font, rgb};
use std::io::Write;

static UI_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/ui-regular.ttf");
static UI_BOLD: &[u8] = include_bytes!("../../../assets/fonts/ui-bold.ttf");
static MONO_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/mono-regular.ttf");
static MONO_BOLD: &[u8] = include_bytes!("../../../assets/fonts/mono-bold.ttf");

const SAMPLES: [&str; 30] = [
    "paper.pdf", "notes.txt", "letter.rtf", "README.md", "main.rs", "build.sh", "index.html", "data.json", "app.db", "sheet.csv",
    "deck.pptx", "essay.docx", "photo.png", "logo.svg", "song.mp3", "clip.mp4", "files.zip", "disk.iso", "tool.deb", "Notes.app",
    "kernel.elf", "font.ttf", "system.log", "Cargo.toml", "id.pem", "dates.ics", "me.vcf", "mail.eml", "plot.gcx", "blob.dat",
];

fn crc(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn png(path: &str, s: &Surface) {
    let mut raw = Vec::new();
    for y in 0..s.h {
        raw.push(0u8);
        for x in 0..s.w {
            let p = s.px[(y * s.w + x) as usize];
            raw.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
    }
    let mut z = vec![0x78, 0x01];
    for (i, chunk) in raw.chunks(65535).enumerate() {
        let last = (i + 1) * 65535 >= raw.len();
        z.push(last as u8);
        let n = chunk.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(chunk);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &v in &raw {
        a = (a + v as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&(b << 16 | a).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10];
    let mut chunk = |tag: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = tag.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(s.w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(s.h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    std::fs::File::create(path).unwrap().write_all(&out).unwrap();
    let _ = std::process::Command::new("sips").args(["-s", "format", "png", path, "--out", path]).output();
}

fn sheet(bg: u32, fg: u32, sub: u32, path: &str, sizes: &[i32], zoom: i32) {
    let cols = 5;
    let pad = 14;
    let cw: i32 = sizes.iter().map(|s| s * zoom + pad).sum::<i32>() + pad;
    let ch = sizes.iter().map(|s| s * zoom).max().unwrap() + 44;
    let rows = (FileKind::ALL.len() as i32 + cols - 1) / cols;
    let mut s = Surface::new(cw * cols, ch * rows + 10, bg);
    let clip = s.bounds();
    for (i, k) in FileKind::ALL.iter().enumerate() {
        let (cx, cy) = ((i as i32 % cols) * cw, (i as i32 / cols) * ch + 10);
        let name = format!("{k:?}");
        font::draw(&mut s, (cx + pad) as f32, cy + 16, Face::Bold, 14.0, &name, fg, clip);
        let tw = font::measure(Face::Bold, 14.0, &name);
        font::draw(&mut s, (cx + pad + tw + 8) as f32, cy + 16, Face::Regular, 12.0, SAMPLES[i], sub, clip);
        let mut x = cx + pad;
        let base = cy + 26 + sizes.iter().map(|s| s * zoom).max().unwrap();
        for &sz in sizes {
            let icon = if sz >= 40 { file_icon(sz, SAMPLES[i]) } else { kind_icon(sz, *k, None) };
            let icon = if zoom > 1 { blow(&icon, zoom) } else { icon };
            s.blit(&icon, x, base - icon.h, clip);
            x += sz * zoom + pad;
        }
    }
    png(path, &s);
}

fn blow(src: &Surface, z: i32) -> Surface {
    let mut out = Surface::new(src.w * z, src.h * z, 0);
    for y in 0..out.h {
        for x in 0..out.w {
            out.px[(y * out.w + x) as usize] = src.px[((y / z) * src.w + x / z) as usize];
        }
    }
    out
}

fn main() {
    font::install(&[UI_REGULAR, UI_BOLD, MONO_REGULAR, MONO_BOLD]);
    for (i, k) in FileKind::ALL.iter().enumerate() {
        assert_eq!(kind_for(SAMPLES[i]), *k, "{}", SAMPLES[i]);
    }
    for (n, k) in [
        (".bashrc", FileKind::Config), ("nanorc", FileKind::Config), (".gitconfig", FileKind::Config), ("Makefile", FileKind::Generic),
        (".DS_Store", FileKind::Generic), ("ARCHIVE.TAR.GZ", FileKind::Archive), ("Photo.JPEG", FileKind::Image), ("a/b.c/readme", FileKind::Generic),
        ("x.", FileKind::Generic), ("x.Cab", FileKind::Archive), ("x.warc", FileKind::Archive), ("x.lha", FileKind::Archive),
    ] {
        assert_eq!(kind_for(n), k, "{n}");
    }
    let dir = std::env::args().nth(1).unwrap_or_else(|| "out".into());
    let sizes = [128, 64, 32, 16];
    sheet(rgb(255, 255, 255), rgb(30, 30, 34), rgb(130, 130, 138), &format!("{dir}/fileicons-light.png"), &sizes, 1);
    sheet(rgb(30, 30, 32), rgb(236, 236, 240), rgb(150, 150, 158), &format!("{dir}/fileicons-dark.png"), &sizes, 1);
    sheet(rgb(255, 255, 255), rgb(30, 30, 34), rgb(130, 130, 138), &format!("{dir}/zoom-small-light.png"), &[32, 16], 4);
    sheet(rgb(30, 30, 32), rgb(236, 236, 240), rgb(150, 150, 158), &format!("{dir}/zoom-small-dark.png"), &[32, 16], 4);
    sheet(rgb(255, 255, 255), rgb(30, 30, 34), rgb(130, 130, 138), &format!("{dir}/zoom-files-light.png"), &[64, 36, 18], 3);
    let mut big = Surface::new(6 * 270, 5 * 270, rgb(255, 255, 255));
    let clip = big.bounds();
    for (i, n) in SAMPLES.iter().enumerate() {
        let icon = file_icon(256, n);
        big.blit(&icon, (i as i32 % 6) * 270 + 7, (i as i32 / 6) * 270 + 7, clip);
    }
    png(&format!("{dir}/big-256.png"), &big);
    for part in 0..3 {
        let mut z = Surface::new(5 * 272, 2 * 272, rgb(255, 255, 255));
        let clip = z.bounds();
        for j in 0..10 {
            let i = part * 10 + j;
            let icon = blow(&file_icon(128, SAMPLES[i]), 2);
            z.blit(&icon, (j as i32 % 5) * 272 + 8, (j as i32 / 5) * 272 + 8, clip);
        }
        png(&format!("{dir}/zoom-128-{part}.png"), &z);
    }
}
