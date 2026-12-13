use alloc::string::String;
use alloc::vec::Vec;

use super::edid;
use crate::println;

#[cfg(feature = "pi3")]
const WHY: &str = "the firmware's audio service did not answer, and the VC4 HDMI audio registers (MAI FIFO, audio packet and clock regeneration setup) are not in Broadcom's public BCM2835/BCM2837 documentation";
#[cfg(feature = "pi4")]
const WHY: &str = "the firmware's audio service did not answer, and the BCM2711 HDMI audio registers are not in Broadcom's public documentation";

#[cfg_attr(not(feature = "pi5"), allow(dead_code))]
#[derive(Default)]
pub struct Screen {
    pub found: bool,
    pub name: String,
    pub audio: bool,
    pub port: Option<usize>,
    pub rates: Vec<u32>,
    pub preferred: Option<crate::display::Mode>,
    pub pixel_hz: Option<u64>,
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

#[cfg(feature = "pi5")]
fn ddc() -> (Option<Vec<[u8; 128]>>, Option<usize>, String) {
    if !super::hdmi5::discover() {
        return (None, None, String::new());
    }
    let Some(port) = super::hdmi5::chosen_port() else {
        println!("display: the firmware's EDID request failed, and no screen is on HDMI0 or HDMI1 to read one over DDC");
        return (None, None, String::new());
    };
    let name = super::hdmi5::port_name(port);
    match super::hdmi5::read_edid(port) {
        Ok(b) => {
            let n = b.len();
            (Some(b), Some(port), alloc::format!("on {name}, EDID read over DDC ({n} block{})", if n == 1 { "" } else { "s" }))
        }
        Err(e) => {
            println!("display: the firmware's EDID request failed and the DDC read from {name} failed too: {e}");
            (None, Some(port), String::new())
        }
    }
}

#[cfg(not(feature = "virt"))]
fn rates_of(a: &edid::Audio) -> Vec<u32> {
    let mut r: Vec<u32> = a.lpcm.iter().filter(|l| l.channels >= 2).flat_map(|l| l.rates.iter().copied()).collect();
    if a.basic {
        r.extend([32_000, 44_100, 48_000]);
    }
    r.sort_unstable();
    r.dedup();
    r
}

#[cfg(not(feature = "virt"))]
pub fn probe() -> Screen {
    #[cfg(feature = "pi5")]
    let (blocks, port, via) = match read() {
        Some(b) => (Some(b), super::hdmi5::discover().then(super::hdmi5::chosen_port).flatten(), String::from("EDID from the firmware")),
        None => ddc(),
    };
    #[cfg(not(feature = "pi5"))]
    let (blocks, port, via) = (read(), None::<usize>, String::new());
    let Some(blocks) = blocks else {
        println!("hdmi: no EDID from the firmware{}, so no screen audio to report", if cfg!(feature = "pi5") { " or over DDC" } else { "" });
        return Screen { port, ..Screen::default() };
    };
    let refs: Vec<&[u8]> = blocks.iter().map(|b| b.as_slice()).collect();
    match edid::parse(&refs) {
        Some(a) => {
            let name = if a.name.is_empty() { String::from("the screen") } else { a.name.clone() };
            let audio = edid::has_audio(&a);
            let preferred = crate::display::preferred(&blocks[0]);
            let pixel_hz = Some(u16::from_le_bytes([blocks[0][54], blocks[0][55]]) as u64 * 10_000).filter(|&hz| hz > 0);
            if !via.is_empty() {
                let mode = match (preferred, pixel_hz) {
                    (Some(m), Some(hz)) => alloc::format!("preferred mode {}x{} at {} Hz ({}.{:02} MHz)", m.w, m.h, m.hz, hz / 1_000_000, hz / 10_000 % 100),
                    _ => String::from("no preferred mode in the EDID"),
                };
                println!("display: {name} {via}: {mode}, {}", if audio { "takes sound" } else { "takes no sound" });
            }
            println!("hdmi: {name} takes {}", describe(&a));
            Screen { found: true, audio, rates: rates_of(&a), name: a.name, port, preferred, pixel_hz }
        }
        None => {
            println!("hdmi: the EDID could not be read");
            Screen { port, ..Screen::default() }
        }
    }
}

#[cfg(feature = "virt")]
pub fn report(_firmware: bool) {
    println!("vchiq: none: QEMU virt has no VideoCore, so there is no firmware audio service; sound goes to USB devices");
}

#[cfg(feature = "pi5")]
pub fn report(own: bool) {
    println!("vchiq: none: the Pi 5 firmware has no VCHIQ, so there is no firmware audio service; {}", if own { "HDMI audio uses Bramble's own driver" } else { "sound goes to USB devices" });
}

#[cfg(any(feature = "pi3", feature = "pi4"))]
pub fn report(firmware: bool) {
    if !firmware {
        println!("hdmi: audio output is off: {WHY}");
    }
}
