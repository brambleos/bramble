use std::env;
use std::fs;
use std::io::{self, Write};

use bramble_gui::image;

const MAX_PIXELS: u64 = 40_000_000;

struct Viewer {
    path: String,
    picture: Screen,
    zoom: i32,
    pan_x: i32,
    pan_y: i32,
    format: String,
    source_w: u32,
    source_h: u32,
    message: String,
    help: bool,
}

struct Screen {
    w: i32,
    h: i32,
    px: Vec<u32>,
}

impl Screen {
    fn new(w: i32, h: i32) -> Self {
        Self { w: w.max(1), h: h.max(1), px: vec![0xFF20_2020; (w.max(1) * h.max(1)) as usize] }
    }

    #[inline]
    fn at(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            0xFF20_2020
        } else {
            self.px[(y * self.w + x) as usize]
        }
    }

    fn sample(&self, x: i32, y: i32, scale: i32) -> u32 {
        let x0 = x * scale;
        let y0 = y * scale;
        let step = (scale / 4).max(1);
        let mut r = 0u64;
        let mut g = 0u64;
        let mut b = 0u64;
        let mut n = 0u64;
        let mut dy = 0;
        while dy < scale {
            let mut dx = 0;
            while dx < scale {
                let p = self.at(x0 + dx, y0 + dy);
                r += ((p >> 16) & 0xFF) as u64;
                g += ((p >> 8) & 0xFF) as u64;
                b += (p & 0xFF) as u64;
                n += 1;
                dx += step;
            }
            dy += step;
        }
        let (r, g, b) = ((r / n) as u8, (g / n) as u8, (b / n) as u8);
        0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32
    }
}

fn size_text(shrink: i32) -> String {
    if shrink <= 1 { String::from("actual size") } else { format!("1/{shrink} size") }
}

fn up(n: i32, d: i32) -> i32 {
    (n + d - 1) / d
}

fn palette(color: u32) -> u8 {
    let r = ((color >> 16) & 0xFF) as i32;
    let g = ((color >> 8) & 0xFF) as i32;
    let b = (color & 0xFF) as i32;
    let levels = [0, 95, 135, 175, 215, 255];
    let nearest = |v: i32| -> usize {
        let mut best = 0;
        let mut best_d = i32::MAX;
        for (i, &l) in levels.iter().enumerate() {
            let d = (v - l).abs();
            if d < best_d {
                best_d = d;
                best = i;
            }
        }
        best
    };
    let (ri, gi, bi) = (nearest(r), nearest(g), nearest(b));
    let cube = 16 + 36 * ri as u8 + 6 * gi as u8 + bi as u8;
    let grey_level = ((r + g + b) / 3).clamp(0, 255) as i32;
    let grey_index = ((grey_level - 8) / 10).clamp(0, 23) as u8;
    let grey_value = 8 + grey_index as i32 * 10;
    let grey = 232 + grey_index;
    let cube_d = (r - levels[ri]).pow(2) + (g - levels[gi]).pow(2) + (b - levels[bi]).pow(2);
    let grey_d = (r - grey_value).pow(2) + (g - grey_value).pow(2) + (b - grey_value).pow(2);
    if grey_d < cube_d { grey } else { cube }
}

fn luminance(c: u32) -> i32 {
    let r = ((c >> 16) & 0xFF) as i32;
    let g = ((c >> 8) & 0xFF) as i32;
    let b = (c & 0xFF) as i32;
    (r * 30 + g * 59 + b * 11) / 100
}

impl Viewer {
    fn open(path: String) -> Result<Self, String> {
        let data = read_limited(&path)?;
        let (format, w, h) = image::probe(&data).ok_or_else(|| format!("{path}: not a PNG, JPEG, BMP or GIF"))?;
        if w as u64 * h as u64 > MAX_PIXELS {
            return Err(format!("{path}: {w}x{h} is too large to show"));
        }
        let decoded = image::decode(&data, 0, 0).map_err(|e| format!("{path}: {e}"))?;
        let picture = Screen::new(decoded.w as i32, decoded.h as i32);
        let mut v = Self {
            path: path.clone(),
            picture,
            zoom: 1,
            pan_x: 0,
            pan_y: 0,
            format: format.name().to_string(),
            source_w: decoded.w,
            source_h: decoded.h,
            message: String::new(),
            help: false,
        };
        for (dst, &src) in v.picture.px.iter_mut().zip(&decoded.px) {
            *dst = un_premultiply(src);
        }
        v.message = format!("{}x{} {}", decoded.w, decoded.h, format.name());
        Ok(v)
    }

