use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use super::{Bss, Security, Status};
use crate::sync::SpinLock;
use crate::{println, timer};

const PASSWORD: &str = "bramble123";
const SCAN_US: u64 = 1_200_000;
const JOIN_US: u64 = 900_000;
const NETWORKS: [(&str, i16, u8, Security); 4] = [
    ("Bramble Lab", -46, 6, Security::Wpa2),
    ("Garden", -63, 11, Security::Open),
    ("Upstairs", -71, 1, Security::Wpa2Wpa3),
    ("Corner Cafe", -82, 36, Security::Open),
];

enum Join {
    Idle,
    Joining(String, bool, u64),
    Up(String),
    Failed(String),
}

struct Sim {
    scan: Option<u64>,
    scanned: bool,
    join: Join,
}

static SIM: SpinLock<Sim> = SpinLock::new(Sim { scan: None, scanned: false, join: Join::Idle });
static UP: AtomicBool = AtomicBool::new(false);
const MAC: [u8; 6] = [0x02, 0, 0, 0xb7, 0xa1, 0x01];

struct Link;

impl crate::net::Device for Link {
    fn name(&self) -> &str {
        "wlan0"
    }

    fn mac(&self) -> [u8; 6] {
        MAC
    }

    fn link_up(&self) -> bool {
        UP.load(Ordering::Relaxed)
    }

    fn transmit(&mut self, _frame: &[u8]) -> bool {
        true
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        None
    }

    fn poll(&mut self, _now: u64) {
        if let Some(mut s) = SIM.try_lock() {
            advance(&mut s);
        }
    }

    fn next_wake(&self, now: u64) -> u64 {
        now.saturating_add(timer::us_to_ticks(100_000))
    }
}

fn list() -> Vec<Bss> {
    NETWORKS.iter().map(|&(ssid, rssi, channel, security)| Bss { ssid: String::from(ssid), rssi, channel, security }).collect()
}

fn advance(s: &mut Sim) {
    let now = timer::now();
    if let Join::Joining(ssid, ok, at) = &s.join
        && now >= *at
    {
        s.join = if *ok {
            println!("wifi: connected to {ssid} (simulated)");
            UP.store(true, Ordering::Relaxed);
            Join::Up(ssid.clone())
        } else {
            Join::Failed(String::from("the WPA key exchange did not finish; check the password"))
        };
    }
}

pub fn init() {
    println!("wifi: simulated chip for the desktop test");
    crate::net::register(Box::new(Link));
}

pub fn status() -> Result<Status, String> {
    let mut s = SIM.lock();
    advance(&mut s);
    let (state, network, joining) = match &s.join {
        Join::Idle => (String::from("disconnected"), None, None),
        Join::Joining(ssid, _, _) => (alloc::format!("connecting to {ssid}"), None, Some(ssid.clone())),
        Join::Up(ssid) => (alloc::format!("connected to {ssid}"), Some(ssid.clone()), None),
        Join::Failed(why) => (alloc::format!("could not connect: {why}"), None, None),
    };
    let rssi = network.as_ref().and_then(|n| NETWORKS.iter().find(|w| w.0 == n)).map(|w| w.1 as i32);
    Ok(Status { chip: "simulated", firmware: String::from("none"), mac: MAC, state, rssi, network, joining })
}

pub fn scan_start() -> Result<(), String> {
    let mut s = SIM.lock();
    if s.scan.is_none() {
        s.scan = Some(timer::deadline_us(SCAN_US));
        s.scanned = false;
    }
    Ok(())
}

pub fn scan_poll() -> Option<Result<Vec<Bss>, String>> {
    let mut s = SIM.lock();
    match s.scan {
        Some(at) if timer::now() < at => None,
        Some(_) => {
            s.scan = None;
            s.scanned = true;
            Some(Ok(list()))
        }
        None if s.scanned => Some(Ok(list())),
        None => Some(Err(String::from("no scan is running"))),
    }
}

pub fn connect(ssid: &str, password: Option<&str>) -> Result<(), String> {
    let Some(&(_, _, _, security)) = NETWORKS.iter().find(|w| w.0 == ssid) else {
        return Err(alloc::format!("{ssid} is not in range"));
    };
    let ok = match (security, password) {
        (Security::Open, _) => true,
        (_, None) => return Err(alloc::format!("{ssid} uses {} and needs a password", security.name())),
        (_, Some(p)) if !(8..=64).contains(&p.len()) => return Err(String::from("a WPA password has 8 to 63 characters (or 64 hex digits)")),
        (_, Some(p)) => p == PASSWORD,
    };
    SIM.lock().join = Join::Joining(String::from(ssid), ok, timer::deadline_us(JOIN_US));
    Ok(())
}

pub fn join_poll() -> Option<Result<(), String>> {
    let mut s = SIM.lock();
    advance(&mut s);
    match &s.join {
        Join::Joining(..) => None,
        Join::Up(_) => Some(Ok(())),
        Join::Failed(why) => Some(Err(why.clone())),
        Join::Idle => Some(Err(String::from("the connection was dropped"))),
    }
}

pub fn disconnect() -> Result<(), String> {
    let mut s = SIM.lock();
    if let Join::Up(ssid) = &s.join {
        println!("wifi: disconnected from {ssid} (simulated)");
    }
    s.join = Join::Idle;
    UP.store(false, Ordering::Relaxed);
    Ok(())
}
