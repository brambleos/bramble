use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::commands::{Ctx, Out, read_file, usage_error};
use crate::sound::{self, synth, wav};
use crate::{println, timer};

const STEP_US: u64 = 10_000;

fn wait(ctx: &mut Ctx, us: u64) -> bool {
    ctx.sleep_until(timer::now().saturating_add(timer::us_to_ticks(us)));
    ctx.interrupted
}

fn stream(ctx: &mut Ctx, rate: u32, channels: u8, samples: &[i16]) -> Result<(), i32> {
    let Some(id) = sound::open(rate, channels) else {
        println!("play: too many sounds are playing");
        return Err(1);
    };
    let mut at = 0;
    while at < samples.len() {
        match sound::write_samples(id, &samples[at..]) {
            Some(n) => at += n,
            None => break,
        }
        if at < samples.len() && wait(ctx, STEP_US) {
            sound::close(id, false);
            return Err(130);
        }
    }
    sound::close(id, true);
    while sound::playing(id) {
        if wait(ctx, STEP_US) {
            sound::close(id, false);
            return Err(130);
        }
    }
    Ok(())
}

fn describe(w: &wav::Wave) -> String {
    let kind = if w.float { String::from("32-bit float") } else { format!("{}-bit", w.bits) };
    let channels = match w.source_channels {
        1 => String::from("mono"),
        2 => String::from("stereo"),
        n => format!("{n} channels, first 2 played"),
    };
    format!("{} Hz, {channels}, {kind}, {:.2} s", w.rate, w.seconds())
}

pub fn play(ctx: &mut Ctx, args: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let quiet = args.iter().any(|a| a == "-q");
    let files: Vec<&String> = args.iter().filter(|a| *a != "-q").collect();
    if files.is_empty() {
        usage_error("play", "missing file operand");
        return 1;
    }
    let mut status = 0;
    for path in files {
        let data = match read_file(ctx, path) {
            Ok(d) => d,
            Err(e) => {
                println!("play: {path}: {}", e.text());
                status = 1;
                continue;
            }
        };
        let w = match wav::parse(&data) {
            Ok(w) => w,
            Err(e) => {
                println!("play: {path}: {}", e.text());
                status = 1;
                continue;
            }
        };
        drop(data);
        if !quiet {
            println!("{path}: {}", describe(&w));
        }
        if let Err(code) = stream(ctx, w.rate, w.channels, &w.samples) {
            return ctx.end(code);
        }
    }
    ctx.end(status)
}

fn percent(v: f32) -> u32 {
    (v * 100.0 + 0.5) as u32
}

fn report(out: &mut String) {
    let s = sound::settings();
    let (outputs, active) = sound::outputs();
    let (streams, played, underruns) = sound::stats();
    out.push_str(&format!("volume {}%{}\n", percent(s.volume), if s.muted { ", muted" } else { "" }));
    match outputs.iter().find(|o| Some(o.id) == active) {
        Some(o) => out.push_str(&format!("output {} ({}, {} Hz){}\n", o.name, o.key, o.rate, if s.output.is_empty() { ", chosen automatically" } else { "" })),
        None => out.push_str(&format!("output none: sound is mixed and dropped. {} {}\n", sound::why_none(), sound::PLUG_IN)),
    }
    for d in sound::declined() {
        out.push_str(&format!("  {d}\n"));
    }
    for o in &outputs {
        out.push_str(&format!("  {} {:<24} {:<20} {} Hz\n", if Some(o.id) == active { '*' } else { ' ' }, o.name, o.key, o.rate));
    }
    out.push_str(&format!("alert sound {}, startup sound {}\n", synth::ALERTS[s.alert.min(synth::ALERTS.len() - 1)], if s.startup { "on" } else { "off" }));
    out.push_str(&format!("{streams} stream(s) playing, {played} frames mixed, {underruns} short\n"));
    // On the Wyse the output is the HD Audio stream itself, and what is worth
    // knowing about it is which core pays for it, what one period costs that core,
    // and whether the controller has raised anything since the stream stopped.
    #[cfg(all(target_os = "none", feature = "wyse"))]
    if let Some((core, out_id, fills, us, stopped, messages)) = crate::hda::out::counters() {
        out.push_str(&format!(
            "hda output: stream {out_id} on core {core}, {fills} refill(s) at {us} us, \
{stopped} completion(s) while stopped, {messages} controller message(s) in all\n"
        ));
        let (pin, dac, role, armed, jacks, switches) = crate::hda::out::jacks_seen();
        out.push_str(&format!(
            "hda output: {role} on pin {pin:#04x} through dac {dac:#04x}; \
{armed} jack(s) armed to report, {jacks} event(s), {switches} route change(s)\n"
        ));
    }
}

