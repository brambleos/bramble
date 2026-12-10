use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use launchd::{ROTATED, SYSTEM_LOG, clock};

fn shown(line: &str, tz: &bramble_tz::Tz) -> String {
    clock::local_line(line, clock::now(), tz).unwrap_or_else(|| line.to_string())
}

const USAGE: &str = "Usage: log show [--last <num>[s|m|h|d]] [--process <name>] [--predicate 'process == \"<name>\"'] [--grep <text>]\n       log stream [--process <name>] [--predicate 'process == \"<name>\"'] [--grep <text>]\n";

struct Filter {
    since: Option<i64>,
    process: Option<String>,
    text: Option<String>,
}

impl Filter {
    fn keeps(&self, line: &str) -> bool {
        if let Some(since) = self.since
            && clock::parse_stamp(line, clock::now()).is_none_or(|t| t < since)
        {
            return false;
        }
        if let Some(p) = &self.process {
            let who = line.get(16..).and_then(|r| r.split_once(' ')).and_then(|(_, r)| r.split_once(':')).map_or("", |(w, _)| w);
            let name = who.split('[').next().unwrap_or(who);
            if name != p && name.rsplit('.').next() != Some(p.as_str()) {
                return false;
            }
        }
        if let Some(t) = &self.text
            && !line.contains(t.as_str())
        {
            return false;
        }
        true
    }
}

fn duration(text: &str) -> Option<i64> {
    let (num, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((at, _)) => (&text[..at], &text[at..]),
        None => (text, "s"),
    };
    let n: i64 = num.parse().ok()?;
    let scale = match unit {
        "s" | "" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return None,
    };
    Some(n * scale)
}

fn predicate(text: &str) -> Option<String> {
    let (key, value) = text.split_once("==")?;
    let key = key.trim();
    if key != "process" && key != "sender" && key != "subsystem" {
        return None;
    }
    Some(value.trim().trim_matches(['"', '\'']).to_string())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(mode) = args.first().cloned() else {
        eprint!("{USAGE}");
        std::process::exit(64);
    };
    let mut filter = Filter { since: None, process: None, text: None };
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--last" => match it.next().and_then(|v| duration(v)) {
                Some(s) => filter.since = Some(clock::now() - s),
                None => fail("--last needs a time such as 30s, 10m, 2h or 1d"),
            },
            "--process" => filter.process = it.next().cloned(),
            "--predicate" => match it.next().and_then(|v| predicate(v)) {
                Some(p) => filter.process = Some(p),
                None => fail("--predicate understands process == \"name\""),
            },
            "--grep" => filter.text = it.next().cloned(),
            "--info" | "--debug" | "--style" | "--color" | "--no-pager" => {
                if a == "--style" || a == "--color" {
                    it.next();
                }
            }
            other => fail(&format!("unknown option {other}")),
        }
    }
    match mode.as_str() {
        "show" => show(&filter),
        "stream" => stream(&filter),
        "help" | "-h" | "--help" => print!("{USAGE}"),
        other => fail(&format!("unknown command {other}")),
    }
}

fn fail(why: &str) -> ! {
    eprintln!("log: {why}");
    eprint!("{USAGE}");
    std::process::exit(64);
}

fn show(filter: &Filter) {
    let mut files: Vec<String> = (0..ROTATED).rev().map(|n| format!("{SYSTEM_LOG}.{n}")).collect();
    files.push(SYSTEM_LOG.to_string());
    let mut found = false;
    let zone = bramble_tz::Cache::new();
    let out = std::io::stdout();
    let mut out = out.lock();
    for path in files {
        let Ok(f) = File::open(&path) else { continue };
        found = true;
        for line in BufReader::new(f).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line);
            if filter.keeps(&line) && writeln!(out, "{}", shown(&line, zone.tz())).is_err() {
                return;
            }
        }
    }
    if !found {
        eprintln!("log: {SYSTEM_LOG} does not exist yet");
        std::process::exit(1);
    }
}

fn stream(filter: &Filter) {
    println!("Filtering the log data using \"{}\"", filter.process.as_deref().map_or(String::from("everything"), |p| format!("process == \"{p}\"")));
    let mut file: Option<(File, u64)> = None;
    let mut at = 0u64;
    let mut partial = Vec::new();
    let mut first = true;
    let mut zone = bramble_tz::Cache::new();
    loop {
        zone.refresh();
        if file.is_none() {
            if let Ok(f) = File::open(SYSTEM_LOG) {
                let ino = f.metadata().map_or(0, |m| m.ino());
                at = if first { f.metadata().map_or(0, |m| m.len()) } else { 0 };
                file = Some((f, ino));
                partial.clear();
            }
            first = false;
        }
        if let Some((f, ino)) = file.as_mut() {
            let now = std::fs::metadata(SYSTEM_LOG).ok();
            let replaced = now.as_ref().is_none_or(|m| m.ino() != *ino);
            let len = f.metadata().map_or(0, |m| m.len());
            if len < at {
                at = 0;
            }
            if len > at && f.seek(SeekFrom::Start(at)).is_ok() {
                let mut chunk = Vec::new();
                if f.take(len - at).read_to_end(&mut chunk).is_ok() {
                    at += chunk.len() as u64;
                    partial.extend_from_slice(&chunk);
                    while let Some(end) = partial.iter().position(|&b| b == b'\n') {
                        let line: Vec<u8> = partial.drain(..=end).collect();
                        let line = String::from_utf8_lossy(&line[..line.len() - 1]).into_owned();
                        if filter.keeps(&line) {
                            println!("{}", shown(&line, zone.tz()));
                        }
                    }
                    let _ = std::io::stdout().flush();
                }
            }
            if replaced {
                file = None;
                continue;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