    fn scale(&self) -> i32 {
        self.zoom.max(1)
    }

    fn shown_size(&self, cols: usize, rows: usize) -> (i32, i32) {
        let s = self.scale();
        (up(self.picture.w, s).min(cols as i32), up(self.picture.h, s).min((rows * 2) as i32))
    }

    fn clamp_pan(&mut self, cols: usize, rows: usize) {
        let s = self.scale();
        let (shown_w, shown_h) = self.shown_size(cols, rows);
        let max_x = (up(self.picture.w, s) - shown_w).max(0);
        let max_y = (up(self.picture.h, s) - shown_h).max(0);
        self.pan_x = self.pan_x.clamp(0, max_x);
        self.pan_y = self.pan_y.clamp(0, max_y);
    }
}

fn un_premultiply(p: u32) -> u32 {
    let a = p >> 24;
    if a == 0 {
        return 0xFF20_2020;
    }
    if a == 255 {
        return p;
    }
    let f = |s: u32| (((p >> s) & 0xFF) * 255 / a).min(255) as u32;
    a << 24 | f(16) << 16 | f(8) << 8 | f(0)
}

fn draw(v: &mut Viewer, cols: usize, rows: usize) {
    let body = rows.saturating_sub(2);
    let s = v.scale();
    v.clamp_pan(cols, rows);
    let shown_w = (up(v.picture.w, s) - v.pan_x).clamp(0, cols as i32) as usize;
    let shown_h = (up(v.picture.h, s) - v.pan_y).clamp(0, (body * 2) as i32) as usize;
    let mut out = String::with_capacity(cols * rows * 12);
    out.push_str("\x1b[H");
    for row in 0..body {
        let half_y = row * 2;
        if half_y >= shown_h {
            out.push_str("\x1b[0m");
            out.push_str(&" ".repeat(cols));
            out.push_str("\x1b[K\r\n");
            continue;
        }
        let mut last = u32::MAX;
        for col in 0..cols {
            if col >= shown_w {
                out.push(' ');
                continue;
            }
            let x = v.pan_x + col as i32;
            let top = v.picture.sample(x, v.pan_y + half_y as i32, s);
            let bottom = v.picture.sample(x, v.pan_y + half_y as i32 + 1, s);
            let (fg, bg, ch) = if (luminance(top) - luminance(bottom)).abs() < 20 {
                let lum = (luminance(top) + luminance(bottom)) / 2;
                let ch = if lum < 30 {
                    ' '
                } else if lum < 80 {
                    '\u{2591}'
                } else if lum < 130 {
                    '\u{2592}'
                } else if lum < 190 {
                    '\u{2593}'
                } else {
                    '\u{2588}'
                };
                (top, bottom, ch)
            } else if luminance(top) >= luminance(bottom) {
                (top, bottom, '\u{2580}')
            } else {
                (bottom, top, '\u{2584}')
            };
            let key = ((palette(fg) as u32) << 8) | palette(bg) as u32;
            if key != last {
                out.push_str(&format!("\x1b[38;5;{};48;5;{}m", palette(fg), palette(bg)));
                last = key;
            }
            out.push(ch);
        }
        out.push_str("\x1b[0m\x1b[K\r\n");
    }
    let name = std::path::Path::new(&v.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| v.path.clone());
    let left = format!(" {name}  {}  {}x{}  {}", v.format, v.source_w, v.source_h, size_text(v.zoom));
    let right = " q quit  +/- zoom  arrows pan  f fit ";
    let gap = cols.saturating_sub(left.chars().count() + right.chars().count());
    out.push_str("\x1b[0;7m");
    out.push_str(&left);
    out.push_str(&" ".repeat(gap));
    out.push_str(right);
    out.push_str("\x1b[0m\r\n");
    let status = if v.help {
        String::from("arrows/PgUp/PgDn pan, +/- zoom, f fit, 1 actual size, q or Esc quit, h help")
    } else {
        v.message.clone()
    };
    let status: String = status.chars().take(cols).collect();
    out.push_str("\x1b[0;90m");
    out.push_str(&status);
    out.push_str("\x1b[0m\x1b[K");
    let mut stdout = io::stdout();
    let _ = stdout.write_all(out.as_bytes());
    let _ = stdout.flush();
}

const FILE_MAX: u64 = 64 << 20;

