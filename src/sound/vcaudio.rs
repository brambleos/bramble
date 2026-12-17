use alloc::string::String;

use super::hdmi::Screen;
use super::vcmsg::{self, DEST_HDMI, Note, Player, Tune};
use crate::sync::SpinLock;
use crate::{println, timer, vchiq};

struct Device {
    port: u32,
    outputs: [(u32, u32); 2],
    player: Player,
}

static DEVICE: SpinLock<Option<Device>> = SpinLock::new(None);

fn route_jack() {
    let gpio = unsafe { crate::mmio::Mmio::new(crate::board::GPIO_BASE) };
    let before = gpio.read(0x10);
    gpio.write(0x10, (before & !0x3F) | 0b100 | 0b100 << 3);
    let name = |f: u32| ["input", "output", "ALT5", "ALT4", "ALT0", "ALT1", "ALT2", "ALT3"][(f & 7) as usize];
    println!("sound: headphone jack pins GPIO 40/41 were {}/{}, now ALT0 (PWM)", name(before), name(before >> 3));
}

pub fn init(screen: &Screen) -> bool {
    let Some((port, version)) = vchiq::open(vcmsg::SERVICE, vcmsg::VERSION, vcmsg::VERSION_MIN) else { return false };
    if version < vcmsg::VERSION {
        println!("sound: the firmware's audio service is version {version}; version {} is needed", vcmsg::VERSION);
        return false;
    }
    route_jack();
    if !vchiq::send(port, &[&vcmsg::open()]) {
        println!("sound: the firmware's audio service would not take OPEN");
        return false;
    }
    let hdmi = if screen.found && !screen.name.is_empty() { screen.name.clone() } else { String::from("HDMI") };
    let order = vcmsg::order(screen.found, screen.audio);
    let outputs = order.map(|dest| {
        let id = if dest == DEST_HDMI { super::register("hdmi", &hdmi, vcmsg::RATE) } else { super::register("headphones", "Headphones", vcmsg::RATE) };
        (dest, id)
    });
    let why = match (screen.found, screen.audio) {
        (false, _) => "no HDMI screen answered",
        (true, true) => "the screen takes audio",
        (true, false) => "the screen has no audio",
    };
    println!("sound: HDMI and the headphone jack play through the firmware's audio service; {} by default ({why})", vcmsg::dest_name(order[0]));
    *DEVICE.lock() = Some(Device { port, outputs, player: Player::new() });
    true
}

pub fn poll(now: u64) {
    let mut dev = DEVICE.lock();
    let Some(d) = dev.as_mut() else { return };
    let us = timer::ticks_to_us(now);
    let Some(messages) = vchiq::receive(d.port) else {
        println!("sound: the firmware's audio service went away; HDMI and the headphone jack are gone");
        for (_, id) in d.outputs {
            super::unregister(id);
        }
        *dev = None;
        return;
    };
    for m in messages {
        match d.player.receive(&m, us) {
            Some(Note::Refused(code)) => println!("sound: the firmware's audio service refused a request (result {code})"),
            Some(Note::Underrun) if d.player.underruns == 1 => println!("sound: the firmware ran out of samples; refilling"),
            _ => {}
        }
    }
    let active = d.outputs.iter().copied().find(|&(_, id)| super::is_active(id));
    let busy = active.is_some() && super::busy();
    let (port, id) = (d.port, active.map_or(0, |a| a.1));
    let notes = d.player.tick(us, active.map(|a| a.0), busy, &mut |parts| vchiq::send(port, parts), &mut |pcm| {
        super::pull(id, vcmsg::RATE, pcm);
    });
    for n in notes {
        match n {
            Note::Started(dest) => {
                let t = d.player.tune;
                println!(
                    "sound: firmware audio playing to {} ({}, destination {}, volume value {}{})",
                    vcmsg::dest_name(dest),
                    if t.control_first { "control then config" } else { "config then control" },
                    t.dest.unwrap_or(dest),
                    t.volume,
                    if t.wait { ", waiting for answers" } else { "" }
                )
            }
            Note::Stopped { packets, underruns, peak } => {
                println!("sound: firmware audio stopped after {packets} packets, loudest sample {peak} of 32767; {underruns} underruns, {} stalls so far", d.player.stalls)
            }
            Note::Stalled => println!("sound: no word from the firmware's audio service for {} ms; sending more", vcmsg::STALL_US / 1000),
            _ => {}
        }
    }
}

pub fn tune(words: &[&str]) -> Result<String, String> {
    let mut dev = DEVICE.lock();
    let d = dev.as_mut().ok_or("the firmware's audio service is not open")?;
    let number = |w: &str| w.parse::<u32>().map_err(|_| alloc::format!("expected a number, not {w}"));
    let t = &mut d.player.tune;
    match words {
        [] => {}
        ["order", "control"] => t.control_first = true,
        ["order", "config"] => t.control_first = false,
        ["dest", "output"] => t.dest = None,
        ["dest", "auto"] => t.dest = Some(0),
        ["dest", n] => t.dest = Some(number(n)?),
        ["volume", n] => t.volume = number(n)?,
        ["wait", "on"] => t.wait = true,
        ["wait", "off"] => t.wait = false,
        ["reset"] => *t = Tune::default(),
        _ => return Err(String::from("expected order control|config, dest output|auto|N, volume N, wait on|off or reset")),
    }
    let t = d.player.tune;
    let p = &d.player;
    Ok(alloc::format!(
        "order {}, destination {}, volume value {}, wait for answers {}\nanswers {} ({} refused{}), completions {}, other messages {}{}, packets {}, underruns {}, stalls {}",
        if t.control_first { "control then config" } else { "config then control" },
        t.dest.map_or(String::from("from the chosen output"), |n| alloc::format!("{n}")),
        t.volume,
        if t.wait { "on" } else { "off" },
        p.answers,
        p.refused,
        p.last_refusal.map_or(String::new(), |c| alloc::format!(", last code {c}")),
        p.completes,
        p.others,
        if p.others > 0 { alloc::format!(" (last type {})", p.last_other) } else { String::new() },
        p.packets,
        p.underruns,
        p.stalls
    ))
}

pub fn running() -> bool {
    DEVICE.lock().as_ref().is_some_and(|d| d.player.playing())
}
