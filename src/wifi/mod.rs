#![cfg_attr(not(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu"))), allow(dead_code))]

use alloc::string::String;

#[cfg(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu")))]
mod chip;
#[cfg(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu")))]
mod driver;
#[cfg(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu")))]
mod sdpcm;

#[cfg(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu")))]
pub use driver::{autojoin, connect, disconnect, forget, init, join_poll, known, scan_poll, scan_start, status, traffic, tune};
#[cfg(all(feature = "pi5", not(feature = "qemu")))]
pub use driver::on_irq;

#[cfg(all(feature = "pi5", feature = "qemu"))]
pub fn on_irq() {}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Security {
    Open,
    Wep,
    Wpa,
    Wpa2,
    Wpa3,
    Wpa2Wpa3,
}

impl Security {
    pub fn name(self) -> &'static str {
        match self {
            Security::Open => "open",
            Security::Wep => "WEP",
            Security::Wpa => "WPA",
            Security::Wpa2 => "WPA2",
            Security::Wpa3 => "WPA3",
            Security::Wpa2Wpa3 => "WPA2/WPA3",
        }
    }
}

#[derive(Clone)]
pub struct Bss {
    pub ssid: String,
    pub rssi: i16,
    pub channel: u8,
    pub security: Security,
}

#[derive(Clone, PartialEq)]
pub struct Status {
    pub chip: &'static str,
    pub firmware: String,
    pub mac: [u8; 6],
    pub state: String,
    pub rssi: Option<i32>,
    pub network: Option<String>,
    pub joining: Option<String>,
}

#[cfg(all(feature = "wifi-sim", feature = "qemu"))]
mod sim;
#[cfg(all(feature = "wifi-sim", feature = "qemu"))]
pub use sim::{connect, disconnect, init, join_poll, scan_poll, scan_start, status};
#[cfg(all(feature = "wifi-sim", feature = "qemu"))]
pub use absent_memory::{autojoin, forget, known, traffic, tune};

#[cfg(not(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu"))))]
mod absent_memory {
    use alloc::string::String;
    use alloc::vec::Vec;

    pub fn autojoin() {}

    pub fn traffic() -> Option<alloc::string::String> {
        None
    }

    pub fn known() -> Vec<String> {
        Vec::new()
    }

    pub fn forget(_ssid: &str) -> Result<bool, String> {
        Ok(false)
    }

    pub fn tune(_args: &[&str]) -> Result<String, String> {
        Err(String::from("no Wi-Fi bus to tune on this board"))
    }
}

#[cfg(not(any(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu")), all(feature = "wifi-sim", feature = "qemu"))))]
mod absent {
    use alloc::string::String;
    use alloc::vec::Vec;

    use super::{Bss, Status};

    fn why() -> String {
        String::from(if cfg!(feature = "pi4") { "no Wi-Fi driver for this board yet" } else { "no Wi-Fi hardware on this board" })
    }

    pub fn init() {}

    pub fn status() -> Result<Status, String> {
        Err(why())
    }

    pub fn scan_start() -> Result<(), String> {
        Err(why())
    }

    pub fn scan_poll() -> Option<Result<Vec<Bss>, String>> {
        Some(Err(why()))
    }

    pub fn connect(_ssid: &str, _password: Option<&str>) -> Result<(), String> {
        Err(why())
    }

    pub fn join_poll() -> Option<Result<(), String>> {
        Some(Err(why()))
    }

    pub fn disconnect() -> Result<(), String> {
        Err(why())
    }
}

#[cfg(not(any(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu")), all(feature = "wifi-sim", feature = "qemu"))))]
pub use absent::{connect, disconnect, init, join_poll, scan_poll, scan_start, status};
#[cfg(not(any(all(any(feature = "pi3", feature = "pi5"), not(feature = "qemu")), all(feature = "wifi-sim", feature = "qemu"))))]
pub use absent_memory::{autojoin, forget, known, traffic, tune};

static WAKES: [core::sync::atomic::AtomicU64; 3] = [const { core::sync::atomic::AtomicU64::new(0) }; 3];

fn count_wake(k: usize) {
    WAKES[k].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

pub fn wakes() -> [u64; 3] {
    WAKES.each_ref().map(|w| w.load(core::sync::atomic::Ordering::Relaxed))
}

pub fn format_mac(mac: [u8; 6]) -> String {
    let mut s = String::new();
    for (i, b) in mac.iter().enumerate() {
        if i > 0 {
            s.push(':');
        }
        s.push_str(&alloc::format!("{b:02x}"));
    }
    s
}
