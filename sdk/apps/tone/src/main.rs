use std::env;
use std::process::exit;

use bramble_gui::sound::{self, Stream};
use bramble_gui::sys;

const CHUNK_FRAMES: usize = 1024;

struct Options {
    freqs: Vec<f64>,
    seconds: f64,
    rate: u32,
    channels: u8,
    level: f64,
    alert: Option<Option<usize>>,
}

fn usage() -> ! {
    eprintln!("usage: tone [--rate HZ] [--mono] [--level 0-1] FREQ[+FREQ...] SECONDS");
    eprintln!("       tone --alert [NAME]");
    exit(2);
}

fn parse() -> Options {
    let mut o = Options { freqs: Vec::new(), seconds: 1.0, rate: 48_000, channels: 2, level: 0.5, alert: None };
    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    let mut plain = Vec::new();
    while i < args.len() {
        match args[i].as_str() {
            "--rate" => {
                i += 1;
                o.rate = args.get(i).and_then(|v| v.parse().ok()).unwrap_or_else(|| usage());
            }
            "--level" => {
                i += 1;
                o.level = args.get(i).and_then(|v| v.parse().ok()).filter(|l: &f64| (0.0..=1.0).contains(l)).unwrap_or_else(|| usage());
            }
            "--mono" => o.channels = 1,
            "--alert" => {
                let name = args.get(i + 1).and_then(|n| sound::ALERTS.iter().position(|a| a.eq_ignore_ascii_case(n)));
                if name.is_some() {
                    i += 1;
                }
                o.alert = Some(name);
            }
            w => plain.push(w.to_string()),
        }
        i += 1;
    }
    if o.alert.is_some() {
        return o;
    }
    if plain.len() != 2 {
        usage();
    }
    o.freqs = plain[0].split('+').map(|f| f.parse::<f64>().ok().filter(|f| (10.0..=20_000.0).contains(f)).unwrap_or_else(|| usage())).collect();
    o.seconds = plain[1].parse().ok().filter(|s: &f64| *s > 0.0 && *s <= 60.0).unwrap_or_else(|| usage());
    o
}

fn main() {
    let o = parse();
    if let Some(which) = o.alert {
        match which {
            Some(n) => sound::alert_named(n),
            None => sound::alert(),
        }
        println!("tone: alert sent");
        return;
    }
    let mut voices: Vec<(Stream, Vec<i16>, usize)> = Vec::new();
    for &f in &o.freqs {
        let stream = Stream::open(o.rate, o.channels).unwrap_or_else(|e| {
            eprintln!("tone: could not open a sound stream at {} Hz: error {e}", o.rate);
            exit(1);
        });
        let pcm = sound::tone(f, o.seconds, o.rate, o.channels, o.level / o.freqs.len() as f64);
        voices.push((stream, pcm, 0));
    }
    let names: Vec<String> = o.freqs.iter().map(|f| format!("{f} Hz")).collect();
    println!("tone: {} for {} s at {} Hz, {} channel(s)", names.join(" + "), o.seconds, o.rate, o.channels);
    let ch = o.channels as usize;
    loop {
        let mut moved = false;
        let mut left = false;
        for (stream, pcm, at) in voices.iter_mut() {
            if *at >= pcm.len() {
                continue;
            }
            left = true;
            let end = (*at + CHUNK_FRAMES * ch).min(pcm.len());
            match stream.write(&pcm[*at..end]) {
                Ok(n) if n > 0 => {
                    *at += n;
                    moved = true;
                }
                Ok(_) => {}
                Err(e) => {
                    eprintln!("tone: write failed: error {e}");
                    exit(1);
                }
            }
        }
        if !left {
            break;
        }
        if !moved {
            sys::sleep_us(5_000);
        }
    }
    for (stream, _, _) in voices.iter_mut() {
        stream.drain();
    }
    println!("tone: done");
}
