use alloc::string::String;
use alloc::vec::Vec;

use super::edid;
use crate::println;

#[cfg(feature = "pi3")]
const WHY: &str = "the firmware's audio service did not answer, and the VC4 HDMI audio registers (MAI FIFO, audio packet and clock regeneration setup) are not in Broadcom's public BCM2835/BCM2837 documentation";
#[cfg(feature = "pi4")]
const WHY: &str = "the firmware's audio service did not answer, and the BCM2711 HDMI audio registers are not in Broadcom's public documentation";
#[cfg(feature = "pi5")]
const WHY: &str = "the Pi 5 firmware has no VCHIQ audio service, the BCM2712 HDMI audio registers are not in public documentation, and the RP1 Peripherals PDF does not cover HDMI";

#[cfg_attr(not(any(feature = "pi3", feature = "pi4")), allow(dead_code))]
#[derive(Default)]
pub struct Screen {
    pub found: bool,
    pub name: String,
    pub audio: bool,
}

#[cfg(not(feature = "virt"))]
fn read() -> Option<Vec<[u8; 128]>> {
    let base = crate::mailbox::edid_block(0)?;
    if !edid::valid(&base) {
        return None;
    }
    let mut blocks = alloc::vec![base];
    for i in 1..=edid::extensions(&base).min(3) {
        match crate::mailbox::edid_block(i as u32) {
            Some(b) if edid::valid(&b) => blocks.push(b),
            _ => break,
        }
    }
    Some(blocks)
}

pub fn describe(a: &edid::Audio) -> String {
    let mut parts: Vec<String> = a
        .lpcm
        .iter()
        .map(|l| {
            let rates: Vec<String> = l.rates.iter().map(|r| if r % 1000 == 0 { alloc::format!("{}", r / 1000) } else { alloc::format!("{:.1}", *r as f32 / 1000.0) }).collect();
            let bits: Vec<String> = l.bits.iter().map(|b| alloc::format!("{b}")).collect();
            alloc::format!("PCM {} ch at {} kHz, {}-bit", l.channels, rates.join("/"), bits.join("/"))
        })
        .collect();
    if a.lpcm.is_empty() && a.basic {
        parts.push(String::from("basic audio (PCM 2 ch at 32/44.1/48 kHz)"));
    }
    let mut other: Vec<&str> = a.other.iter().map(|&c| edid::format_name(c)).collect();
    other.dedup();
    if !other.is_empty() {
        parts.push(alloc::format!("also {}", other.join(", ")));
    }
    if parts.is_empty() {
        return String::from("no audio");
    }
    parts.join("; ")
}

#[cfg(feature = "virt")]
pub fn probe() -> Screen {
    Screen::default()
}

#[cfg(not(feature = "virt"))]
pub fn probe() -> Screen {
    let Some(blocks) = read() else {
        println!("hdmi: no EDID from the firmware, so no screen audio to report");
        return Screen::default();
    };
    let refs: Vec<&[u8]> = blocks.iter().map(|b| b.as_slice()).collect();
    match edid::parse(&refs) {
        Some(a) => {
            let name = if a.name.is_empty() { String::from("the screen") } else { a.name.clone() };
            println!("hdmi: {name} takes {}", describe(&a));
            Screen { found: true, audio: edid::has_audio(&a), name: a.name }
        }
        None => {
            println!("hdmi: the EDID could not be read");
            Screen::default()
        }
    }
}

#[cfg(feature = "virt")]
pub fn report(_firmware: bool) {
    println!("vchiq: none: QEMU virt has no VideoCore, so there is no firmware audio service; sound goes to USB devices");
}

#[cfg(not(feature = "virt"))]
pub fn report(firmware: bool) {
    #[cfg(feature = "pi5")]
    println!("vchiq: none: the Pi 5 firmware has no VCHIQ, so there is no firmware audio service; sound goes to USB devices");
    if !firmware {
        println!("hdmi: audio output is off: {WHY}");
    }
}
