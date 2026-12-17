use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::chip::{self, Bus, Result};
use super::sdpcm::{self, Event, Sdpcm};
use super::{Bss, Security, Status, format_mac};
use crate::sync::{Owned, SpinLock};
use crate::{initrd, net, println, sdio, timer};

const WLC_UP: u32 = 2;
const WLC_SET_INFRA: u32 = 20;
const WLC_SET_AUTH: u32 = 22;
const WLC_SET_SSID: u32 = 26;
const WLC_DISASSOC: u32 = 52;
const WLC_SET_PM: u32 = 86;
const WLC_GET_RSSI: u32 = 127;
const WLC_SET_WSEC: u32 = 134;
const WLC_SET_WPA_AUTH: u32 = 165;
const WLC_SET_WSEC_PMK: u32 = 268;

const E_SET_SSID: u32 = 0;
const E_AUTH: u32 = 3;
const E_DEAUTH: u32 = 5;
const E_DEAUTH_IND: u32 = 6;
const E_DISASSOC: u32 = 11;
const E_DISASSOC_IND: u32 = 12;
const E_LINK: u32 = 16;
const E_PSK_SUP: u32 = 46;
const E_ESCAN_RESULT: u32 = 69;
const EVENTS: [u32; 9] = [E_SET_SSID, E_AUTH, E_DEAUTH, E_DEAUTH_IND, E_DISASSOC, E_DISASSOC_IND, E_LINK, E_PSK_SUP, E_ESCAN_RESULT];

const STATUS_PARTIAL: u32 = 8;
const SUP_KEYED: u32 = 6;
const SUP_TIMEOUT: u32 = 7;
const AES_TKIP: u32 = 6;
const WPA_PSK: u32 = 0x04;
const WPA2_PSK: u32 = 0x80;
const PASSPHRASE: u16 = 1;
const PMK_SIZE: usize = 132;
const CLM_CHUNK: usize = 1400;
const CLM_CHUNK_43430: usize = 256;
const JOIN_TIMEOUT_US: u64 = 20_000_000;
const SCAN_TIMEOUT_US: u64 = 15_000_000;
const RETRY_US: u64 = 30_000_000;
const RELINK_US: u64 = 2_000_000;
const TX_QUEUE: usize = 256;
const MAX_ERRORS: u32 = 20;
const MAX_RESTARTS: u32 = 5;
const MAX_KNOWN: usize = 8;
const KNOWN_FILE: &str = "networks.conf";
const RSSI_EVERY_US: u64 = 10_000_000;
const CHECK_US: u64 = 10_000;
#[cfg(feature = "pi5")]
const MISS_LIMIT: u32 = 50;
#[cfg(feature = "pi5")]
const IDLE_WAKES_PER_SECOND: u32 = 2000;

static WIFI: Owned<Option<Wifi>> = Owned::new(None);
static FAILURE: SpinLock<Option<String>> = SpinLock::new(None);
static LINK: AtomicBool = AtomicBool::new(false);
static CONSOLE_SHOWN: AtomicBool = AtomicBool::new(false);
static MAC: AtomicU64 = AtomicU64::new(0);
static MORE: AtomicBool = AtomicBool::new(false);
static WOKEN: AtomicBool = AtomicBool::new(false);
static IRQS: AtomicU64 = AtomicU64::new(0);

enum Join {
    Idle,
    Joining { secure: bool, joined: bool, keyed: bool, link: bool, deadline: u64 },
    Up,
    Failed(String),
}

enum Scan {
    Idle,
    Running(u64),
    Done(core::result::Result<(), String>),
}

struct Wifi {
    link: Sdpcm,
    chip: &'static str,
    firmware: String,
    ssid: String,
    security: Security,
    join: Join,
    announce: bool,
    wanted: Option<(String, Option<String>)>,
    retry_at: Option<u64>,
    scan: Scan,
    results: Vec<Bss>,
    tx: VecDeque<Vec<u8>>,
    errors: u32,
    retries: u32,
    dead: bool,
    report: Option<(u64, u8)>,
    blocked: u32,
    restarts: u32,
    rssi: Option<(u64, Option<i32>)>,
    known: Vec<(String, Option<String>)>,
    auto: bool,
    irq: Option<u32>,
    next_check: u64,
    missed: u32,
    #[cfg(feature = "pi5")]
    idle_wakes: (u64, u32),
}

fn firmware(name: &str) -> Option<&'static [u8]> {
    initrd::file(&format!("{}{name}", initrd::FIRMWARE_DIR))
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn nvram(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut boardrev = false;
    for line in text.split(|&c| c == b'\n') {
        let end = line.iter().position(|&c| c == b'#' || !(0x20..0x7f).contains(&c)).unwrap_or(line.len());
        let entry = line[..end].trim_ascii();
        let Some(eq) = entry.iter().position(|&c| c == b'=') else { continue };
        if eq == 0 || entry[..eq].contains(&b' ') || entry.starts_with(b"RAW1") {
            continue;
        }
        boardrev |= entry.starts_with(b"boardrev=");
        out.extend_from_slice(entry);
        out.push(0);
    }
    if !boardrev {
        out.extend_from_slice(b"boardrev=0xff\0");
    }
    out.resize((out.len() + 1).next_multiple_of(4), 0);
    let words = (out.len() / 4) as u32;
    out.extend_from_slice(&((!words << 16) | (words & 0xFFFF)).to_le_bytes());
    out
}

