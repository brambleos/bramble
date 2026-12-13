use std::sync::Arc;
use std::time::Duration;

use bramble_draw::metrics::M;
use bramble_draw::{Surface, font};
use glance_data::{Condition, Config, Feed, Snapshot};

use crate::board::{Board, View, Zone};
use crate::icons;
use crate::sheet::Sheet;

fn fonts() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../assets/fonts/");
    let names = ["ui-regular.ttf", "ui-bold.ttf", "mono-regular.ttf", "mono-bold.ttf"];
    let sources: Vec<&'static [u8]> = names.iter().map(|n| &*Box::leak(std::fs::read(format!("{dir}{n}")).unwrap().into_boxed_slice())).collect();
    font::install(&sources);
}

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
    let mut raw = Vec::with_capacity((s.w * s.h * 3 + s.h) as usize);
    for y in 0..s.h {
        raw.push(0);
        for x in 0..s.w {
            let p = s.px[(y * s.w + x) as usize];
            raw.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
    }
    let mut z = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, c) in chunks.iter().enumerate() {
        z.push(u8::from(i + 1 == chunks.len()));
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&(b << 16 | a).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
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
    std::fs::write(path, out).unwrap();
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

struct Shot<'a> {
    name: &'a str,
    w: i32,
    h: i32,
    scale: f32,
    snap: Arc<Snapshot>,
    config: Config,
    busy: bool,
    sheet: Option<usize>,
}

fn take(dir: &str, s: Shot, zone: &Zone) {
    let mut board = Board::new();
    board.resize(s.w, s.h, s.scale);
    let mut surface = Surface::new(s.w, s.h, 0);
    let v = View { snap: &s.snap, config: &s.config, zone, busy: s.busy, now: now() };
    let t = std::time::Instant::now();
    board.render(&mut surface, &v);
    let full = t.elapsed();
    let t = std::time::Instant::now();
    let r = board.minute(&mut surface, &v);
    let minute = t.elapsed();
    if let Some(page) = s.sheet {
        let mut sh = Sheet::new(s.config.clone(), page);
        sh.draw(&mut surface, &M::scaled(s.scale));
    }
    println!("{}: {}x{} {:?} full {:?} minute {:?} {}x{} {}x{}", s.name, s.w, s.h, board.class, full, minute, r[0].w, r[0].h, r[1].w, r[1].h);
    png(&format!("{dir}/{}.png", s.name), &surface);
}

#[test]
fn shots() {
    let Ok(dir) = std::env::var("GLANCE_SHOTS") else { return };
    std::fs::create_dir_all(&dir).unwrap();
    fonts();
    let config = glance_data::load_config();
    let feed = Feed::start(config.clone());
    let loading = feed.latest();
    std::thread::sleep(Duration::from_millis(1600));
    let snap = feed.latest();
    let zone = Zone::named(Some("Europe/London"));
    let mut night = (*snap).clone();
    if let Some(c) = night.now.as_mut() {
        c.is_day = false;
        c.condition = Condition::Clear;
    }
    let night = Arc::new(night);
    let mut offline = (*snap).clone();
    offline.stale = true;
    offline.updated = Some(now() - 27 * 60);
    offline.error = Some(String::from("No network"));
    let offline = Arc::new(offline);
    let mut failed = (*loading).clone();
    failed.error = Some(String::from("Could not reach the weather service"));
    let failed = Arc::new(failed);
    let mut noplace_cfg = config.clone();
    noplace_cfg.place = None;
    let noplace = Feed::start(noplace_cfg.clone()).latest();
    let mut sparse = (*snap).clone();
    sparse.air = None;
    sparse.rain_soon = None;
    sparse.events.clear();
    sparse.holiday = None;
    let sparse = Arc::new(sparse);
    let mut h12 = config.clone();
    h12.clock_24h = false;
    h12.seconds = true;
    let mut us = config.clone();
    us.units = glance_data::Units::Us;
    let sizes: [(&str, i32, i32, f32); 9] = [
        ("480x320", 480, 320, 1.0),
        ("320x480", 320, 480, 1.0),
        ("800x480", 800, 480, 1.0),
        ("1024x600", 1024, 600, 1.0),
        ("1280x720", 1280, 720, 1.0),
        ("1920x1080", 1920, 1080, 1.0),
        ("1920x1080-scale2", 1920, 1080, 2.0),
        ("2560x1440", 2560, 1440, 1.0),
        ("600x1024", 600, 1024, 1.0),
    ];
    for (name, w, h, scale) in sizes {
        take(&dir, Shot { name, w, h, scale, snap: snap.clone(), config: config.clone(), busy: false, sheet: None }, &zone);
    }
    let states: [(&str, Arc<Snapshot>, &Config, bool); 7] = [
        ("noplace", noplace.clone(), &noplace_cfg, false),
        ("loading", loading.clone(), &config, true),
        ("offline", offline.clone(), &config, false),
        ("failed", failed.clone(), &config, false),
        ("night", night.clone(), &config, false),
        ("sparse", sparse.clone(), &config, false),
        ("h12-seconds", snap.clone(), &h12, false),
    ];
    for (state, sn, cfg, busy) in states {
        for (size, w, h) in [("480x320", 480, 320), ("800x480", 800, 480), ("1280x720", 1280, 720)] {
            take(&dir, Shot { name: &format!("{state}-{size}"), w, h, scale: 1.0, snap: sn.clone(), config: cfg.clone(), busy, sheet: None }, &zone);
        }
    }
    take(&dir, Shot { name: "us-1920x1080", w: 1920, h: 1080, scale: 1.0, snap: snap.clone(), config: us, busy: false, sheet: None }, &zone);
    take(&dir, Shot { name: "h12-320x480", w: 320, h: 480, scale: 1.0, snap: snap.clone(), config: h12.clone(), busy: false, sheet: None }, &zone);
    for page in 0..3 {
        for (size, w, h) in [("480x320", 480, 320), ("320x480", 320, 480), ("1280x720", 1280, 720)] {
            take(&dir, Shot { name: &format!("sheet{page}-{size}"), w, h, scale: 1.0, snap: snap.clone(), config: config.clone(), busy: false, sheet: Some(page) }, &zone);
        }
    }
    let conds = [
        Condition::Clear,
        Condition::MostlyClear,
        Condition::PartlyCloudy,
        Condition::Overcast,
        Condition::Fog,
        Condition::Drizzle,
        Condition::Rain,
        Condition::HeavyRain,
        Condition::FreezingRain,
        Condition::Sleet,
        Condition::Snow,
        Condition::HeavySnow,
        Condition::Showers,
        Condition::SnowShowers,
        Condition::Thunder,
        Condition::ThunderHail,
    ];
    let cell = 132;
    let mut sheet = Surface::new(cell * 16, cell * 4, 0xFF33_4A66);
    for (i, c) in conds.iter().enumerate() {
        for (row, (day, size)) in [(true, 96), (false, 96), (true, 48), (true, 24)].iter().enumerate() {
            let icon = icons::draw(c, *day, *size);
            let clip = sheet.bounds();
            sheet.blit(&icon, i as i32 * cell + (cell - size) / 2, row as i32 * cell + (cell - size) / 2, clip);
        }
    }
    png(&format!("{dir}/icons.png"), &sheet);
}