fn find_output(word: &str) -> Option<String> {
    if word == "auto" || word == "automatic" {
        return Some(String::new());
    }
    let (outputs, _) = sound::outputs();
    outputs.iter().find(|o| o.key.eq_ignore_ascii_case(word) || o.name.eq_ignore_ascii_case(word)).map(|o| o.key.clone()).or_else(|| {
        word.parse::<usize>().ok().and_then(|n| outputs.get(n.wrapping_sub(1))).map(|o| o.key.clone())
    })
}

fn alert_index(word: &str) -> Option<usize> {
    synth::ALERTS.iter().position(|a| a.eq_ignore_ascii_case(word)).or_else(|| word.parse::<usize>().ok().filter(|&n| (1..=synth::ALERTS.len()).contains(&n)).map(|n| n - 1))
}

fn test_tone(ctx: &mut Ctx, args: &[&str]) -> i32 {
    let mut freq = 440.0;
    let mut secs = 1.0;
    let mut side: Option<usize> = None;
    let mut numbers = 0;
    for a in args {
        match *a {
            "left" => side = Some(0),
            "right" => side = Some(1),
            w => match w.parse::<f64>() {
                Ok(v) if v.is_finite() && numbers == 0 && (20.0..=20_000.0).contains(&v) => {
                    freq = v;
                    numbers += 1;
                }
                Ok(v) if v.is_finite() && numbers == 1 && v > 0.0 && v <= 30.0 => {
                    secs = v;
                    numbers += 1;
                }
                _ => {
                    usage_error("sound", "test takes [FREQUENCY 20-20000] [SECONDS up to 30] [left|right]");
                    return 1;
                }
            },
        }
    }
    let mut samples = synth::tone(freq, secs, sound::MIX_RATE, 0.5);
    if let Some(keep) = side {
        for f in samples.as_chunks_mut::<2>().0 {
            f[1 - keep] = 0;
        }
    }
    println!("sound: playing {freq} Hz for {secs} s{}", side.map_or("", |s| if s == 0 { " on the left" } else { " on the right" }));
    match stream(ctx, sound::MIX_RATE, 2, &samples) {
        Ok(()) => ctx.end(0),
        Err(code) => ctx.end(code),
    }
}

#[cfg(feature = "pi5")]
fn hdmi_test(ctx: &mut Ctx, args: &[&str], out: &mut Out) -> i32 {
    use crate::sound::hdmi5;
    let rate = match args {
        [] => None,
        [r] => match r.parse::<u32>() {
            Ok(v @ (44_100 | 48_000)) => Some(v),
            _ => {
                usage_error("sound", "test hdmi takes [44100|48000]");
                return 1;
            }
        },
        _ => {
            usage_error("sound", "test hdmi takes [44100|48000]");
            return 1;
        }
    };
    let Some(id) = hdmi5::output() else {
        println!("sound: HDMI audio is off: {}", hdmi5::why());
        return 1;
    };
    let restore = match rate {
        Some(r) => match hdmi5::set_rate(r) {
            Ok(old) => (old != r).then_some(old),
            Err(e) => {
                println!("sound: HDMI could not switch to {r} Hz: {e}");
                return 1;
            }
        },
        None => None,
    };
    sound::pin(Some(id));
    let before = hdmi5::counters().unwrap_or_default();
    let served = crate::smp::served(before.core);
    println!("sound: playing 440 Hz for 2 s on {}", hdmi5::describe().unwrap_or_default());
    let samples = synth::tone(440.0, 2.0, sound::MIX_RATE, 0.5);
    let mut positions: Vec<usize> = Vec::new();
    let code = match sound::open(sound::MIX_RATE, 2) {
        None => {
            println!("sound: too many sounds are playing");
            1
        }
        Some(sid) => {
            let mut at = 0;
            let mut code = 0;
            let deadline = timer::now() + timer::us_to_ticks(4_000_000);
            loop {
                if at < samples.len() {
                    match sound::write_samples(sid, &samples[at..]) {
                        Some(n) => at += n,
                        None => at = samples.len(),
                    }
                    if at >= samples.len() {
                        sound::close(sid, true);
                    }
                }
                if let Some(p) = hdmi5::position()
                    && positions.len() < 64
                {
                    positions.push(p);
                }
                if at >= samples.len() && !sound::playing(sid) {
                    break;
                }
                if timer::now() > deadline {
                    sound::close(sid, false);
                    println!("sound: the tone did not finish within 4 s; the mixer is not being drained");
                    code = 1;
                    break;
                }
                if wait(ctx, 100_000) {
                    sound::close(sid, false);
                    code = 130;
                    break;
                }
            }
            code
        }
    };
    wait(ctx, 100_000);
    sound::pin(None);
    let after = hdmi5::counters().unwrap_or_default();
    let mut distinct = positions.clone();
    distinct.sort_unstable();
    distinct.dedup();
    let shown: Vec<String> = positions.iter().take(12).map(|p| format!("{p}")).collect();
    let text = format!(
        "periods refilled {} (mixed {}), DMA interrupts {} on core {} ({} picked up after an app slice or while parked, the rest while idle), MAI underruns {}, MAI overflows {}, MAI late {}, DMA errors {}, DMA starts {}\nDMA read position (bytes into the ring) moved through {} distinct values: {}\n{}",
        after.periods - before.periods,
        after.mixed - before.mixed,
        after.irqs - before.irqs,
        after.last_core,
        crate::smp::served(before.core).saturating_sub(served),
        after.underruns - before.underruns,
        after.overflows - before.overflows,
        after.late - before.late,
        after.dma_errors - before.dma_errors,
        after.starts - before.starts,
        distinct.len(),
        shown.join(" "),
        hdmi5::status()
    );
    ctx.emit(out, text.as_bytes());
    if let Some(old) = restore
        && let Err(e) = hdmi5::set_rate(old)
    {
        println!("sound: HDMI could not go back to {old} Hz: {e}");
    }
    let ok = code == 0 && after.irqs > before.irqs && distinct.len() > 1;
    ctx.end(if code != 0 { code } else if ok { 0 } else { 1 })
}