fn security(ies: &[u8], capability: u16) -> Security {
    let (mut rsn, mut wpa, mut psk, mut sae) = (false, false, false, false);
    let mut i = 0;
    while i + 2 <= ies.len() {
        let (id, len) = (ies[i], ies[i + 1] as usize);
        let Some(body) = ies.get(i + 2..i + 2 + len) else { break };
        match id {
            48 => {
                rsn = true;
                if body.len() >= 8 {
                    let pairwise = le16(body, 6) as usize;
                    let at = 8 + pairwise * 4;
                    if body.len() >= at + 2 {
                        let akms = le16(body, at) as usize;
                        for k in 0..akms {
                            match body.get(at + 2 + k * 4..at + 6 + k * 4) {
                                Some([0x00, 0x0F, 0xAC, 2 | 6]) => psk = true,
                                Some([0x00, 0x0F, 0xAC, 8]) => sae = true,
                                _ => {}
                            }
                        }
                    }
                }
            }
            221 if body.starts_with(&[0x00, 0x50, 0xF2, 0x01]) => wpa = true,
            _ => {}
        }
        i += 2 + len;
    }
    match (rsn, psk, sae) {
        (true, true, true) => Security::Wpa2Wpa3,
        (true, false, true) => Security::Wpa3,
        (true, _, _) => Security::Wpa2,
        _ if wpa => Security::Wpa,
        _ if capability & 0x10 != 0 => Security::Wep,
        _ => Security::Open,
    }
}

fn parse_bss(d: &[u8]) -> Option<Bss> {
    let b = d.get(12..)?;
    if b.len() < 128 {
        return None;
    }
    let length = (le32(b, 4) as usize).min(b.len());
    let ssid_len = (b[18] as usize).min(32);
    if ssid_len == 0 || b[19..19 + ssid_len].iter().all(|&c| c == 0) {
        return None;
    }
    let ssid = String::from_utf8_lossy(&b[19..19 + ssid_len]).to_string();
    let channel = if b[81] != 0 && b[88] != 0 { b[88] } else { le16(b, 72) as u8 };
    let (ie_off, ie_len) = (le16(b, 116) as usize, le32(b, 120) as usize);
    let ies = b.get(ie_off..(ie_off + ie_len).min(length)).unwrap_or(&[]);
    Some(Bss { ssid, rssi: le16(b, 78) as i16, channel, security: security(ies, le16(b, 16)) })
}

fn reason_text(kind: u32, status: u32, reason: u32) -> String {
    match (kind, status) {
        (E_SET_SSID, 3) => String::from("network not found"),
        (E_SET_SSID, 2) => String::from("the access point did not answer"),
        (E_SET_SSID, _) => format!("the access point refused to associate (status {status})"),
        (E_AUTH, _) => format!("authentication failed (status {status})"),
        (E_PSK_SUP, _) => format!("wrong password or the WPA handshake failed (status {status}, reason {reason})"),
        _ => format!("the access point disconnected us (reason {reason})"),
    }
}

impl Wifi {
    fn up(&mut self) -> Result<()> {
        let mut mask = [0u8; 16];
        for e in EVENTS {
            mask[e as usize / 8] |= 1 << (e % 8);
        }
        self.link.set_var("event_msgs", &mask)?;
        let _ = self.link.set_var_int("bus:txglom", 0);
        self.link.set_int(WLC_UP, 1)?;
        let _ = self.link.set_var_int("allmulti", 1);
        let _ = self.link.set_int(WLC_SET_PM, 0);
        Ok(())
    }

    fn load_clm(&mut self, blob: &[u8], chunk: usize) -> Result<()> {
        let mut off = 0;
        let mut flag: u16 = 2 | 1 << 12;
        loop {
            let n = (blob.len() - off).min(chunk);
            if off + n == blob.len() {
                flag |= 4;
            }
            let mut p = Vec::with_capacity(12 + n);
            p.extend_from_slice(&flag.to_le_bytes());
            p.extend_from_slice(&2u16.to_le_bytes());
            p.extend_from_slice(&(n as u32).to_le_bytes());
            p.extend_from_slice(&0u32.to_le_bytes());
            p.extend_from_slice(&blob[off..off + n]);
            if let Err(e) = self.link.set_var("clmload", &p) {
                let status = self.link.get_var("clmload_status", 4).map(|s| le32(&s, 0)).unwrap_or(u32::MAX);
                return Err(format!("{e} (clmload_status {status})"));
            }
            flag &= !2;
            off += n;
            if off >= blob.len() {
                return Ok(());
            }
        }
    }

    fn country(&mut self) -> Option<(String, i32, String)> {
        let c = self.link.get_var("country", 12).ok().filter(|c| c.len() >= 12)?;
        let text = |b: &[u8]| String::from_utf8_lossy(&b[..b.iter().position(|&x| x == 0).unwrap_or(b.len())]).into_owned();
        Some((text(&c[..4]), le32(&c, 4) as i32, text(&c[8..12])))
    }