fn read_limited(path: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut data = Vec::new();
    file.take(FILE_MAX + 1).read_to_end(&mut data).map_err(|e| format!("{path}: {e}"))?;
    if data.len() as u64 > FILE_MAX {
        return Err(format!("{path}: over {} MiB", FILE_MAX >> 20));
    }
    Ok(data)
}

fn is_picture(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".bmp"].iter().any(|e| lower.ends_with(e))
}

fn check(args: &[String]) -> std::process::ExitCode {
    let mut out = io::stdout();
    let mut paths = Vec::new();
    for arg in args {
        match fs::read_dir(arg) {
            Ok(dir) => {
                let mut names: Vec<String> = dir.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| is_picture(n)).collect();
                names.sort();
                paths.extend(names.into_iter().map(|n| format!("{}/{n}", arg.trim_end_matches('/'))));
            }
            Err(_) => paths.push(arg.clone()),
        }
    }
    let (mut good, mut bad) = (0, 0);
    for path in &paths {
        let line = match read_limited(path).and_then(|data| image::decode(&data, 0, 0).map_err(|e| format!("{path}: {e}"))) {
            Ok(img) => {
                good += 1;
                format!("{path}: {}x{}", img.w, img.h)
            }
            Err(e) => {
                bad += 1;
                e
            }
        };
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out, "bview: {good} decoded, {bad} refused");
    std::process::ExitCode::SUCCESS
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--check") {
        return check(&args[1..]);
    }
    let Some(path) = args.first().cloned() else {
        let mut stderr = io::stderr();
        let _ = writeln!(stderr, "usage: bview PICTURE.png|jpg|bmp|gif");
        return std::process::ExitCode::from(2);
    };
    let mut v = match Viewer::open(path) {
        Ok(v) => v,
        Err(e) => {
            let mut stderr = io::stderr();
            let _ = writeln!(stderr, "bview: {e}");
            return std::process::ExitCode::from(1);
        }
    };
    let saved = bramble_gui::term::raw();
    bramble_gui::term::enter_alt_screen();
    bramble_gui::term::clear_screen();
    let mut keys = bramble_gui::Keys::new();
    let mut shown = None;
    loop {
        let (cols, rows) = bramble_gui::term::size();
        let (cols, rows) = (cols.max(20), rows.max(4));
        if shown != Some((cols, rows)) {
            draw(&mut v, cols, rows);
            shown = Some((cols, rows));
        }
        let Some(key) = keys.read(200_000) else { continue };
        shown = None;
        match key {
            bramble_gui::Key::Char('q') | bramble_gui::Key::Escape | bramble_gui::Key::Ctrl('c') => break,
            bramble_gui::Key::Char('+') | bramble_gui::Key::Char('=') => {
                v.zoom = (v.zoom - 1).max(1);
                v.message = size_text(v.zoom);
            }
            bramble_gui::Key::Char('-') | bramble_gui::Key::Char('_') => {
                v.zoom = (v.zoom + 1).min(32);
                v.message = size_text(v.zoom);
            }
            bramble_gui::Key::Char('f') => {
                let mut z = 1;
                while up(v.picture.w, z) > cols as i32 || up(v.picture.h, z) > (rows as i32 - 2) * 2 {
                    z += 1;
                }
                v.zoom = z;
                v.pan_x = 0;
                v.pan_y = 0;
                v.message = format!("fit: {}", size_text(z));
            }
            bramble_gui::Key::Char('1') => {
                v.zoom = 1;
                v.message = String::from("actual size");
            }
            bramble_gui::Key::Char('h') | bramble_gui::Key::Char('?') => v.help = !v.help,
            bramble_gui::Key::Left => v.pan_x -= 4,
            bramble_gui::Key::Right => v.pan_x += 4,
            bramble_gui::Key::Up => v.pan_y -= 2,
            bramble_gui::Key::Down => v.pan_y += 2,
            bramble_gui::Key::PageUp => v.pan_y -= (rows as i32 - 4) * 2,
            bramble_gui::Key::PageDown => v.pan_y += (rows as i32 - 4) * 2,
            bramble_gui::Key::Home => v.pan_x = 0,
            bramble_gui::Key::End => v.pan_x = i32::MAX / 2,
            _ => {}
        }
    }
    bramble_gui::term::leave_alt_screen();
    if let Some(saved) = saved {
        bramble_gui::term::restore(&saved);
    }
    std::process::ExitCode::SUCCESS
}
