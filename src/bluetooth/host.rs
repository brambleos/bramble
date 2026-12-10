use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::att::{self, Discovery, Gatt};
use super::bond::{Bond, Kind};
use super::crypto::{self, Drbg};
use super::hci::{self, Addr, Event};
use super::hid::{self, Decoder, Report};
use super::l2cap::{self, Reassembly, Signal, Signalling};
use super::smp::{self, Pairing};

const RESET_TIMEOUT: u64 = 300_000;
const RESET_TRIES: u8 = 2;
const COMMAND_TIMEOUT: u64 = 2_000_000;
const MINIDRIVER_WAIT: u64 = 50_000;
const LAUNCH_WAIT: u64 = 250_000;
const DISCOVERY: u64 = 10_240_000;
const INQUIRY_LENGTH: u8 = 8;
const LE_CONNECT_TIMEOUT: u64 = 10_000_000;
const ATTEMPT_TIMEOUT: u64 = 60_000_000;
const NAME_TIMEOUT: u64 = 6_000_000;
const FORGET_AFTER: u64 = 120_000_000;
const CLASS: u32 = 0x000104;
const IO_DISPLAY_YES_NO: u8 = 0x01;
const IO_NONE: u8 = 0x03;
const AUTH_MITM_GENERAL_BONDING: u8 = 0x05;
const ROLE_STAY: u8 = 0x01;
const REASON_USER: u8 = 0x13;
const REASON_POWER_OFF: u8 = 0x15;
const REASON_UNACCEPTABLE: u8 = 0x0F;
const REASON_PAIRING_NOT_ALLOWED: u8 = 0x18;
const PACKET_TYPES: u16 = 0xCC18;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Phase {
    Off,
    Starting,
    Patching,
    Configuring,
    Ready,
    Absent,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Prompt {
    Type(Addr, String),
    Enter(Addr),
    Compare(Addr, u32),
}

impl Prompt {
    pub fn addr(&self) -> Addr {
        match self {
            Prompt::Type(a, _) | Prompt::Enter(a) | Prompt::Compare(a, _) => *a,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer {
    Passkey(u32),
    Confirm(bool),
}

#[derive(Debug, PartialEq)]
pub enum Note {
    Ready,
    NoController,
    Saved(Bond),
    Removed(Addr, u32),
    Key(u8, bool, u8),
    Modifiers(u8),
    Mouse(u8, i32, i32, i32),
    Release,
    Log(String),
}

#[derive(Clone, Debug)]
pub struct Device {
    pub addr: Addr,
    pub le: bool,
    pub random: bool,
    pub name: String,
    pub kind: Kind,
    pub hid: bool,
    pub rssi: Option<i8>,
    pub mode: u8,
    pub seen: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub addr: Addr,
    pub name: String,
    pub kind: Kind,
    pub paired: bool,
    pub connected: bool,
    pub busy: bool,
    pub le: bool,
    pub rssi: Option<i8>,
}

struct Attempt {
    addr: Addr,
    owner: u32,
    le: bool,
    deadline: u64,
}

struct Link {
    handle: u16,
    addr: Addr,
    le: bool,
    random: bool,
    ours: bool,
    encrypted: bool,
    ready: bool,
    peer_io: u8,
    smp: Option<Pairing>,
    gatt: Option<Discovery>,
    inputs: Vec<att::Input>,
    decoder: Decoder,
    keys: [u8; 8],
    boot: bool,
}

impl Link {
    fn new(handle: u16, addr: Addr, le: bool, random: bool, ours: bool) -> Link {
        Link {
            handle,
            addr,
            le,
            random,
            ours,
            encrypted: false,
            ready: false,
            peer_io: IO_NONE,
            smp: None,
            gatt: None,
            inputs: Vec::new(),
            decoder: Decoder::default(),
            keys: [0; 8],
            boot: false,
        }
    }
}

pub struct Host {
    phase: Phase,
    framer: hci::Framer,
    tx: Vec<Vec<u8>>,
    notes: Vec<Note>,
    cmds: VecDeque<Vec<u8>>,
    pending: Option<(u16, u64)>,
    hold: u64,
    resets: u8,
    patch: Option<Vec<u8>>,
    patched: bool,
    pub addr: Addr,
    pub version: (u8, u16, u16),
    pub firmware: String,
    acl_len: usize,
    acl_free: u16,
    le_len: usize,
    le_free: u16,
    le_shared: bool,
    acl_queue: VecDeque<(u16, Vec<u8>)>,
    in_flight: BTreeMap<u16, u16>,
    reasm: Reassembly,
    sig: Signalling,
    links: Vec<Link>,
    devices: Vec<Device>,
    bonds: Vec<Bond>,
    powered: bool,
    discover_until: u64,
    inquiring: bool,
    names: VecDeque<Addr>,
    naming: Option<(Addr, u64)>,
    le_scan: bool,
    le_connecting: Option<(Addr, u64)>,
    attempt: Option<Attempt>,
    prompt: Option<Prompt>,
    message: Option<(Addr, String)>,
    rng: Drbg,
    now: u64,
}

fn le16(b: &[u8], at: usize) -> u16 {
    l2cap::u16_at(b, at)
}

fn hid_kind(d: &Decoder) -> Kind {
    match (d.keyboard.is_some(), d.mouse.is_some()) {
        (true, true) => Kind::Combo,
        (true, false) => Kind::Keyboard,
        (false, true) => Kind::Mouse,
        _ => Kind::Other,
    }
}

impl Host {
    pub fn new(seed: &[u8], patch: Option<Vec<u8>>) -> Host {
        Host {
            phase: Phase::Off,
            framer: hci::Framer::default(),
            tx: Vec::new(),
            notes: Vec::new(),
            cmds: VecDeque::new(),
            pending: None,
            hold: 0,
            resets: 0,
            patch,
            patched: false,
            addr: Addr::default(),
            version: (0, 0, 0),
            firmware: String::new(),
            acl_len: 27,
            acl_free: 0,
            le_len: 27,
            le_free: 0,
            le_shared: true,
            acl_queue: VecDeque::new(),
            in_flight: BTreeMap::new(),
            reasm: Reassembly::default(),
            sig: Signalling::default(),
            links: Vec::new(),
            devices: Vec::new(),
            bonds: Vec::new(),
            powered: true,
            discover_until: 0,
            inquiring: false,
            names: VecDeque::new(),
            naming: None,
            le_scan: false,
            le_connecting: None,
            attempt: None,
            prompt: None,
            message: None,
            rng: Drbg::new(seed),
            now: 0,
        }
    }

    pub fn start(&mut self, now: u64, settle: u64) {
        self.now = now;
        self.phase = Phase::Starting;
        self.framer.reset();
        self.cmds.clear();
        self.acl_queue.clear();
        self.in_flight.clear();
        self.pending = None;
        self.hold = now + settle;
        self.resets = 0;
        self.links.clear();
        self.sig = Signalling::default();
        self.reasm = Reassembly::default();
        self.inquiring = false;
        self.naming = None;
        self.le_scan = false;
        self.le_connecting = None;
        self.attempt = None;
        self.prompt = None;
        self.cmd(hci::RESET, &[]);
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn ready(&self) -> bool {
        self.phase == Phase::Ready
    }

    pub fn powered(&self) -> bool {
        self.powered
    }

    pub fn discovering(&self) -> bool {
        self.ready() && self.powered && self.now < self.discover_until
    }

    pub fn prompt(&self) -> Option<&Prompt> {
        self.prompt.as_ref()
    }

    pub fn active(&self) -> bool {
        !self.links.is_empty() || self.attempt.is_some() || self.discovering() || self.le_scan || self.le_connecting.is_some() || self.naming.is_some() || self.pending.is_some()
    }

    pub fn attempt_owner(&self) -> Option<u32> {
        self.attempt.as_ref().map(|a| a.owner)
    }

    pub fn message(&self) -> Option<&(Addr, String)> {
        self.message.as_ref()
    }

    pub fn bonds(&self) -> &[Bond] {
        &self.bonds
    }

    pub fn take_tx(&mut self) -> Vec<Vec<u8>> {
        core::mem::take(&mut self.tx)
    }

    pub fn take_notes(&mut self) -> Vec<Note> {
        core::mem::take(&mut self.notes)
    }

    pub fn dropped(&self) -> usize {
        self.framer.dropped
    }

    fn log(&mut self, s: String) {
        self.notes.push(Note::Log(s));
    }

    fn cmd(&mut self, op: u16, params: &[u8]) {
        self.cmds.push_back(hci::command(op, params));
    }

    fn fail(&mut self, addr: Addr, why: String) {
        self.log(format!("{addr}: {why}"));
        self.message = Some((addr, why));
        if self.attempt.as_ref().is_some_and(|a| a.addr == addr) {
            self.attempt = None;
        }
        if self.prompt.as_ref().is_some_and(|p| p.addr() == addr) {
            self.prompt = None;
        }
    }

    fn succeed(&mut self, addr: Addr) {
        if self.attempt.as_ref().is_some_and(|a| a.addr == addr) {
            self.attempt = None;
        }
        if self.prompt.as_ref().is_some_and(|p| p.addr() == addr) {
            self.prompt = None;
        }
        if self.message.as_ref().is_some_and(|m| m.0 == addr) {
            self.message = None;
        }
    }

    pub fn add_bond(&mut self, bond: Bond) {
        self.bonds.retain(|b| b.addr != bond.addr);
        self.bonds.push(bond);
    }

    fn bond_index(&self, addr: Addr) -> Option<usize> {
        self.bonds.iter().position(|b| b.addr == addr).or_else(|| {
            let wire = addr.0;
            self.bonds.iter().position(|b| b.le && b.irk.is_some_and(|k| crypto::resolves(&k, &wire)))
        })
    }

    fn bond(&self, addr: Addr) -> Option<&Bond> {
        self.bond_index(addr).map(|i| &self.bonds[i])
    }

    fn link_index(&self, handle: u16) -> Option<usize> {
        self.links.iter().position(|l| l.handle == handle)
    }

    fn connected(&self, addr: Addr) -> bool {
        let bonded = self.bond(addr).map(|b| b.addr);
        self.links.iter().any(|l| l.addr == addr || bonded.is_some_and(|b| self.bond(l.addr).is_some_and(|lb| lb.addr == b)))
    }

    fn device(&mut self, addr: Addr) -> &mut Device {
        let i = match self.devices.iter().position(|d| d.addr == addr) {
            Some(i) => i,
            None => {
                self.devices.push(Device { addr, le: false, random: false, name: String::new(), kind: Kind::Other, hid: false, rssi: None, mode: 1, seen: self.now });
                self.devices.len() - 1
            }
        };
        &mut self.devices[i]
    }

    pub fn views(&self, owner: u32) -> Vec<View> {
        let mut out = Vec::new();
        for b in self.bonds.iter().filter(|b| b.owner == owner) {
            let busy = self.attempt.as_ref().is_some_and(|a| a.addr == b.addr) || self.le_connecting.is_some_and(|c| self.bond(c.0).is_some_and(|x| x.addr == b.addr));
            let ready = self.links.iter().any(|l| l.ready && (l.addr == b.addr || self.bond(l.addr).is_some_and(|x| x.addr == b.addr)));
            out.push(View { addr: b.addr, name: b.name.clone(), kind: b.kind, paired: true, connected: ready, busy: busy && !ready, le: b.le, rssi: None });
        }
        for d in &self.devices {
            if self.bond(d.addr).is_some() || self.now.saturating_sub(d.seen) > FORGET_AFTER || (d.name.is_empty() && !d.hid) {
                continue;
            }
            let busy = self.attempt.as_ref().is_some_and(|a| a.addr == d.addr);
            out.push(View { addr: d.addr, name: d.name.clone(), kind: d.kind, paired: false, connected: false, busy, le: d.le, rssi: d.rssi });
        }
        out
    }

    pub fn set_power(&mut self, on: bool) {
        if self.powered == on {
            return;
        }
        self.powered = on;
        if !self.ready() {
            return;
        }
        if on {
            self.cmd(hci::WRITE_SCAN_ENABLE, &[0x02]);
            return;
        }
        self.discover_until = 0;
        if self.inquiring {
            self.cmd(hci::INQUIRY_CANCEL, &[]);
        }
        if self.le_connecting.is_some() {
            self.cmd(hci::LE_CREATE_CONNECTION_CANCEL, &[]);
        }
        let handles: Vec<u16> = self.links.iter().map(|l| l.handle).collect();
        for h in handles {
            let mut p = h.to_le_bytes().to_vec();
            p.push(REASON_POWER_OFF);
            self.cmd(hci::DISCONNECT, &p);
        }
        self.cmd(hci::WRITE_SCAN_ENABLE, &[0x00]);
        self.attempt = None;
        self.prompt = None;
        self.names.clear();
    }

    pub fn discover(&mut self, now: u64) -> Result<(), String> {
        self.now = now;
        if !self.ready() {
            return Err(String::from("no Bluetooth controller"));
        }
        if !self.powered {
            return Err(String::from("Bluetooth is off"));
        }
        self.discover_until = now + DISCOVERY;
        if !self.inquiring && self.naming.is_none() && self.attempt.is_none() {
            self.inquiring = true;
            let mut p = hci::GIAC.to_vec();
            p.extend_from_slice(&[INQUIRY_LENGTH, 0]);
            self.cmd(hci::INQUIRY, &p);
        }
        Ok(())
    }

    pub fn connect(&mut self, addr: Addr, owner: u32, now: u64) -> Result<(), String> {
        self.now = now;
        if !self.ready() {
            return Err(String::from("no Bluetooth controller"));
        }
        if !self.powered {
            return Err(String::from("Bluetooth is off"));
        }
        if self.links.iter().any(|l| l.ready && l.addr == addr) {
            return Ok(());
        }
        if let Some(a) = &self.attempt {
            return if a.addr == addr { Ok(()) } else { Err(String::from("another device is connecting")) };
        }
        let (le, random, mode) = match (self.bond(addr), self.devices.iter().find(|d| d.addr == addr)) {
            (_, Some(d)) => (d.le, d.random, d.mode),
            (Some(b), None) => (b.le, b.random, 1),
            (None, None) => return Err(String::from("no such device nearby")),
        };
        if let Some(b) = self.bond(addr)
            && b.owner != owner
        {
            return Err(String::from("this device belongs to another user"));
        }
        self.message = None;
        self.attempt = Some(Attempt { addr, owner, le, deadline: now + ATTEMPT_TIMEOUT });
        if let Some(l) = self.links.iter().find(|l| l.addr == addr) {
            let h = l.handle;
            if !l.le && l.encrypted {
                self.open_hid(h);
            }
            return Ok(());
        }
        if le {
            self.le_connect(addr, random);
        } else {
            if self.inquiring {
                self.cmd(hci::INQUIRY_CANCEL, &[]);
            }
            let mut p = addr.wire().to_vec();
            p.extend_from_slice(&PACKET_TYPES.to_le_bytes());
            p.extend_from_slice(&[mode, 0, 0, 0, 1]);
            self.cmd(hci::CREATE_CONNECTION, &p);
        }
        Ok(())
    }

    fn le_connect(&mut self, addr: Addr, random: bool) {
        if self.le_connecting.is_some() {
            return;
        }
        if self.le_scan {
            self.le_scan = false;
            self.cmd(hci::LE_SET_SCAN_ENABLE, &[0, 0]);
        }
        let mut p = vec![0x60, 0x00, 0x30, 0x00, 0x00, random as u8];
        p.extend_from_slice(&addr.wire());
        p.push(0x00);
        for v in [0x0006u16, 0x000C, 0x0000, 0x00C8, 0x0000, 0x0000] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        self.le_connecting = Some((addr, self.now + LE_CONNECT_TIMEOUT));
        self.cmd(hci::LE_CREATE_CONNECTION, &p);
    }

    pub fn disconnect(&mut self, addr: Addr) {
        if self.attempt.as_ref().is_some_and(|a| a.addr == addr) {
            self.attempt = None;
            self.prompt = None;
            if self.le_connecting.is_some_and(|c| c.0 == addr) {
                self.cmd(hci::LE_CREATE_CONNECTION_CANCEL, &[]);
            }
        }
        let handles: Vec<u16> = self.links.iter().filter(|l| l.addr == addr || self.bond(l.addr).is_some_and(|b| b.addr == addr)).map(|l| l.handle).collect();
        for h in handles {
            let mut p = h.to_le_bytes().to_vec();
            p.push(REASON_USER);
            self.cmd(hci::DISCONNECT, &p);
        }
    }

    pub fn forget(&mut self, addr: Addr, owner: u32) -> Result<(), String> {
        let Some(i) = self.bond_index(addr) else { return Err(String::from("that device is not paired")) };
        if self.bonds[i].owner != owner {
            return Err(String::from("this device belongs to another user"));
        }
        let interrupt = self.links.iter().find(|l| l.addr == addr && !l.le).and_then(|l| self.sig.find(l.handle, l2cap::PSM_HID_CONTROL).map(|c| (l.handle, c.remote)));
        if let Some((h, remote)) = interrupt {
            self.send(h, remote, &[hid::CONTROL_UNPLUG]);
        }
        self.disconnect(addr);
        let b = self.bonds.remove(i);
        self.notes.push(Note::Removed(b.addr, b.owner));
        Ok(())
    }

    pub fn answer(&mut self, answer: Answer) -> Result<(), String> {
        let Some(prompt) = self.prompt.clone() else { return Err(String::from("nothing is waiting for an answer")) };
        let addr = prompt.addr();
        let le_link = self.links.iter().position(|l| l.le && l.addr == addr && l.smp.is_some());
        match (prompt, answer, le_link) {
            (Prompt::Compare(..), Answer::Confirm(yes), Some(i)) => {
                let outs = self.links[i].smp.as_mut().map(|p| p.compare(yes)).unwrap_or_default();
                self.prompt = None;
                let h = self.links[i].handle;
                self.smp_out(h, outs);
            }
            (Prompt::Compare(..), Answer::Confirm(yes), None) => {
                self.prompt = None;
                self.cmd(if yes { hci::USER_CONFIRM_REPLY } else { hci::USER_CONFIRM_NEGATIVE }, &addr.wire());
            }
            (Prompt::Enter(_), Answer::Passkey(_) | Answer::Confirm(false), Some(i)) => {
                let v = match answer {
                    Answer::Passkey(v) => Some(v),
                    Answer::Confirm(_) => None,
                };
                let outs = self.links[i].smp.as_mut().map(|p| p.passkey(v, &mut self.rng)).unwrap_or_default();
                self.prompt = None;
                let h = self.links[i].handle;
                self.smp_out(h, outs);
            }
            (Prompt::Enter(_), Answer::Passkey(v), None) => {
                self.prompt = None;
                let mut p = addr.wire().to_vec();
                p.extend_from_slice(&v.to_le_bytes());
                self.cmd(hci::USER_PASSKEY_REPLY, &p);
            }
            (Prompt::Enter(_), Answer::Confirm(false), None) => {
                self.prompt = None;
                self.cmd(hci::USER_PASSKEY_NEGATIVE, &addr.wire());
            }
            (Prompt::Type(..), Answer::Confirm(false), _) => {
                self.prompt = None;
                self.disconnect(addr);
                self.fail(addr, String::from("pairing cancelled"));
            }
            _ => return Err(String::from("that answer does not fit the question")),
        }
        Ok(())
    }

    fn send(&mut self, handle: u16, cid: u16, payload: &[u8]) {
        let le = self.links.iter().find(|l| l.handle == handle).is_some_and(|l| l.le);
        let size = if le && !self.le_shared { self.le_len } else { self.acl_len };
        let pdu = l2cap::frame(cid, payload);
        for (i, part) in l2cap::fragments(&pdu, size).into_iter().enumerate() {
            self.acl_queue.push_back((handle, hci::acl(handle, i == 0, le, part)));
        }
    }

    fn signal(&mut self, out: Vec<Signal>) {
        for s in out {
            match s {
                Signal::Send(h, data) => {
                    let le = self.links.iter().find(|l| l.handle == h).is_some_and(|l| l.le);
                    self.send(h, if le { l2cap::CID_LE_SIGNALLING } else { l2cap::CID_SIGNALLING }, &data);
                }
                Signal::Opened(h, psm) => self.channel_opened(h, psm),
                Signal::Closed(h, psm) => {
                    if let Some(i) = self.link_index(h) {
                        let addr = self.links[i].addr;
                        if self.links[i].ours && !self.links[i].ready && self.attempt.as_ref().is_some_and(|a| a.addr == addr) {
                            self.fail(addr, format!("the device closed its HID channel {psm:#x}"));
                        }
                    }
                }
                Signal::ParamUpdate(h, p) => {
                    let mut params = h.to_le_bytes().to_vec();
                    for v in p {
                        params.extend_from_slice(&v.to_le_bytes());
                    }
                    params.extend_from_slice(&[0, 0, 0, 0]);
                    self.cmd(hci::LE_CONNECTION_UPDATE, &params);
                }
            }
        }
    }

    fn open_hid(&mut self, handle: u16) {
        if self.sig.find(handle, l2cap::PSM_HID_CONTROL).is_none() {
            let s = self.sig.open(handle, l2cap::PSM_HID_CONTROL);
            self.signal(vec![s]);
        } else if self.sig.is_open(handle, l2cap::PSM_HID_CONTROL) {
            self.channel_opened(handle, l2cap::PSM_HID_CONTROL);
        }
    }

    fn channel_opened(&mut self, handle: u16, psm: u16) {
        let Some(i) = self.link_index(handle) else { return };
        let ours = self.links[i].ours || self.attempt.as_ref().is_some_and(|a| a.addr == self.links[i].addr);
        if psm == l2cap::PSM_HID_CONTROL && ours && self.sig.find(handle, l2cap::PSM_HID_INTERRUPT).is_none() {
            let s = self.sig.open(handle, l2cap::PSM_HID_INTERRUPT);
            self.signal(vec![s]);
            return;
        }
        if !(self.sig.is_open(handle, l2cap::PSM_HID_CONTROL) && self.sig.is_open(handle, l2cap::PSM_HID_INTERRUPT)) || self.links[i].boot {
            return;
        }
        self.links[i].boot = true;
        if let Some(remote) = self.sig.find(handle, l2cap::PSM_HID_CONTROL).map(|c| c.remote) {
            self.send(handle, remote, &[hid::SET_PROTOCOL_BOOT]);
        }
        self.link_ready(i);
    }

    fn link_ready(&mut self, i: usize) {
        self.links[i].ready = true;
        let addr = self.links[i].addr;
        let name = self.bond(addr).map(|b| b.name.clone()).unwrap_or_default();
        self.log(format!("{addr} connected{}{name}", if name.is_empty() { "" } else { ": " }));
        self.succeed(addr);
    }

    fn flush(&mut self) {
        if self.pending.is_none()
            && self.now >= self.hold
            && let Some(c) = self.cmds.pop_front()
        {
            let op = u16::from_le_bytes([c[1], c[2]]);
            if op == hci::RESET {
                self.framer.reset();
            }
            self.tx.push(c);
            match op {
                hci::BCM_LAUNCH_RAM => self.hold = self.now + LAUNCH_WAIT,
                hci::RESET => self.pending = Some((op, self.now + RESET_TIMEOUT)),
                _ => self.pending = Some((op, self.now + COMMAND_TIMEOUT)),
            }
        }
        while let Some((h, _)) = self.acl_queue.front() {
            let h = *h;
            let le = self.links.iter().find(|l| l.handle == h).map(|l| l.le);
            let Some(le) = le else {
                self.acl_queue.pop_front();
                continue;
            };
            let pool = if le && !self.le_shared { &mut self.le_free } else { &mut self.acl_free };
            if *pool == 0 {
                break;
            }
            *pool -= 1;
            *self.in_flight.entry(h).or_default() += 1;
            let (_, p) = self.acl_queue.pop_front().unwrap();
            self.tx.push(p);
        }
    }

    fn credit(&mut self, handle: u16, n: u16) {
        let le = self.links.iter().find(|l| l.handle == handle).is_some_and(|l| l.le);
        let flight = self.in_flight.entry(handle).or_default();
        let n = n.min(*flight);
        *flight -= n;
        if le && !self.le_shared {
            self.le_free += n;
        } else {
            self.acl_free += n;
        }
    }

    pub fn next_wake(&self) -> Option<u64> {
        let mut w: Option<u64> = None;
        let mut at = |t: u64| w = Some(w.map_or(t, |x| x.min(t)));
        if let Some((_, d)) = self.pending {
            at(d);
        } else if !self.cmds.is_empty() {
            at(self.hold.max(self.now));
        }
        if self.discover_until > self.now {
            at(self.discover_until);
        }
        if let Some(a) = &self.attempt {
            at(a.deadline);
        }
        if let Some((_, d)) = self.le_connecting {
            at(d);
        }
        if let Some((_, d)) = self.naming {
            at(d);
        }
        w
    }

    fn want_le_scan(&self) -> bool {
        if !self.ready() || !self.powered || self.le_connecting.is_some() || self.attempt.as_ref().is_some_and(|a| a.le) {
            return false;
        }
        self.discovering() || self.bonds.iter().any(|b| b.le && !self.links.iter().any(|l| l.le && (l.addr == b.addr || self.bond(l.addr).is_some_and(|x| x.addr == b.addr))))
    }

    pub fn poll(&mut self, now: u64) {
        self.now = now;
        if let Some((op, deadline)) = self.pending
            && now >= deadline
        {
            self.pending = None;
            self.timed_out(op);
        }
        if let Some(a) = &self.attempt
            && now >= a.deadline
        {
            let addr = a.addr;
            self.disconnect(addr);
            self.fail(addr, String::from("the device did not respond"));
        }
        if let Some((addr, d)) = self.le_connecting
            && now >= d
        {
            self.le_connecting = Some((addr, u64::MAX));
            self.cmd(hci::LE_CREATE_CONNECTION_CANCEL, &[]);
        }
        if let Some((addr, d)) = self.naming
            && now >= d
        {
            self.naming = None;
            self.cmd(hci::REMOTE_NAME_CANCEL, &addr.wire());
        }
        if self.ready() {
            if self.discover_until != 0 && now >= self.discover_until {
                self.discover_until = 0;
                if self.inquiring {
                    self.cmd(hci::INQUIRY_CANCEL, &[]);
                }
            }
            self.next_name();
            let want = self.want_le_scan();
            if want != self.le_scan && self.cmds.is_empty() {
                self.le_scan = want;
                self.cmd(hci::LE_SET_SCAN_ENABLE, &[want as u8, 1]);
            }
        }
        self.flush();
    }

    fn next_name(&mut self) {
        if self.naming.is_some() || self.inquiring || self.attempt.is_some() || !self.powered {
            return;
        }
        while let Some(addr) = self.names.pop_front() {
            let Some(d) = self.devices.iter().find(|d| d.addr == addr) else { continue };
            if !d.name.is_empty() {
                continue;
            }
            let mut p = addr.wire().to_vec();
            p.extend_from_slice(&[d.mode, 0, 0, 0]);
            self.naming = Some((addr, self.now + NAME_TIMEOUT));
            self.cmd(hci::REMOTE_NAME_REQUEST, &p);
            return;
        }
    }

    fn timed_out(&mut self, op: u16) {
        match (op, self.phase) {
            (hci::RESET, Phase::Starting | Phase::Patching) => {
                self.resets += 1;
                if self.resets < RESET_TRIES + self.patched as u8 {
                    self.cmds.push_front(hci::command(hci::RESET, &[]));
                } else {
                    self.phase = Phase::Absent;
                    self.cmds.clear();
                    self.notes.push(Note::NoController);
                }
            }
            (_, Phase::Starting | Phase::Patching | Phase::Configuring) => {
                self.log(format!("command {op:#06x} timed out while starting"));
                if self.phase == Phase::Patching {
                    self.phase = Phase::Absent;
                    self.cmds.clear();
                    self.notes.push(Note::NoController);
                }
            }
            _ => self.log(format!("command {op:#06x} timed out")),
        }
    }

    pub fn received(&mut self, bytes: &[u8], now: u64) {
        self.now = now;
        let mut packets = Vec::new();
        self.framer.push(bytes, &mut packets);
        for p in packets {
            match p[0] {
                hci::EVENT => self.event(&p[1..]),
                hci::ACL => self.acl(&p[1..]),
                _ => {}
            }
        }
        self.flush();
    }

    fn after_reset(&mut self) {
        if self.phase == Phase::Starting
            && !self.patched
            && let Some(patch) = self.patch.take()
        {
            self.patched = true;
            match hci::patch_records(&patch) {
                Some(records) => {
                    self.phase = Phase::Patching;
                    self.cmd(hci::BCM_DOWNLOAD_MINIDRIVER, &[]);
                    for (op, data) in records {
                        self.cmds.push_back(hci::command(op, data));
                    }
                    self.cmd(hci::RESET, &[]);
                    self.log(format!("uploading firmware patch ({} bytes)", patch.len()));
                    return;
                }
                None => self.log(String::from("the firmware patch is damaged; using the controller's ROM")),
            }
        }
        self.configure();
    }

    fn configure(&mut self) {
        self.phase = Phase::Configuring;
        self.resets = 0;
        self.cmd(hci::READ_LOCAL_VERSION, &[]);
        self.cmd(hci::READ_LOCAL_NAME, &[]);
        self.cmd(hci::READ_BD_ADDR, &[]);
        self.cmd(hci::READ_BUFFER_SIZE, &[]);
        self.cmd(hci::LE_READ_BUFFER_SIZE, &[]);
        for _ in 0..4 {
            self.cmd(hci::LE_RAND, &[]);
        }
        self.cmd(hci::SET_EVENT_MASK, &hci::event_mask());
        self.cmd(hci::LE_SET_EVENT_MASK, &[0x1F, 0, 0, 0, 0, 0, 0, 0]);
        self.cmd(hci::WRITE_SIMPLE_PAIRING_MODE, &[1]);
        self.cmd(hci::WRITE_LE_HOST_SUPPORT, &[1, 0]);
        self.cmd(hci::WRITE_INQUIRY_MODE, &[2]);
        self.cmd(hci::WRITE_CLASS_OF_DEVICE, &CLASS.to_le_bytes()[..3]);
        let mut name = [0u8; 248];
        name[..7].copy_from_slice(b"Bramble");
        self.cmd(hci::WRITE_LOCAL_NAME, &name);
        self.cmd(hci::WRITE_LINK_POLICY_DEFAULT, &[0x05, 0x00]);
        self.cmd(hci::LE_SET_SCAN_PARAMETERS, &[0x01, 0x60, 0x00, 0x30, 0x00, 0x00, 0x00]);
        self.cmd(hci::WRITE_SCAN_ENABLE, &[if self.powered { 0x02 } else { 0x00 }]);
    }

    fn complete(&mut self, op: u16, ret: &[u8]) {
        if self.pending.is_some_and(|p| p.0 == op) {
            self.pending = None;
        }
        let status = ret.first().copied().unwrap_or(0xFF);
        match op {
            0 => {}
            hci::RESET if status == 0 && matches!(self.phase, Phase::Starting | Phase::Patching) => self.after_reset(),
            hci::BCM_DOWNLOAD_MINIDRIVER => self.hold = self.now + MINIDRIVER_WAIT,
            hci::READ_LOCAL_VERSION if status == 0 => self.version = (ret.get(1).copied().unwrap_or(0), le16(ret, 5), le16(ret, 7)),
            hci::READ_LOCAL_NAME if status == 0 => self.firmware = hci::text(ret.get(1..).unwrap_or(&[])),
            hci::READ_BD_ADDR if status == 0 => self.addr = Addr::from_wire(ret.get(1..).unwrap_or(&[])).unwrap_or_default(),
            hci::READ_BUFFER_SIZE if status == 0 => {
                self.acl_len = (le16(ret, 1) as usize).clamp(27, hci::ACL_MAX);
                self.acl_free = le16(ret, 4).max(1);
            }
            hci::LE_READ_BUFFER_SIZE if status == 0 => {
                let (len, n) = (le16(ret, 1) as usize, ret.get(3).copied().unwrap_or(0) as u16);
                self.le_shared = len == 0 || n == 0;
                self.le_len = len.clamp(27, hci::ACL_MAX);
                self.le_free = n;
            }
            hci::LE_RAND if status == 0 => self.rng.mix(ret.get(1..9).unwrap_or(&[])),
            hci::WRITE_SCAN_ENABLE if self.phase == Phase::Configuring => {
                self.phase = Phase::Ready;
                self.notes.push(Note::Ready);
            }
            hci::INQUIRY_CANCEL => self.inquiring = false,
            hci::LE_CREATE_CONNECTION_CANCEL if status != 0 => self.le_connecting = None,
            _ if status != 0 => self.log(format!("command {op:#06x} failed: {}", hci::status_text(status))),
            _ => {}
        }
    }

    fn status(&mut self, op: u16, status: u8) {
        if self.pending.is_some_and(|p| p.0 == op) {
            self.pending = None;
        }
        if status == 0 {
            return;
        }
        let why = String::from(hci::status_text(status));
        match op {
            hci::INQUIRY => self.inquiring = false,
            hci::REMOTE_NAME_REQUEST => self.naming = None,
            hci::CREATE_CONNECTION => {
                if let Some(a) = self.attempt.as_ref().filter(|a| !a.le) {
                    let addr = a.addr;
                    self.fail(addr, why);
                }
            }
            hci::LE_CREATE_CONNECTION => {
                self.le_connecting = None;
                if let Some(a) = self.attempt.as_ref().filter(|a| a.le) {
                    let addr = a.addr;
                    self.fail(addr, why);
                }
            }
            _ => self.log(format!("command {op:#06x} refused: {why}")),
        }
    }

    fn event(&mut self, packet: &[u8]) {
        let Some(ev) = hci::parse_event(packet) else { return };
        match ev {
            Event::CommandComplete { op, ret } => {
                let ret = ret.to_vec();
                self.complete(op, &ret);
            }
            Event::CommandStatus { op, status } => self.status(op, status),
            Event::Completed(list) => {
                for (h, n) in list {
                    self.credit(h, n);
                }
            }
            Event::Inquiry(found) => {
                let now = self.now;
                for f in found {
                    let bonded = self.bond(f.addr).is_some();
                    let d = self.device(f.addr);
                    d.le = false;
                    d.kind = Kind::from_class(f.class);
                    d.hid = f.class >> 8 & 0x1F == 0x05;
                    d.rssi = f.rssi.or(d.rssi);
                    d.mode = f.mode;
                    d.seen = now;
                    if let Some(n) = f.name {
                        d.name = n;
                    }
                    if d.name.is_empty() && !bonded && !self.names.contains(&f.addr) {
                        self.names.push_back(f.addr);
                    }
                }
            }
            Event::InquiryComplete => self.inquiring = false,
            Event::RemoteName { addr, name, status } => {
                if self.naming.is_some_and(|n| n.0 == addr) {
                    self.naming = None;
                }
                if status == 0 && !name.is_empty() {
                    self.device(addr).name = name.clone();
                    if let Some(i) = self.bond_index(addr)
                        && self.bonds[i].name.is_empty()
                    {
                        self.bonds[i].name = name;
                        self.notes.push(Note::Saved(self.bonds[i].clone()));
                    }
                }
            }
            Event::LeAdverts(list) => {
                let now = self.now;
                for a in list {
                    let name = hci::ad_name(&a.data);
                    let appearance = hci::ad_appearance(&a.data);
                    let hid = hci::ad_has_uuid16(&a.data, att::HID_SERVICE) || appearance.is_some_and(|x| x >> 6 == 0x0F);
                    if self.discovering() || self.devices.iter().any(|d| d.addr == a.addr) {
                        let d = self.device(a.addr);
                        d.le = true;
                        d.random = a.random;
                        d.rssi = Some(a.rssi);
                        d.seen = now;
                        if let Some(n) = name {
                            d.name = n;
                        }
                        if let Some(x) = appearance {
                            d.kind = Kind::from_appearance(x);
                        }
                        d.hid |= hid;
                    }
                    if a.kind <= 1
                        && self.powered
                        && self.attempt.is_none()
                        && self.le_connecting.is_none()
                        && self.bond(a.addr).is_some_and(|b| b.le)
                        && !self.connected(a.addr)
                    {
                        self.le_connect(a.addr, a.random);
                    }
                }
            }
            Event::ConnectRequest { addr, link, .. } => {
                let allowed = self.powered && link == 1 && (self.bond(addr).is_some() || self.attempt.as_ref().is_some_and(|a| a.addr == addr));
                let mut p = addr.wire().to_vec();
                if allowed {
                    p.push(ROLE_STAY);
                    self.cmd(hci::ACCEPT_CONNECTION, &p);
                } else {
                    p.push(REASON_UNACCEPTABLE);
                    self.cmd(hci::REJECT_CONNECTION, &p);
                }
            }
            Event::Connected { status, handle, addr, encrypted } => {
                let ours = self.attempt.as_ref().is_some_and(|a| a.addr == addr && !a.le);
                if status != 0 {
                    if ours {
                        self.fail(addr, String::from(hci::status_text(status)));
                    }
                    return;
                }
                let mut l = Link::new(handle, addr, false, false, ours);
                l.encrypted = encrypted;
                self.links.push(l);
                self.cmd(hci::AUTHENTICATION_REQUESTED, &handle.to_le_bytes());
            }
            Event::LinkKeyRequest(addr) => {
                let key = self.bond(addr).filter(|b| !b.le).map(|b| b.key);
                match key {
                    Some(k) => {
                        let mut p = addr.wire().to_vec();
                        p.extend_from_slice(&k);
                        self.cmd(hci::LINK_KEY_REPLY, &p);
                    }
                    None => self.cmd(hci::LINK_KEY_NEGATIVE, &addr.wire()),
                }
            }
            Event::IoRequest(addr) => {
                let mut p = addr.wire().to_vec();
                if self.attempt.as_ref().is_some_and(|a| a.addr == addr) {
                    p.extend_from_slice(&[IO_DISPLAY_YES_NO, 0, AUTH_MITM_GENERAL_BONDING]);
                    self.cmd(hci::IO_CAPABILITY_REPLY, &p);
                } else {
                    p.push(REASON_PAIRING_NOT_ALLOWED);
                    self.cmd(hci::IO_CAPABILITY_NEGATIVE, &p);
                }
            }
            Event::IoResponse { addr, io, .. } => {
                if let Some(l) = self.links.iter_mut().find(|l| l.addr == addr) {
                    l.peer_io = io;
                }
            }
            Event::ConfirmRequest { addr, value } => {
                let io = self.links.iter().find(|l| l.addr == addr).map_or(IO_NONE, |l| l.peer_io);
                if !self.attempt.as_ref().is_some_and(|a| a.addr == addr) {
                    self.cmd(hci::USER_CONFIRM_NEGATIVE, &addr.wire());
                } else if io == IO_NONE {
                    self.cmd(hci::USER_CONFIRM_REPLY, &addr.wire());
                } else {
                    self.prompt = Some(Prompt::Compare(addr, value));
                }
            }
            Event::PasskeyRequest(addr) => {
                if self.attempt.as_ref().is_some_and(|a| a.addr == addr) {
                    self.prompt = Some(Prompt::Enter(addr));
                } else {
                    self.cmd(hci::USER_PASSKEY_NEGATIVE, &addr.wire());
                }
            }
            Event::PasskeyNotify { addr, value } => self.prompt = Some(Prompt::Type(addr, format!("{value:06}"))),
            Event::PinRequest(addr) => {
                if !self.attempt.as_ref().is_some_and(|a| a.addr == addr) {
                    self.cmd(hci::PIN_CODE_NEGATIVE, &addr.wire());
                    return;
                }
                let kind = self.devices.iter().find(|d| d.addr == addr).map_or(Kind::Other, |d| d.kind);
                let pin = if matches!(kind, Kind::Keyboard | Kind::Combo) { format!("{:04}", self.rng.below(10_000)) } else { String::from("0000") };
                if pin != "0000" {
                    self.prompt = Some(Prompt::Type(addr, pin.clone()));
                }
                let mut p = addr.wire().to_vec();
                p.push(pin.len() as u8);
                let mut code = [0u8; 16];
                code[..pin.len()].copy_from_slice(pin.as_bytes());
                p.extend_from_slice(&code);
                self.cmd(hci::PIN_CODE_REPLY, &p);
            }
            Event::LinkKey { addr, key, kind } => {
                let owner = self.attempt.as_ref().filter(|a| a.addr == addr).map(|a| a.owner).or_else(|| self.bond(addr).map(|b| b.owner));
                let Some(owner) = owner else { return };
                let d = self.devices.iter().find(|d| d.addr == addr);
                let old = self.bond(addr);
                let bond = Bond {
                    addr,
                    le: false,
                    random: false,
                    kind: d.map(|d| d.kind).or(old.map(|b| b.kind)).unwrap_or(Kind::Other),
                    key,
                    key_type: kind,
                    ediv: 0,
                    rand: 0,
                    irk: None,
                    name: d.map(|d| d.name.clone()).filter(|n| !n.is_empty()).or(old.map(|b| b.name.clone())).unwrap_or_default(),
                    owner,
                };
                self.add_bond(bond.clone());
                self.notes.push(Note::Saved(bond));
            }
            Event::PairingComplete { status, addr } => {
                if status != 0 {
                    self.fail(addr, format!("pairing failed: {}", hci::status_text(status)));
                }
            }
            Event::AuthComplete { status, handle } => {
                let Some(i) = self.link_index(handle) else { return };
                let addr = self.links[i].addr;
                if self.prompt.as_ref().is_some_and(|p| p.addr() == addr) {
                    self.prompt = None;
                }
                if status == 0 {
                    self.cmd(hci::SET_ENCRYPTION, &[handle.to_le_bytes()[0], handle.to_le_bytes()[1], 1]);
                    return;
                }
                if status == 0x06
                    && let Some(b) = self.bond_index(addr)
                    && self.attempt.is_none()
                {
                    let b = self.bonds.remove(b);
                    self.notes.push(Note::Removed(b.addr, b.owner));
                    self.message = Some((addr, String::from("the device forgot this computer; pair it again")));
                }
                if self.attempt.as_ref().is_some_and(|a| a.addr == addr) {
                    self.fail(addr, format!("pairing failed: {}", hci::status_text(status)));
                }
                let mut p = handle.to_le_bytes().to_vec();
                p.push(0x05);
                self.cmd(hci::DISCONNECT, &p);
            }
            Event::Encryption { status, handle, on } => self.encryption(status, handle, on),
            Event::KeyRefresh { status, handle } => self.encryption(status, handle, true),
            Event::Disconnected { handle, reason, .. } => self.disconnected(handle, reason),
            Event::LeConnected { status, handle, random, addr, .. } => self.le_connected(status, handle, random, addr),
            Event::LeUpdated { .. } => {}
            Event::LeLtkRequest { handle } => self.cmd(hci::LE_LTK_NEGATIVE, &handle.to_le_bytes()),
            Event::HardwareError(code) => {
                self.log(format!("controller hardware error {code:#04x}; restarting it"));
                let now = self.now;
                self.patched = false;
                self.start(now, 0);
            }
            Event::Other(_) => {}
        }
    }

    fn encryption(&mut self, status: u8, handle: u16, on: bool) {
        let Some(i) = self.link_index(handle) else { return };
        let addr = self.links[i].addr;
        if status != 0 || !on {
            if self.links[i].le && self.links[i].smp.is_none() && status == 0x06 {
                if let Some(b) = self.bond_index(addr) {
                    let b = self.bonds.remove(b);
                    self.notes.push(Note::Removed(b.addr, b.owner));
                }
                self.message = Some((addr, String::from("the device forgot this computer; pair it again")));
            }
            if status != 0 {
                self.fail(addr, format!("encryption failed: {}", hci::status_text(status)));
                let mut p = handle.to_le_bytes().to_vec();
                p.push(0x05);
                self.cmd(hci::DISCONNECT, &p);
            }
            return;
        }
        let first = !self.links[i].encrypted;
        self.links[i].encrypted = true;
        if self.links[i].le {
            if let Some(mut p) = self.links[i].smp.take() {
                let outs = p.encrypted();
                self.links[i].smp = Some(p);
                self.smp_out(handle, outs);
            }
            let Some(i) = self.link_index(handle) else { return };
            if self.links[i].gatt.is_none() && !self.links[i].ready {
                let mut d = Discovery::new();
                let g = d.start();
                self.links[i].gatt = Some(d);
                self.gatt(handle, g);
            }
        } else if first && (self.links[i].ours || self.attempt.as_ref().is_some_and(|a| a.addr == addr)) {
            self.open_hid(handle);
        }
    }

    fn disconnected(&mut self, handle: u16, reason: u8) {
        let Some(i) = self.link_index(handle) else { return };
        let l = self.links.remove(i);
        self.sig.close_link(handle);
        self.reasm.drop_handle(handle);
        self.acl_queue.retain(|(h, _)| *h != handle);
        if let Some(n) = self.in_flight.remove(&handle) {
            if l.le && !self.le_shared {
                self.le_free += n;
            } else {
                self.acl_free += n;
            }
        }
        if l.keys != [0; 8] {
            self.notes.push(Note::Release);
        }
        if self.attempt.as_ref().is_some_and(|a| a.addr == l.addr) {
            self.fail(l.addr, format!("disconnected: {}", hci::status_text(reason)));
        } else if l.ready {
            self.log(format!("{} disconnected", l.addr));
        }
    }

    fn le_connected(&mut self, status: u8, handle: u16, random: bool, addr: Addr) {
        let wanted = self.le_connecting.take().map(|c| c.0);
        let attempt = self.attempt.as_ref().filter(|a| a.le).map(|a| a.addr);
        if status != 0 {
            if let Some(a) = attempt.filter(|a| Some(*a) == wanted) {
                self.fail(a, String::from(if status == 0x02 { "the device did not answer" } else { hci::status_text(status) }));
            }
            return;
        }
        let mut l = Link::new(handle, addr, true, random, true);
        let bonded = self.bond(addr).filter(|b| b.le && b.key != [0; 16]).cloned();
        let pairing = attempt == Some(addr) && bonded.is_none();
        if pairing {
            let a = {
                let mut a = [0u8; 7];
                a[1..].copy_from_slice(&self.addr.0);
                a
            };
            let mut b = [0u8; 7];
            b[0] = random as u8;
            b[1..].copy_from_slice(&addr.0);
            let now = self.now;
            self.rng.mix(&now.to_le_bytes());
            let (p, req) = Pairing::start(a, b, &mut self.rng);
            l.smp = Some(p);
            self.links.push(l);
            self.send(handle, l2cap::CID_SMP, &req);
            return;
        }
        self.links.push(l);
        match bonded {
            Some(b) => self.start_encryption(handle, &b.key, b.ediv, b.rand),
            None => {
                let mut p = handle.to_le_bytes().to_vec();
                p.push(REASON_USER);
                self.cmd(hci::DISCONNECT, &p);
            }
        }
    }

    fn start_encryption(&mut self, handle: u16, ltk: &[u8; 16], ediv: u16, rand: u64) {
        let mut p = handle.to_le_bytes().to_vec();
        p.extend_from_slice(&rand.to_le_bytes());
        p.extend_from_slice(&ediv.to_le_bytes());
        p.extend_from_slice(&smp::reversed(ltk));
        self.cmd(hci::LE_START_ENCRYPTION, &p);
    }

    fn smp_out(&mut self, handle: u16, outs: Vec<smp::Out>) {
        let Some(i) = self.link_index(handle) else { return };
        let addr = self.links[i].addr;
        for o in outs {
            match o {
                smp::Out::Send(pdu) => self.send(handle, l2cap::CID_SMP, &pdu),
                smp::Out::Encrypt(k, ediv, rand) => self.start_encryption(handle, &k, ediv, rand),
                smp::Out::Ask(smp::Ask::Show(v)) => self.prompt = Some(Prompt::Type(addr, format!("{v:06}"))),
                smp::Out::Ask(smp::Ask::Enter) => self.prompt = Some(Prompt::Enter(addr)),
                smp::Out::Ask(smp::Ask::Compare(v)) => self.prompt = Some(Prompt::Compare(addr, v)),
                smp::Out::Failed(reason) => {
                    self.fail(addr, format!("pairing failed (SMP reason {reason:#04x})"));
                    let mut p = handle.to_le_bytes().to_vec();
                    p.push(0x05);
                    self.cmd(hci::DISCONNECT, &p);
                }
                smp::Out::Done(keys) => {
                    if self.prompt.as_ref().is_some_and(|p| p.addr() == addr) {
                        self.prompt = None;
                    }
                    if keys.ltk == [0; 16] {
                        continue;
                    }
                    let Some(owner) = self.attempt.as_ref().filter(|a| a.addr == addr).map(|a| a.owner) else { continue };
                    let (id, random) = match keys.identity {
                        Some(id) => (Addr([id[1], id[2], id[3], id[4], id[5], id[6]]), id[0] & 1 != 0),
                        None => (addr, self.links.get(i).is_some_and(|l| l.random)),
                    };
                    let d = self.devices.iter().find(|d| d.addr == addr);
                    let kind = match d.map(|d| d.kind) {
                        Some(Kind::Other) | None => hid_kind(&self.links[i].decoder),
                        Some(k) => k,
                    };
                    let bond = Bond { addr: id, le: true, random, kind, key: keys.ltk, key_type: keys.authenticated as u8 | (keys.secure as u8) << 1, ediv: keys.ediv, rand: keys.rand, irk: keys.irk, name: d.map(|d| d.name.clone()).unwrap_or_default(), owner };
                    if let Some(a) = &mut self.attempt
                        && a.addr == addr
                    {
                        a.addr = id;
                    }
                    self.links[i].addr = id;
                    if let Some(d) = self.devices.iter_mut().find(|d| d.addr == addr) {
                        d.addr = id;
                    }
                    self.devices.retain(|d| d.addr != addr || d.addr == id);
                    self.add_bond(bond.clone());
                    self.notes.push(Note::Saved(bond));
                }
            }
        }
    }

    fn gatt(&mut self, handle: u16, g: Gatt) {
        let Some(i) = self.link_index(handle) else { return };
        match g {
            Gatt::Send(pdu) => self.send(handle, l2cap::CID_ATT, &pdu),
            Gatt::Wait => {}
            Gatt::Ready(service) => {
                let l = &mut self.links[i];
                l.decoder = Decoder::new(&service.report_map);
                l.inputs = service.inputs;
                let kind = hid_kind(&l.decoder);
                let addr = l.addr;
                if let Some(b) = self.bond_index(addr)
                    && self.bonds[b].kind == Kind::Other
                    && kind != Kind::Other
                {
                    self.bonds[b].kind = kind;
                    self.notes.push(Note::Saved(self.bonds[b].clone()));
                }
                if self.links[i].smp.as_ref().is_some_and(|p| !p.finished()) {
                    self.links[i].ready = true;
                    return;
                }
                self.link_ready(i);
            }
            Gatt::Failed(why, code) => {
                let addr = self.links[i].addr;
                self.fail(addr, if code != 0 { format!("{why} (ATT error {code:#04x})") } else { String::from(why) });
                let mut p = handle.to_le_bytes().to_vec();
                p.push(REASON_USER);
                self.cmd(hci::DISCONNECT, &p);
            }
        }
    }

    fn report(&mut self, i: usize, r: Report) {
        match r {
            Report::Keys(k) => {
                let old = self.links[i].keys;
                if k[2..].contains(&1) {
                    return;
                }
                self.notes.push(Note::Modifiers(k[0]));
                for (usage, down) in hid::key_changes(&old, &k) {
                    self.notes.push(Note::Key(usage, down, k[0]));
                }
                self.links[i].keys = k;
            }
            Report::Mouse(b, x, y, w) => self.notes.push(Note::Mouse(b, x, y, w)),
        }
    }

    fn acl(&mut self, packet: &[u8]) {
        let Some((handle, pdu)) = self.reasm.push(packet) else { return };
        let Some((cid, payload)) = l2cap::unframe(&pdu) else { return };
        let Some(i) = self.link_index(handle) else { return };
        let le = self.links[i].le;
        match (le, cid) {
            (false, l2cap::CID_SIGNALLING) => {
                let bonded = self.bond(self.links[i].addr).is_some() || self.attempt.as_ref().is_some_and(|a| a.addr == self.links[i].addr);
                let out = self.sig.on_signal(handle, payload, |psm| bonded && (psm == l2cap::PSM_HID_CONTROL || psm == l2cap::PSM_HID_INTERRUPT));
                self.signal(out);
            }
            (true, l2cap::CID_LE_SIGNALLING) => {
                let out = self.sig.on_le_signal(handle, payload);
                self.signal(out);
            }
            (true, l2cap::CID_SMP) => {
                if payload.first() == Some(&smp::SECURITY_REQUEST) && self.links[i].smp.is_none() {
                    if let Some(b) = self.bond(self.links[i].addr).cloned()
                        && !self.links[i].encrypted
                    {
                        self.start_encryption(handle, &b.key, b.ediv, b.rand);
                    }
                    return;
                }
                let Some(mut p) = self.links[i].smp.take() else {
                    if payload.first() != Some(&smp::PAIRING_FAILED) {
                        self.send(handle, l2cap::CID_SMP, &[smp::PAIRING_FAILED, smp::FAIL_PAIRING_NOT_SUPPORTED]);
                    }
                    return;
                };
                let outs = p.on_pdu(payload, &mut self.rng);
                self.links[i].smp = Some(p);
                self.smp_out(handle, outs);
                if let Some(i) = self.link_index(handle)
                    && self.links[i].smp.as_ref().is_some_and(|p| p.finished())
                {
                    self.links[i].smp = None;
                    if self.links[i].ready {
                        self.link_ready(i);
                    }
                }
            }
            (true, l2cap::CID_ATT) => {
                if let Some((h, value)) = att::notification(payload) {
                    if payload[0] == att::HANDLE_VALUE_INDICATION {
                        self.send(handle, l2cap::CID_ATT, &[att::HANDLE_VALUE_CONFIRMATION]);
                    }
                    let input = self.links[i].inputs.iter().find(|x| x.handle == h).copied();
                    if let Some(input) = input
                        && let Some(r) = self.links[i].decoder.decode_with_id(input.id, value)
                    {
                        self.report(i, r);
                    }
                    return;
                }
                if let Some(reply) = att::server_reply(payload) {
                    self.send(handle, l2cap::CID_ATT, &reply);
                    return;
                }
                if let Some(mut d) = self.links[i].gatt.take() {
                    let g = d.on_pdu(payload);
                    self.links[i].gatt = Some(d);
                    self.gatt(handle, g);
                }
            }
            (false, cid) => {
                let Some(ch) = self.sig.by_local(handle, cid) else { return };
                match (ch.psm, payload.first()) {
                    (l2cap::PSM_HID_INTERRUPT, Some(&hid::DATA_INPUT)) => {
                        if let Some(r) = hid::boot(payload) {
                            self.report(i, r);
                        }
                    }
                    (l2cap::PSM_HID_CONTROL, Some(&hid::CONTROL_UNPLUG)) => {
                        let addr = self.links[i].addr;
                        if let Some(b) = self.bond_index(addr) {
                            let b = self.bonds.remove(b);
                            self.notes.push(Note::Removed(b.addr, b.owner));
                        }
                        self.disconnect(addr);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}