    fn check_country(&mut self) {
        match self.country() {
            Some((asked, rev, code)) if !code.is_empty() && code != "#n" => println!("wifi: country {code} rev {rev} (asked for {asked})"),
            before => {
                let mut p = [0u8; 12];
                p[..2].copy_from_slice(b"XX");
                p[4..8].copy_from_slice(&(-1i32).to_le_bytes());
                p[8..10].copy_from_slice(b"XX");
                let set = self.link.set_var("country", &p);
                let after = self.country();
                println!("wifi: country was {before:?}, which allows no channels; setting the worldwide XX: {set:?}, now {after:?}");
            }
        }
    }

    fn tick(&mut self, now: u64) -> bool {
        let woken = WOKEN.swap(false, Ordering::Relaxed);
        let busy = self.link.more();
        if self.irq.is_some() && !woken && !busy && now < self.next_check {
            return false;
        }
        super::count_wake(if self.irq.is_none() { 2 } else if woken || busy { 0 } else { 1 });
        let frames = self.link.counts.frames;
        self.service();
        self.next_check = now.saturating_add(timer::us_to_ticks(CHECK_US));
        self.rearm(now, woken, busy, frames);
        self.link.more()
    }

    #[cfg(feature = "pi5")]
    fn start_irq(&mut self) {
        if sdio::slowed() {
            println!("wifi: polling the chip after a restart");
            return;
        }
        match self.link.bus.sd.interrupts(|| IRQS.load(Ordering::Relaxed)) {
            Some((id, how)) => {
                self.irq = Some(id);
                self.link.bus.sd.arm();
                println!("wifi: the chip interrupts on line {id} ({how})");
            }
            None => println!("wifi: no interrupt line found for the chip; polling it"),
        }
    }

    #[cfg(feature = "pi5")]
    fn stop_irq(&mut self, why: &str) {
        crate::irq::disable(crate::irq::Source::Wifi);
        crate::irq::set_wifi_line(u32::MAX);
        self.link.bus.sd.card_irq_off();
        self.irq = None;
        println!("wifi: {why}; polling the chip from now on");
    }

    #[cfg(feature = "pi5")]
    fn rearm(&mut self, now: u64, woken: bool, busy: bool, frames: u32) {
        if self.irq.is_none() || self.dead {
            return;
        }
        let read = self.link.counts.frames > frames;
        if !woken && !busy && read {
            self.missed += 1;
        }
        if woken && !read {
            if now.saturating_sub(self.idle_wakes.0) > timer::us_to_ticks(1_000_000) {
                self.idle_wakes = (now, 0);
            }
            self.idle_wakes.1 += 1;
        }
        if self.idle_wakes.1 > IDLE_WAKES_PER_SECOND {
            self.stop_irq("the chip's interrupt stays raised");
        } else if self.missed >= MISS_LIMIT && u64::from(self.missed) * 4 > IRQS.load(Ordering::Relaxed) {
            self.stop_irq("the chip's interrupts are not arriving");
        } else if !self.link.more() {
            self.link.bus.sd.arm();
        }
    }

    #[cfg(not(feature = "pi5"))]
    fn rearm(&mut self, _now: u64, _woken: bool, _busy: bool, _frames: u32) {}

    fn service(&mut self) {
        if self.dead {
            return;
        }
        if self.link.halted {
            self.restart("the chip stopped answering");
            return;
        }
        match self.link.poll() {
            Ok(()) => self.errors = 0,
            Err(e) => {
                self.errors += 1;
                if self.errors <= 3 {
                    println!("wifi: link error: {e}");
                }
                if self.link.halted || self.errors >= MAX_ERRORS {
                    self.restart(&e);
                    return;
                }
            }
        }
        while let Some(e) = self.link.events.pop_front() {
            self.handle(e);
        }
        self.flush();
        let now = timer::now();
        if let Some((at, n)) = self.report
            && now >= at
        {
            let c = self.link.counts;
            println!(
                "wifi: {} s after joining: data out {}, data in {}, events {}, control {}, combined {}, other {}, dropped {}, waits for credit {}, queued {}",
                [5, 20, 60][n as usize], c.data_out, c.data_in, c.events, c.control, c.glom, c.other, c.dropped, self.blocked, self.tx.len()
            );
            self.report = (n < 2).then(|| (now + timer::us_to_ticks([15, 40, 0][n as usize] * 1_000_000), n + 1));
        }
        if let Join::Joining { deadline, secure, link, keyed, .. } = self.join
            && now > deadline
        {
            let why = if secure && link && !keyed { "the WPA key exchange did not finish; check the password" } else { "timed out" };
            self.fail(String::from(why));
        }
        if let Scan::Running(deadline) = self.scan
            && now > deadline
        {
            self.scan = Scan::Done(Err(String::from("the scan timed out")));
        }
        if self.auto && !matches!(self.scan, Scan::Running(_)) {
            self.auto = false;
            self.join_known();
        }
        if let Some(at) = self.retry_at
            && now > at
        {
            self.retry_at = None;
            if let Some((ssid, password)) = self.wanted.clone() {
                if self.retries == 0 {
                    println!("wifi: reconnecting to {ssid}");
                }
                if let Err(e) = self.connect(&ssid, password.as_deref(), true) {
                    println!("wifi: {e}");
                }
            }
        }
    }