#[cfg(not(feature = "pi5"))]
fn hdmi_test(_: &mut Ctx, _: &[&str], _: &mut Out) -> i32 {
    println!("sound: 'sound test hdmi' checks the Raspberry Pi 5's own HDMI audio driver; this board plays HDMI through the firmware");
    1
}

#[cfg(any(feature = "pi3", feature = "pi4"))]
fn firmware(ctx: &mut Ctx, args: &[&str], out: &mut Out) -> i32 {
    match sound::firmware_tune(args) {
        Ok(text) => {
            ctx.emit(out, format!("{text}\n").as_bytes());
            0
        }
        Err(e) => {
            println!("sound: {e}");
            1
        }
    }
}

#[cfg(not(any(feature = "pi3", feature = "pi4")))]
fn firmware(_: &mut Ctx, _: &[&str], _: &mut Out) -> i32 {
    println!("sound: 'sound fw' tunes the firmware's audio service on the Pi 3 and Pi 4; this board has none");
    1
}

pub fn command(ctx: &mut Ctx, args: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["status"] => {
            let mut text = String::new();
            report(&mut text);
            ctx.emit(out, text.as_bytes());
            0
        }
        ["volume"] => {
            let s = sound::settings();
            ctx.emit(out, format!("{}\n", percent(s.volume)).as_bytes());
            0
        }
        ["volume", v] => {
            let (delta, text) = match v.as_bytes().first() {
                Some(b'+') => (Some(1.0f32), &v[1..]),
                Some(b'-') => (Some(-1.0), &v[1..]),
                _ => (None, *v),
            };
            let Some(n) = text.trim_end_matches('%').parse::<f32>().ok().filter(|n| n.is_finite() && (0.0..=100.0).contains(n)) else {
                usage_error("sound", "volume takes a number from 0 to 100, or +N or -N");
                return 1;
            };
            let base = delta.map_or(0.0, |_| sound::settings().volume * 100.0);
            let v = (base + delta.unwrap_or(1.0) * n).clamp(0.0, 100.0) / 100.0;
            sound::set_volume(v);
            println!("sound: volume {}%", percent(v));
            0
        }
        ["mute"] => {
            sound::set_muted(true);
            println!("sound: muted");
            0
        }
        ["unmute"] => {
            sound::set_muted(false);
            println!("sound: unmuted");
            0
        }
        ["output"] => {
            let (outputs, active) = sound::outputs();
            let mut text = String::new();
            for (i, o) in outputs.iter().enumerate() {
                text.push_str(&format!("{} {}. {} ({})\n", if Some(o.id) == active { '*' } else { ' ' }, i + 1, o.name, o.key));
            }
            if outputs.is_empty() {
                text.push_str("no output devices\n");
            }
            ctx.emit(out, text.as_bytes());
            0
        }
        ["output", which] => match find_output(which) {
            Some(key) => {
                sound::set_output(&key);
                println!("sound: output {}", if key.is_empty() { "chosen automatically" } else { key.as_str() });
                0
            }
            None => {
                println!("sound: no output called {which}; try 'sound output'");
                1
            }
        },
        ["alert"] => {
            sound::alert(None);
            0
        }
        ["alert", name] => match alert_index(name) {
            Some(i) => {
                sound::set_alert(i);
                sound::alert(Some(i));
                println!("sound: alert sound {}", synth::ALERTS[i]);
                0
            }
            None => {
                println!("sound: the alert sounds are {}", synth::ALERTS.join(", "));
                1
            }
        },
        ["startup", v @ ("on" | "off")] => {
            sound::set_startup(*v == "on");
            println!("sound: startup sound {v}");
            0
        }
        ["fw", rest @ ..] => firmware(ctx, rest, out),
        ["test", "hdmi", rest @ ..] => hdmi_test(ctx, rest, out),
        ["test", rest @ ..] => test_tone(ctx, rest),
        _ => {
            usage_error("sound", "unknown request");
            1
        }
    }
}
