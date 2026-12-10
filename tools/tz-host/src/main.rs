use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use bramble_tz::{Local, Tz, days_from_civil};

const FROM: i64 = 1940;
const TO: i64 = 2046;
const STEP: i64 = 9 * 86_400 + 13 * 3600 + 17;

fn zones(root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(list) = fs::read_dir(&dir) else { continue };
        for e in list.flatten() {
            let path = e.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() && fs::read(&path).is_ok_and(|d| d.starts_with(b"TZif")) {
                let name = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.push((name, path));
            }
        }
    }
    out.sort();
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = PathBuf::from(args.get(1).expect("usage: tz-host ZONEINFO"));
    let out = io::stdout();
    let mut w = BufWriter::new(out.lock());
    let (from, to) = (days_from_civil(FROM, 1, 1) * 86_400, days_from_civil(TO, 1, 1) * 86_400);
    let mut bad = 0;
    for (name, path) in zones(&root) {
        let Some(z) = Tz::parse(&fs::read(&path).unwrap()) else {
            eprintln!("{name}: does not parse");
            bad += 1;
            continue;
        };
        writeln!(w, "Z {name}").unwrap();
        let mut t = from;
        while t < to {
            writeln!(w, "S {t} {} {}", z.offset(t), z.abbr(t)).unwrap();
            t += STEP;
        }
        let mut t = from;
        while let Some(at) = z.next_change(t).filter(|&at| at < to) {
            let (a, b) = (z.info(at - 1), z.info(at));
            writeln!(w, "T {at} {} {} {} {} {}", a.offset, a.abbr, b.offset, b.abbr, u8::from(a.dst != b.dst)).unwrap();
            for probe in [at - 1800, at + 1800] {
                let l = z.local(probe);
                let back = match z.to_utc(l) {
                    Local::One(u) => u == probe,
                    Local::Two(a, b) => a == probe || b == probe,
                    Local::Gap(_) => false,
                };
                if !back {
                    eprintln!("{name}: {probe} -> {l} does not map back");
                    bad += 1;
                }
            }
            t = at;
        }
    }
    w.flush().unwrap();
    std::process::exit(i32::from(bad > 0));
}