    fn set_link(&mut self, up: bool) {
        LINK.store(up, Ordering::Relaxed);
        if !up {
            self.tx.clear();
        }
    }

    fn show_chip_log(&mut self) {
        match self.link.bus.console() {
            Ok((flags, text)) => {
                println!("wifi: the chip's own log (flags {flags:#x}):");
                for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    println!("wifi: chip: {line}");
                }
            }
            Err(e) => println!("wifi: could not read the chip's own log: {e}"),
        }
    }

    fn fail(&mut self, why: String) {
        if !CONSOLE_SHOWN.swap(true, Ordering::Relaxed) {
            self.show_chip_log();
        }
        if !self.announce {
            self.wanted = None;
        } else if self.wanted.is_some() {
            if self.retries == 0 {
                println!("wifi: could not connect to {}: {why}; retrying every {} s", self.ssid, RETRY_US / 1_000_000);
            }
            self.retries += 1;
            self.retry_at = Some(timer::deadline_us(RETRY_US));
        }
        let _ = self.link.ioctl(WLC_DISASSOC, true, &[], 0);
        self.join = Join::Failed(why);
        self.set_link(false);
    }

    fn handle(&mut self, e: Event) {
        match e.kind {
            E_ESCAN_RESULT => {
                if !matches!(self.scan, Scan::Running(_)) {
                    return;
                }
                if e.status != STATUS_PARTIAL {
                    self.scan = Scan::Done(if e.status == 0 { Ok(()) } else { Err(format!("scan failed (status {})", e.status)) });
                } else if let Some(bss) = parse_bss(&e.data) {
                    match self.results.iter_mut().find(|b| b.ssid == bss.ssid) {
                        Some(b) if b.rssi >= bss.rssi => {}
                        Some(b) => *b = bss,
                        None => self.results.push(bss),
                    }
                }
                return;
            }
            E_LINK if e.flags & 1 == 0 && matches!(self.join, Join::Up) => {
                self.lost(e.reason);
                return;
            }
            E_DEAUTH_IND | E_DISASSOC_IND if matches!(self.join, Join::Up) => {
                self.lost(e.reason);
                return;
            }
            _ => {}
        }
        let Join::Joining { secure, joined, keyed, link, .. } = &mut self.join else { return };
        let failed = match e.kind {
            E_SET_SSID if e.status == 0 => {
                *joined = true;
                false
            }
            E_LINK if e.flags & 1 != 0 => {
                *link = true;
                false
            }
            E_PSK_SUP if e.status == SUP_KEYED => {
                *keyed = true;
                false
            }
            E_PSK_SUP => e.reason != 0 || e.status == SUP_TIMEOUT,
            E_SET_SSID | E_DEAUTH_IND | E_DISASSOC_IND => true,
            E_AUTH => e.status != 0,
            _ => false,
        };
        let done = *joined && *link && (*keyed || !*secure);
        if failed {
            self.fail(reason_text(e.kind, e.status, e.reason));
        } else if done {
            self.join = Join::Up;
            self.retries = 0;
            self.rssi = None;
            self.report = Some((timer::now() + timer::us_to_ticks(5_000_000), 0));
            self.set_link(true);
            self.remember();
            crate::health::save_soon();
            if self.announce {
                println!("wifi: connected to {} ({})", self.ssid, self.security.name());
            }
        }
    }

    fn lost(&mut self, reason: u32) {
        println!("wifi: disconnected from {} (reason {reason})", self.ssid);
        self.join = Join::Idle;
        self.set_link(false);
        if self.wanted.is_some() {
            self.retry_at = Some(timer::deadline_us(RELINK_US));
        }
    }

    fn flush(&mut self) {
        while self.tx.len() > TX_QUEUE {
            self.tx.pop_front();
        }
        while matches!(self.join, Join::Up) && !self.tx.is_empty() {
            if !self.link.can_send_data() {
                self.blocked += 1;
                break;
            }
            let Some(frame) = self.tx.pop_front() else { break };
            if let Err(e) = self.link.send_data(&frame) {
                println!("wifi: a frame was not sent: {e}");
                break;
            }
        }
    }

    fn restart(&mut self, why: &str) {
        self.set_link(false);
        self.join = Join::Idle;
        if self.restarts >= MAX_RESTARTS {
            println!("wifi: stopped: {why} (restarted {} times already)", self.restarts);
            self.dead = true;
            return;
        }
        println!("wifi: {why}; restarting the chip");
        crate::health::save_soon();
        #[cfg(feature = "pi5")]
        if self.irq.is_some() {
            crate::irq::disable(crate::irq::Source::Wifi);
            crate::irq::set_wifi_line(u32::MAX);
            sdio::quiet();
            self.irq = None;
        }
        sdio::slow_down();
        match bring_up() {
            Ok(mut fresh) => {
                fresh.restarts = self.restarts + 1;
                fresh.known = core::mem::take(&mut self.known);
                fresh.wanted = self.wanted.take();
                if let Some((ssid, password)) = fresh.wanted.clone()
                    && let Err(e) = fresh.connect(&ssid, password.as_deref(), true)
                {
                    println!("wifi: {e}");
                }
                *self = fresh;
                println!("wifi: the chip was restarted");
            }
            Err(e) => {
                println!("wifi: the restart failed: {e}");
                self.dead = true;
                *FAILURE.lock() = Some(e);
            }
        }
    }

    fn remember(&mut self) {
        let Some((ssid, password)) = self.wanted.clone() else { return };
        if ssid.contains(['\n', '\r']) {
            return;
        }
        let key = password.map(|p| if p.len() == 64 { p } else { hex(&crate::sha1::wpa_pmk(p.as_bytes(), ssid.as_bytes())) });
        if let Some(k) = &key {
            self.wanted = Some((ssid.clone(), Some(k.clone())));
        }
        let entry = (ssid, key);
        if self.known.first() == Some(&entry) {
            return;
        }
        self.known.retain(|k| k.0 != entry.0);
        self.known.insert(0, entry);
        self.known.truncate(MAX_KNOWN);
        save_known(&self.known);
    }

    fn join_known(&mut self) {
        if self.wanted.is_some() || !matches!(self.join, Join::Idle | Join::Failed(_)) {
            return;
        }
        let pick = self
            .known
            .iter()
            .filter_map(|k| self.results.iter().find(|b| b.ssid == k.0).map(|b| (b.rssi, k)))
            .max_by_key(|(rssi, _)| *rssi)
            .map(|(_, k)| k.clone())
            .or_else(|| self.known.first().cloned());
        let Some((ssid, key)) = pick else { return };
        println!("wifi: joining {ssid} (remembered)");
        if let Err(e) = self.connect(&ssid, key.as_deref(), true) {
            println!("wifi: {e}");
        }
    }

    fn scan(&mut self) -> Result<()> {
        if matches!(self.scan, Scan::Running(_)) {
            return Ok(());
        }
        let mut p = [0u8; 72];
        p[0..4].copy_from_slice(&1u32.to_le_bytes());
        p[4..6].copy_from_slice(&1u16.to_le_bytes());
        p[6..8].copy_from_slice(&0x4242u16.to_le_bytes());
        p[44..50].copy_from_slice(&[0xFF; 6]);
        p[50] = 2;
        p[52..68].copy_from_slice(&[0xFF; 16]);
        self.results.clear();
        self.link.set_var("escan", &p)?;
        self.scan = Scan::Running(timer::deadline_us(SCAN_TIMEOUT_US));
        Ok(())
    }

    fn leave(&mut self) {
        if !matches!(self.join, Join::Idle) {
            let _ = self.link.ioctl(WLC_DISASSOC, true, &[], 0);
            self.join = Join::Idle;
            self.set_link(false);
            let end = timer::deadline_us(100_000);
            while timer::now() < end {
                self.service();
            }
        }
    }

    fn connect(&mut self, ssid: &str, password: Option<&str>, announce: bool) -> Result<()> {
        if ssid.is_empty() || ssid.len() > 32 {
            return Err(String::from("the network name must be 1 to 32 bytes"));
        }
        let known = self.results.iter().find(|b| b.ssid == ssid).map(|b| b.security);
        let secure = match (known, password) {
            (Some(Security::Wep), _) => return Err(String::from("WEP networks are not supported")),
            (Some(Security::Wpa3), _) => return Err(String::from("WPA3-only networks are not supported")),
            (Some(Security::Open), _) | (None, None) => false,
            (Some(s), None) => return Err(format!("{ssid} uses {} and needs a password", s.name())),
            (_, Some(p)) if !(8..=63).contains(&p.len()) && !(p.len() == 64 && p.bytes().all(|c| c.is_ascii_hexdigit())) => {
                return Err(String::from("a WPA password has 8 to 63 characters (or 64 hex digits)"));
            }
            (_, Some(_)) => true,
        };
        self.retry_at = None;
        if !announce {
            self.retries = 0;
        }
        self.leave();
        self.security = if !secure {
            Security::Open
        } else if known == Some(Security::Wpa) {
            Security::Wpa
        } else {
            Security::Wpa2
        };
        if let (true, Some(p)) = (secure, password) {
            self.link.set_int(WLC_SET_WSEC, AES_TKIP)?;
            self.link.set_var_int("sup_wpa", 1)?;
            let _ = self.link.set_var_int("sup_wpa2_eapver", u32::MAX);
            let _ = self.link.set_var_int("sup_wpa_tmo", 2500);
            timer::delay_ms(2);
            let mut pmk = vec![0u8; PMK_SIZE];
            pmk[0..2].copy_from_slice(&(p.len() as u16).to_le_bytes());
            pmk[2..4].copy_from_slice(&(if p.len() == 64 { 0 } else { PASSPHRASE }).to_le_bytes());
            pmk[4..4 + p.len()].copy_from_slice(p.as_bytes());
            self.link.ioctl(WLC_SET_WSEC_PMK, true, &pmk, 0)?;
        } else {
            self.link.set_int(WLC_SET_WSEC, 0)?;
            let _ = self.link.set_var_int("sup_wpa", 0);
        }
        self.link.set_int(WLC_SET_INFRA, 1)?;
        self.link.set_int(WLC_SET_AUTH, 0)?;
        let auth = match (secure, self.security) {
            (false, _) => 0,
            (true, Security::Wpa) => WPA_PSK,
            _ => WPA2_PSK,
        };
        self.link.set_int(WLC_SET_WPA_AUTH, auth)?;
        let mut join = [0u8; 36];
        join[0..4].copy_from_slice(&(ssid.len() as u32).to_le_bytes());
        join[4..4 + ssid.len()].copy_from_slice(ssid.as_bytes());
        self.ssid = String::from(ssid);
        self.announce = announce;
        self.wanted = Some((String::from(ssid), password.map(String::from)));
        self.join = Join::Joining {
            secure,
            joined: false,
            keyed: false,
            link: false,
            deadline: timer::deadline_us(JOIN_TIMEOUT_US),
        };
        if let Err(e) = self.link.ioctl(WLC_SET_SSID, true, &join, 0) {
            self.join = Join::Failed(e.clone());
            return Err(e);
        }
        Ok(())
    }
}

