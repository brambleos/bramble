use alloc::string::String;

use super::hdmi::Screen;
use super::vcmsg::{self, DEST_HDMI, Note, Player};
use crate::sync::SpinLock;
use crate::{println, timer, vchiq};

struct Device {
    port: u32,
    outputs: [(u32, u32); 2],
    player: Player,
}

static DEVICE: SpinLock<Option<Device>> = SpinLock::new(None);

pub fn init(screen: &Screen) -> bool {
    let Some((port, version)) = vchiq::open(vcmsg::SERVICE, vcmsg::VERSION, vcmsg::VERSION_MIN) else { return false };
    if version < vcmsg::VERSION {
        println!("sound: the firmware's audio service is version {version}; version {} is needed", vcmsg::VERSION);
        return false;
    }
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
            Note::Started(dest) => println!("sound: firmware audio playing to {}", vcmsg::dest_name(dest)),
            Note::Stopped { packets, underruns } => {
                println!("sound: firmware audio stopped after {packets} packets; {underruns} underruns, {} stalls so far", d.player.stalls)
            }
            Note::Stalled => println!("sound: no word from the firmware's audio service for {} ms; sending more", vcmsg::STALL_US / 1000),
            _ => {}
        }
    }
}

pub fn running() -> bool {
    DEVICE.lock().as_ref().is_some_and(|d| d.player.playing())
}
