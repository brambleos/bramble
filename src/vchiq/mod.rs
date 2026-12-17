#[allow(dead_code)]
pub mod link;

use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{copy_nonoverlapping, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::board::PERIPHERAL_BASE;
use crate::mailbox::{self, Request};
use crate::mmio::Mmio;
use crate::sync::SpinLock;
use crate::{dma, println, timer};
use link::{Event, Link, Memory, SLOT_SIZE, State};

const SLOTS: u32 = 33;
const GCMD: u32 = u32::from_be_bytes(*b"GCMD");
static GENCMD: SpinLock<Option<u32>> = SpinLock::new(None);
const FRAGMENTS: u32 = 64;
const FRAGMENT_BYTES: usize = 128;
const BELL: usize = PERIPHERAL_BASE + 0xB840;
const BELL2: usize = 0x08;
const BUS_ALIAS: u32 = 0xC000_0000;
const CHANNEL: u32 = 3;
const READY_US: u64 = 100_000;
const ANSWER_US: u64 = 250_000;

struct Shared {
    base: usize,
}

impl Memory for Shared {
    fn read32(&self, at: usize) -> u32 {
        unsafe { read_volatile((self.base + at) as *const u32) }
    }

    fn write32(&mut self, at: usize, value: u32) {
        unsafe { write_volatile((self.base + at) as *mut u32, value) }
    }

    fn read(&self, at: usize, out: &mut [u8]) {
        unsafe { copy_nonoverlapping((self.base + at) as *const u8, out.as_mut_ptr(), out.len()) }
    }

    fn write(&mut self, at: usize, data: &[u8]) {
        unsafe { copy_nonoverlapping(data.as_ptr(), (self.base + at) as *mut u8, data.len()) }
    }

    fn fence(&self) {
        dma::publish();
    }

    fn doorbell(&mut self) {
        unsafe { Mmio::new(BELL) }.write(BELL2, 0);
    }
}

struct Vchiq {
    mem: Shared,
    link: Link,
    inbox: Vec<(u32, Vec<u8>)>,
}

impl Vchiq {
    fn pump(&mut self) {
        for e in self.link.poll(&mut self.mem) {
            match e {
                Event::Data { port, data } => self.inbox.push((port, data)),
                Event::Connected(v) => println!("vchiq: connected, protocol version {v}"),
                Event::Opened { port, fourcc, version } => println!("vchiq: service {} open on port {port}, version {version}", name(fourcc)),
                Event::Refused { fourcc, .. } => println!("vchiq: the firmware has no {} service", name(fourcc)),
                Event::Closed { fourcc, .. } => println!("vchiq: the firmware closed the {} service", name(fourcc)),
                Event::Fault(why) => println!("vchiq: stopped: {why}"),
            }
        }
    }

    fn wait(&mut self, done: impl Fn(&Link) -> bool) -> bool {
        let deadline = timer::deadline_us(ANSWER_US);
        loop {
            self.pump();
            if done(&self.link) {
                return true;
            }
            if self.link.fault().is_some() || timer::now() > deadline {
                return false;
            }
            timer::delay_us(100);
        }
    }
}

static STARTED: AtomicBool = AtomicBool::new(false);
static VCHIQ: SpinLock<Option<Vchiq>> = SpinLock::new(None);

fn name(fourcc: u32) -> alloc::string::String {
    fourcc.to_be_bytes().iter().map(|&c| if c.is_ascii_graphic() { c as char } else { '?' }).collect()
}

fn bus(addr: usize) -> u32 {
    addr as u32 | BUS_ALIAS
}

fn hand_over(slots: u32) -> alloc::string::String {
    let mut r = Request::new();
    let at = r.tag(mailbox::TAG_VCHIQ_INIT, &[slots], 1);
    if r.send().is_ok()
        && r.answered(at).is_some_and(|n| n >= 4)
        && let Some(v) = r.value(at, 0)
    {
        return alloc::format!("VCHIQ init tag {:#x} (answer {v:#x})", mailbox::TAG_VCHIQ_INIT);
    }
    match mailbox::post(CHANNEL, slots) {
        Ok(()) => alloc::format!("mailbox channel {CHANNEL}, as the VCHIQ init tag was not answered"),
        Err(e) => alloc::format!("nothing: the VCHIQ init tag was not answered and mailbox channel {CHANNEL} failed ({e:?})"),
    }
}

fn start() -> Option<Vchiq> {
    let size = SLOTS as usize * SLOT_SIZE as usize;
    let Some(base) = dma::alloc(size + FRAGMENTS as usize * FRAGMENT_BYTES, SLOT_SIZE as usize) else {
        println!("vchiq: no DMA memory for the slots");
        return None;
    };
    if base + size > 0x4000_0000 {
        println!("vchiq: the slots at {base:#x} are outside the VideoCore's view of memory");
        return None;
    }
    let mut mem = Shared { base };
    let link = Link::init(&mut mem, SLOTS, [bus(base + size), FRAGMENTS])?;
    let how = hand_over(bus(base));
    let deadline = timer::deadline_us(READY_US);
    while !link.ready(&mem) {
        if timer::now() > deadline {
            println!(
                "vchiq: none: the firmware did not set up its side of the slots within {} ms (handed over through {how}); expected on QEMU, which has no VideoCore",
                READY_US / 1000
            );
            return None;
        }
        timer::delay_us(100);
    }
    let [master, slave] = link.sides();
    println!("vchiq: the VideoCore took {} + {} slots of 4 KiB at bus address {:#x} through {how}", master.count(), slave.count(), bus(base));
    let mut v = Vchiq { mem, link, inbox: Vec::new() };
    if !v.link.connect(&mut v.mem) || !v.wait(|l| l.connected()) {
        println!("vchiq: the firmware did not answer CONNECT");
        return None;
    }
    Some(v)
}

pub fn open(fourcc: u32, version: u16, min: u16) -> Option<(u32, u16)> {
    if !STARTED.swap(true, Ordering::AcqRel) {
        let v = start();
        *VCHIQ.lock() = v;
    }
    let port = {
        let mut g = VCHIQ.lock();
        let v = g.as_mut()?;
        let Some(port) = v.link.open(&mut v.mem, fourcc, version, min) else {
            println!("vchiq: no room to ask for the {} service", name(fourcc));
            return None;
        };
        port
    };
    let deadline = timer::deadline_us(ANSWER_US);
    loop {
        {
            let mut g = VCHIQ.lock();
            let v = g.as_mut()?;
            v.pump();
            match v.link.state(port) {
                Some(State::Open) => return Some((port, v.link.peer_version(port).unwrap_or(0))),
                Some(State::Opening) if v.link.fault().is_none() => {}
                _ => return None,
            }
        }
        if timer::now() > deadline {
            println!("vchiq: the firmware did not answer the request for the {} service", name(fourcc));
            return None;
        }
        timer::delay_us(100);
    }
}

pub fn send(port: u32, parts: &[&[u8]]) -> bool {
    let mut g = VCHIQ.lock();
    let Some(v) = g.as_mut() else { return false };
    v.link.send(&mut v.mem, port, parts)
}

pub fn gencmd_send(cmd: &str) -> Result<u32, String> {
    let mut g = GENCMD.lock();
    let port = match *g {
        Some(p) => p,
        None => {
            let (p, _) = open(GCMD, 1, 1).ok_or_else(|| String::from("the firmware's general command service did not open"))?;
            *g = Some(p);
            p
        }
    };
    drop(g);
    let _ = receive(port);
    let mut text = Vec::with_capacity(cmd.len() + 1);
    text.extend_from_slice(cmd.as_bytes());
    text.push(0);
    if !send(port, &[&text]) {
        return Err(String::from("the command could not be sent to the firmware"));
    }
    Ok(port)
}

pub fn gencmd_reply(port: u32) -> Option<Result<(i32, String), String>> {
    let Some(msgs) = receive(port) else { return Some(Err(String::from("the firmware's general command service went away"))) };
    let m = msgs.into_iter().next()?;
    if m.len() < 4 {
        return Some(Err(alloc::format!("a {}-byte answer is too short", m.len())));
    }
    let code = i32::from_le_bytes([m[0], m[1], m[2], m[3]]);
    let text = String::from_utf8_lossy(&m[4..]);
    Some(Ok((code, String::from(text.trim_end_matches('\0').trim_end()))))
}

pub fn receive(port: u32) -> Option<Vec<Vec<u8>>> {
    let mut g = VCHIQ.lock();
    let v = g.as_mut()?;
    v.pump();
    let mut out = Vec::new();
    v.inbox.retain_mut(|(p, data)| {
        if *p == port {
            out.push(core::mem::take(data));
            false
        } else {
            true
        }
    });
    if v.link.fault().is_some() || v.link.state(port) != Some(State::Open) {
        return None;
    }
    Some(out)
}