fn bring_up() -> Result<Wifi> {
    let host = sdio::open().map_err(|e| format!("{e}"))?;
    let mut bus = Bus::attach(host)?;
    let (file, name, clm_chunk) = match bus.chip {
        chip::CHIP_43430 => ("brcmfmac43430-sdio", "CYW43438", CLM_CHUNK_43430),
        chip::CHIP_4345 => ("brcmfmac43455-sdio", "CYW43455", CLM_CHUNK),
        other => return Err(format!("chip {other:x} is not supported")),
    };
    let missing = |ext: &str| format!("/lib/firmware/{file}.{ext} is missing (copy bramble-firmware.cpio to the SD card)");
    let code = firmware(&format!("{file}.bin")).ok_or_else(|| missing("bin"))?;
    let nvram = nvram(firmware(&format!("{file}.txt")).ok_or_else(|| missing("txt"))?);
    println!("wifi: loading {file}.bin ({} bytes) and nvram ({} bytes)", code.len(), nvram.len());
    bus.download(code, &nvram)?;
    let ms = bus.start()?;
    println!("wifi: firmware started, F2 ready after {ms} ms");
    let mut link = Sdpcm::new(bus);
    let mac = link.get_var("cur_etheraddr", 6)?;
    let mut mac_bytes = [0u8; 6];
    mac_bytes.copy_from_slice(mac.get(..6).ok_or("short MAC address")?);
    let version = link.get_var("ver", 256).unwrap_or_default();
    let version = String::from_utf8_lossy(&version[..version.iter().position(|&c| c == 0 || c == b'\n').unwrap_or(version.len())])
        .trim()
        .to_string();
    println!("wifi: {version}");
    let mut wifi = Wifi {
        link,
        chip: name,
        firmware: version,
        ssid: String::new(),
        security: Security::Open,
        join: Join::Idle,
        announce: false,
        wanted: None,
        retry_at: None,
        scan: Scan::Idle,
        results: Vec::new(),
        tx: VecDeque::new(),
        errors: 0,
        retries: 0,
        dead: false,
        report: None,
        blocked: 0,
        restarts: 0,
        rssi: None,
        known: Vec::new(),
        auto: false,
        irq: None,
        next_check: 0,
        missed: 0,
        #[cfg(feature = "pi5")]
        idle_wakes: (0, 0),
    };
    match firmware(&format!("{file}.clm_blob")) {
        Some(blob) => match wifi.load_clm(blob, clm_chunk) {
            Ok(()) => println!("wifi: CLM blob loaded ({} bytes in pieces of {clm_chunk})", blob.len()),
            Err(e) => {
                println!("wifi: could not load the CLM blob: {e}");
                wifi.show_chip_log();
            }
        },
        None => println!("wifi: no CLM blob, some channels may be missing"),
    }
    wifi.check_country();
    wifi.up()?;
    #[cfg(feature = "pi5")]
    wifi.start_irq();
    MAC.store(mac_bytes.iter().fold(0u64, |a, &b| a << 8 | b as u64), Ordering::Relaxed);
    println!("wifi: wlan0 up, MAC {}", format_mac(mac_bytes));
    Ok(wifi)
}

