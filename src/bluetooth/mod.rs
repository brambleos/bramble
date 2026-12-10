#![cfg_attr(not(any(feature = "pi3", feature = "pi5")), allow(dead_code))]

use alloc::string::String;

#[cfg(any(feature = "pi3", feature = "pi5"))]
mod aes;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod att;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod bond;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod crypto;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod driver;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod hci;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod hid;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod host;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod l2cap;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod p256;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod smp;
#[cfg(any(feature = "pi3", feature = "pi5"))]
mod transport;

#[cfg(any(feature = "pi3", feature = "pi5"))]
pub use driver::{answer, connect, devices, disconnect, discover, forget, has_input, indicator, info, init, load_pairings, next_wake, poll, set_power};
#[cfg(feature = "pi3")]
pub use transport::on_irq;

#[derive(Clone)]
pub enum Ask {
    Type(String, String, String),
    Enter(String, String),
    Compare(String, String, u32),
}

#[derive(Clone)]
pub struct Info {
    pub state: String,
    pub powered: bool,
    pub ready: bool,
    pub controller: String,
    pub address: String,
    pub discovering: bool,
    pub ask: Option<Ask>,
    pub message: Option<String>,
}

#[derive(Clone)]
pub struct Seen {
    pub addr: String,
    pub name: String,
    pub kind: &'static str,
    pub paired: bool,
    pub connected: bool,
    pub busy: bool,
    pub le: bool,
    pub rssi: Option<i8>,
}

#[cfg(not(any(feature = "pi3", feature = "pi5")))]
pub use absent::*;

#[cfg(not(any(feature = "pi3", feature = "pi5")))]
mod absent {
    use alloc::string::String;
    use alloc::vec::Vec;

    use super::{Info, Seen};

    #[cfg(feature = "pi4")]
    const WHY: &str = "no Bluetooth driver for the Pi 4 yet";
    #[cfg(not(feature = "pi4"))]
    const WHY: &str = "no Bluetooth controller";

    pub fn init() {
        crate::println!("bluetooth: {WHY}");
    }

    pub fn poll(_now: u64) {}

    pub fn next_wake(_now: u64) -> Option<u64> {
        None
    }

    pub fn has_input() -> bool {
        false
    }

    pub fn indicator() -> Option<bool> {
        None
    }

    pub fn load_pairings() {}

    pub fn info(_uid: u32) -> Result<Info, String> {
        Err(String::from(WHY))
    }

    pub fn devices(_uid: u32) -> Result<Vec<Seen>, String> {
        Err(String::from(WHY))
    }

    pub fn set_power(_on: bool) -> Result<(), String> {
        Err(String::from(WHY))
    }

    pub fn discover() -> Result<(), String> {
        Err(String::from(WHY))
    }

    pub fn connect(_addr: &str, _uid: u32) -> Result<(), String> {
        Err(String::from(WHY))
    }

    pub fn disconnect(_addr: &str) -> Result<(), String> {
        Err(String::from(WHY))
    }

    pub fn forget(_addr: &str, _uid: u32) -> Result<(), String> {
        Err(String::from(WHY))
    }

    pub fn answer(_text: &str, _uid: u32) -> Result<(), String> {
        Err(String::from(WHY))
    }
}