fn config() -> Option<(String, Option<String>)> {
    let text = core::str::from_utf8(initrd::file("wifi.conf")?).ok()?;
    let (mut ssid, mut password) = (None, None);
    for line in text.lines() {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        let value = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(value);
        match key.trim() {
            "ssid" => ssid = Some(String::from(value)),
            "psk" | "password" if !value.is_empty() => password = Some(String::from(value)),
            _ => {}
        }
    }
    Some((ssid?, password))
}

pub fn init() {
    let start = timer::now();
    #[cfg_attr(not(feature = "pi5"), allow(unused_mut))]
    let mut result = bring_up();
    #[cfg(feature = "pi5")]
    if let Err(e) = &result
        && sdio::tried_fast()
        && !sdio::slowed()
    {
        println!("wifi: {e}; starting again at 25 MHz without DMA");
        sdio::slow_down();
        result = bring_up();
    }
    match result {
        Ok(mut wifi) => {
            if let Some((ssid, password)) = config() {
                println!("wifi: connecting to {ssid} (from wifi.conf)");
                if let Err(e) = wifi.connect(&ssid, password.as_deref(), true) {
                    println!("wifi: {e}");
                }
            }
            if let Some(mut slot) = WIFI.take() {
                *slot = Some(wifi);
            }
            net::register(Box::new(Wlan));
            println!("wifi: ready in {} ms", timer::ticks_to_us(timer::now() - start) / 1000);
        }
        Err(e) => {
            println!("wifi: {e}");
            println!("wifi: Wi-Fi is off");
            *FAILURE.lock() = Some(e);
        }
    }
}

fn with<R>(f: impl FnOnce(&mut Wifi) -> R) -> core::result::Result<R, String> {
    let mut slot = WIFI.take().ok_or("the Wi-Fi driver is busy")?;
    let wifi = slot.as_mut().ok_or_else(|| unavailable().unwrap_or_default())?;
    if wifi.dead {
        return Err(String::from("the Wi-Fi chip stopped answering; reboot to retry"));
    }
    Ok(f(wifi))
}

fn unavailable() -> Option<String> {
    if WIFI.take().is_some_and(|slot| slot.is_some()) {
        return None;
    }
    Some(FAILURE.lock().clone().unwrap_or_else(|| String::from("Wi-Fi did not start")))
}

pub fn status() -> core::result::Result<Status, String> {
    with(|w| {
        w.service();
        let state = match &w.join {
            Join::Idle => String::from("disconnected"),
            Join::Joining { .. } => format!("connecting to {}", w.ssid),
            Join::Up => format!("connected to {} ({})", w.ssid, w.security.name()),
            Join::Failed(why) => format!("could not connect to {}: {why}", w.ssid),
        };
        let now = timer::now();
        let rssi = match (&w.join, w.rssi) {
            (Join::Up, Some((at, v))) if now < at => v,
            (Join::Up, _) => {
                let v = w.link.ioctl(WLC_GET_RSSI, false, &[0; 10], 10).ok().filter(|r| r.len() >= 4).map(|r| le32(&r, 0) as i32);
                w.rssi = Some((now + timer::us_to_ticks(RSSI_EVERY_US), v));
                v
            }
            _ => None,
        };
        let m = MAC.load(Ordering::Relaxed);
        let mac = core::array::from_fn(|i| (m >> (8 * (5 - i))) as u8);
        let network = matches!(w.join, Join::Up).then(|| w.ssid.clone());
        let joining = matches!(w.join, Join::Joining { .. }).then(|| w.ssid.clone());
        Status { chip: w.chip, firmware: w.firmware.clone(), mac, state, rssi, network, joining }
    })
}

pub fn traffic() -> Option<String> {
    with(|w| {
        let c = w.link.counts;
        let per = if c.frames > 0 { timer::ticks_to_us(c.read_ticks) / c.frames as u64 } else { 0 };
        let wakes = match w.irq {
            Some(line) => format!("interrupts {} on line {line} ({} missed)", IRQS.load(Ordering::Relaxed), w.missed),
            None => String::from("polled"),
        };
        format!(
            "traffic: in {} frames ({} KB, {} us each on the bus, {} in one read, {} with an announced length, {} gaps in sequence), data in {}, data out {}, events {}, combined {} ({} parts, {} bad), dropped {}, read errors {}, waits for credit {}, queued {}, {wakes}\nframe sizes: {} up to 64 bytes, {} up to 512, {} up to 1024, {} larger; {}",
            c.frames,
            c.bytes >> 10,
            per,
            c.single,
            c.hinted,
            c.gaps,
            c.data_in,
            c.data_out,
            c.events,
            c.glom,
            c.glom_frames,
            c.glom_bad,
            c.dropped,
            c.errors,
            w.blocked,
            w.tx.len(),
            c.sizes[0],
            c.sizes[1],
            c.sizes[2],
            c.sizes[3],
            settings(w)
        )
    })
    .ok()
}

fn settings(w: &Wifi) -> String {
    #[cfg(feature = "pi5")]
    let how = w.link.bus.sd.dma_state();
    #[cfg(not(feature = "pi5"))]
    let how = "programmed I/O";
    format!("bus at {} MHz by {how}, frames read by {}", w.link.bus.sd.clock() / 1_000_000, sdpcm::read_mode())
}

pub fn tune(args: &[&str]) -> core::result::Result<String, String> {
    let on = |s: &str| match s {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("expected on or off, not {s}")),
    };
    match args {
        [] => {}
        ["guess", v] => sdpcm::set_guess(on(v)?),
        #[cfg(feature = "pi5")]
        ["dma", v] => sdio::pause_dma(!on(v)?),
        ["reset"] => with(|w| w.link.counts = Default::default())?,
        ["log"] => {
            return with(|w| match w.link.bus.console() {
                Ok((flags, text)) => {
                    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
                    format!("the chip's own log (flags {flags:#x}):\n{}", lines.join("\n"))
                }
                Err(e) => format!("could not read the chip's own log: {e}"),
            });
        }
        _ => return Err(String::from("expected dma on|off, guess on|off, reset or log")),
    }
    with(|w| settings(w))
}

#[cfg(feature = "pi5")]
pub fn on_irq() {
    sdio::quiet();
    WOKEN.store(true, Ordering::Relaxed);
    IRQS.fetch_add(1, Ordering::Relaxed);
}

pub fn scan_start() -> core::result::Result<(), String> {
    with(|w| w.scan())?
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn parse_known(text: &str) -> Vec<(String, Option<String>)> {
    let mut known: Vec<(String, Option<String>)> = Vec::new();
    for line in text.lines() {
        match line.split_once('=') {
            Some(("ssid", v)) if !v.is_empty() && v.len() <= 32 => known.push((String::from(v), None)),
            Some(("psk", v)) if v.len() == 64 && v.bytes().all(|c| c.is_ascii_hexdigit()) => {
                if let Some(k) = known.last_mut() {
                    k.1 = Some(String::from(v));
                }
            }
            _ => {}
        }
    }
    known.truncate(MAX_KNOWN);
    known
}

fn save_known(known: &[(String, Option<String>)]) {
    let mut text = String::new();
    for (ssid, key) in known {
        text += &format!("ssid={ssid}\n");
        if let Some(k) = key {
            text += &format!("psk={k}\n");
        }
    }
    let saved = crate::vfs::with(|v| v.can_save() && v.save(KNOWN_FILE, text.as_bytes()).is_ok()).unwrap_or(false);
    if !saved {
        println!("wifi: could not save the remembered networks");
    }
}

pub fn autojoin() {
    let saved = crate::vfs::with(|v| v.load_saved(KNOWN_FILE, |d| core::str::from_utf8(d).is_ok())).flatten();
    let _ = with(|w| {
        if let Some(d) = saved {
            w.known = parse_known(core::str::from_utf8(&d).unwrap_or(""));
        }
        if w.known.is_empty() || w.wanted.is_some() {
            return;
        }
        println!("wifi: looking for {} remembered network(s)", w.known.len());
        w.auto = true;
        if w.scan().is_err() {
            w.auto = false;
            w.join_known();
        }
    });
}

pub fn known() -> Vec<String> {
    with(|w| w.known.iter().map(|k| k.0.clone()).collect()).unwrap_or_default()
}

pub fn forget(ssid: &str) -> core::result::Result<bool, String> {
    with(|w| {
        let before = w.known.len();
        w.known.retain(|k| k.0 != ssid);
        if w.known.len() == before {
            return false;
        }
        save_known(&w.known);
        true
    })
}

pub fn scan_poll() -> Option<core::result::Result<Vec<Bss>, String>> {
    let r = with(|w| {
        w.service();
        match &w.scan {
            Scan::Running(_) => None,
            Scan::Idle => Some(Err(String::from("no scan is running"))),
            Scan::Done(Err(e)) => Some(Err(e.clone())),
            Scan::Done(Ok(())) => {
                w.results.sort_by_key(|b| core::cmp::Reverse(b.rssi));
                Some(Ok(w.results.clone()))
            }
        }
    });
    r.unwrap_or_else(|e| Some(Err(e)))
}

pub fn connect(ssid: &str, password: Option<&str>) -> core::result::Result<(), String> {
    with(|w| w.connect(ssid, password, false))?
}

pub fn join_poll() -> Option<core::result::Result<(), String>> {
    let r = with(|w| {
        w.service();
        match &w.join {
            Join::Joining { .. } => None,
            Join::Up => Some(Ok(())),
            Join::Failed(why) => Some(Err(why.clone())),
            Join::Idle => Some(Err(String::from("the connection was dropped"))),
        }
    });
    r.unwrap_or_else(|e| Some(Err(e)))
}

pub fn disconnect() -> core::result::Result<(), String> {
    with(|w| {
        w.wanted = None;
        w.retry_at = None;
        w.leave();
        w.join = Join::Idle;
    })
}

struct Wlan;

impl net::Device for Wlan {
    fn name(&self) -> &str {
        "wlan0"
    }

    fn mac(&self) -> [u8; 6] {
        let m = MAC.load(Ordering::Relaxed);
        core::array::from_fn(|i| (m >> (8 * (5 - i))) as u8)
    }

    fn link_up(&self) -> bool {
        LINK.load(Ordering::Relaxed)
    }

    fn transmit(&mut self, frame: &[u8]) -> bool {
        with(|w| {
            if !matches!(w.join, Join::Up) || frame.len() > 1600 {
                return false;
            }
            w.tx.push_back(frame.to_vec());
            w.flush();
            true
        })
        .unwrap_or(false)
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        with(|w| w.link.rx.pop_front()).ok().flatten()
    }

    fn poll(&mut self, now: u64) {
        let more = with(|w| w.tick(now));
        MORE.store(more.unwrap_or(false), Ordering::Relaxed);
    }

    fn next_wake(&self, now: u64) -> u64 {
        if MORE.load(Ordering::Relaxed) || WOKEN.load(Ordering::Relaxed) { now } else { now.saturating_add(timer::us_to_ticks(CHECK_US)) }
    }

    fn quiet(&self, now: u64) -> bool {
        let Some(slot) = WIFI.take() else { return false };
        match slot.as_ref() {
            None => true,
            Some(w) => w.dead || (w.irq.is_some() && !WOKEN.load(Ordering::Relaxed) && !w.link.more() && now < w.next_check && w.link.rx.is_empty()),
        }
    }
}
