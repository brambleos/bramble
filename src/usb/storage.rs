use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use core::fmt;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use super::{
    BUSES, Bus, Controller, Data, Error, Host, MAX_DEVICES, NONE, PC_CONNECTION, PS_CONNECTION, PS_ENABLE, Poll, Setup,
    Speed, StorageEps,
};
use crate::sync::SpinLock;
use crate::{block, dma, power, println, timer};

pub const MAX_LUNS: usize = 8;

const BOUNCE: usize = 128 << 10;
const BOUNCE_ALIGN: usize = 64 << 10;
const SLOW_CHUNK: usize = 16 << 10;
const SMALL: usize = 2048;
const SENSE_AT: usize = 512;
const CSW_AT: usize = 1024;

const CBW_SIGNATURE: u32 = 0x4342_5355;
const CSW_SIGNATURE: u32 = 0x5342_5355;
const CBW_LEN: usize = 31;
const CSW_LEN: usize = 13;
const SENSE_LEN: usize = 18;

const CBW_TIMEOUT_US: u64 = 2_000_000;
const PROBE_TIMEOUT_US: u64 = 5_000_000;
const IO_TIMEOUT_US: u64 = 10_000_000;
const ROOT_CHECK_US: u64 = 1_000;
const HUB_CHECK_US: u64 = 100_000;
const INPUT_US: u64 = 4_000;
const RETRY_US: u64 = 100_000;
const RESET_PAUSE_US: u64 = 100_000;
const MEDIA_POLL_US: u64 = 2_000_000;
/// How long a medium that is IN waits before it is asked again. `MEDIA_POLL_US` is
/// for the case that needs watching, a card that is not in yet; asking a device that
/// already answered is what made an idle machine with a stick in its socket take a
/// SCSI command, two transfer events and a core 0 wake every other second, forever -
/// measured at 1.5 interrupts a second with nothing else happening, and it is a race
/// window on the bus lock opened twice a second for nobody. A stick pulled is
/// reported by its port at once, and a card swapped is reported by the next command
/// as a unit attention, so this timer is a backstop for the case where neither
/// happens, and a minute is enough for a backstop.
const IN_PLACE_POLL_US: u64 = 60_000_000;
const READY_WAIT_US: u64 = 10_000_000;
const RETRY_WINDOW_US: u64 = 15_000_000;
const RESTART_GAP_US: u64 = 30_000_000;
const PROBE_TRIES: u16 = 100;
const RETRIES: u8 = 3;

const TEST_UNIT_READY: u8 = 0x00;
const REQUEST_SENSE: u8 = 0x03;
const INQUIRY: u8 = 0x12;
const MODE_SENSE: u8 = 0x1A;
const READ_CAPACITY: u8 = 0x25;
const READ10: u8 = 0x28;
const WRITE10: u8 = 0x2A;
const SYNC_CACHE: u8 = 0x35;
const READ16: u8 = 0x88;
const WRITE16: u8 = 0x8A;
const READ_CAPACITY16: u8 = 0x9E;

const NOT_READY: u8 = 2;
const ILLEGAL_REQUEST: u8 = 5;
const UNIT_ATTENTION: u8 = 6;
const DATA_PROTECT: u8 = 7;
const LBA_RANGE: u8 = 0x21;
const MEDIUM_CHANGED: u8 = 0x28;
const NO_MEDIUM: u8 = 0x3A;

static BOUNCE_AT: AtomicUsize = AtomicUsize::new(0);
static SMALL_AT: AtomicUsize = AtomicUsize::new(0);
static GENERATION: AtomicU32 = AtomicU32::new(1);

fn buffers() -> Option<(usize, usize)> {
    let mut bounce = BOUNCE_AT.load(Ordering::Relaxed);
    if bounce == 0 {
        bounce = super::dma_buffer(BOUNCE, BOUNCE_ALIGN)?;
        BOUNCE_AT.store(bounce, Ordering::Relaxed);
    }
    let mut small = SMALL_AT.load(Ordering::Relaxed);
    if small == 0 {
        small = super::dma_buffer(SMALL, SMALL)?;
        SMALL_AT.store(small, Ordering::Relaxed);
    }
    Some((bounce, small))
}

fn ticks(us: u64) -> u64 {
    timer::us_to_ticks(us)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Off,
    Probe,
    Empty,
    Ready,
}

#[derive(Clone, Copy)]
struct Lun {
    state: State,
    next: u64,
    tries: u16,
    removable: bool,
    sync: bool,
    block_size: u32,
    id: u32,
    generation: u32,
}

impl Lun {
    const OFF: Self =
        Self { state: State::Off, next: 0, tries: 0, removable: false, sync: true, block_size: 512, id: 0, generation: 0 };
}

#[derive(Clone, Copy)]
pub struct Storage {
    interface: u8,
    pipe_in: u8,
    pipe_out: u8,
    ep_in: u8,
    ep_out: u8,
    tag: u32,
    chunk: usize,
    luns: u8,
    lun: [Lun; MAX_LUNS],
}

impl Storage {
    fn active(&self) -> impl Iterator<Item = &Lun> {
        self.lun[..self.luns as usize].iter()
    }

    pub fn probing(&self) -> bool {
        self.active().any(|l| l.state == State::Probe)
    }

    pub fn next_wake(&self) -> Option<u64> {
        self.active()
            .filter(|l| matches!(l.state, State::Probe | State::Empty) || (l.state == State::Ready && l.removable))
            .map(|l| l.next)
            .min()
    }

    pub fn unregister(&self) {
        for l in self.active().filter(|l| l.state == State::Ready) {
            block::remove(l.id);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Sense {
    key: u8,
    asc: u8,
    ascq: u8,
}

impl Sense {
    fn no_medium(&self) -> bool {
        matches!(self.key, NOT_READY | UNIT_ATTENTION) && self.asc == NO_MEDIUM
    }
}

impl fmt::Display for Sense {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "sense {:x}/{:02x}/{:02x}", self.key, self.asc, self.ascq)
    }
}

#[derive(Clone, Copy)]
enum Fault {
    Gone,
    Reset,
    Dead,
    Check(Sense),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    None,
    In,
    Out,
}

type Failure = (block::Error, Option<Sense>);

impl<H: Host> Bus<H> {
    pub(super) fn setup_storage(&mut self, index: usize, eps: StorageEps, pipe_in: u8, pipe_out: u8, now: u64) {
        let (Some(ins), Some(out)) = (eps.ins, eps.out) else { return };
        if buffers().is_none() {
            let d = &self.devices[index];
            println!("{}: no DMA memory left for USB storage", self.path(d.parent, d.port));
            return;
        }
        let mut max = [0u8; 1];
        let setup = Setup { request_type: 0xA1, request: 0xFE, value: 0, index: eps.interface as u16, length: 1 };
        let luns = match self.control(index, setup, Data::In(&mut max)) {
            Ok(1) if max[0] < 16 => (max[0] as usize + 1).min(MAX_LUNS),
            _ => 1,
        };
        let mut lun = [Lun::OFF; MAX_LUNS];
        for l in lun.iter_mut().take(luns) {
            l.state = State::Probe;
            // Ask the disk what it is now, rather than two hundred milliseconds
            // from now. Nothing has been reset here - the device was enumerated a
            // moment ago and its pipes were just opened - so there is nothing to
            // settle, and on a board where this scan runs on the boot core the
            // precaution costs the whole of itself in boot latency. A disk that is
            // not ready answers with a fault, and `again` gives it the settle and
            // the retries the protocol actually calls for.
            l.next = now;
        }
        let chunk = if self.devices[index].info.speed == Speed::Full { SLOW_CHUNK } else { BOUNCE };
        self.lane_open(index);
        self.devices[index].storage = Some(Storage {
            interface: eps.interface,
            pipe_in,
            pipe_out,
            ep_in: 0x80 | ins.number,
            ep_out: out.number,
            tag: 0,
            chunk,
            luns: luns as u8,
            lun,
        });
    }

    pub(super) fn poll_storage(&mut self, index: usize, now: u64) {
        // A command in flight on the lane is proof the medium is there, and the
        // probe and the presence test below are commands of their own: the
        // transport takes one at a time, so they wait for the lane to go quiet.
        if self.lane_busy(index) {
            return;
        }
        for lun in 0..MAX_LUNS as u8 {
            let Some(l) = self.lun(index, lun) else { return };
            if now < l.next {
                continue;
            }
            match l.state {
                State::Probe | State::Empty => self.probe(index, lun),
                State::Ready if l.removable => self.check_medium(index, lun),
                _ => {}
            }
        }
    }

    fn lun(&self, index: usize, lun: u8) -> Option<Lun> {
        let d = &self.devices[index];
        let s = d.storage.filter(|_| d.used)?;
        (lun < s.luns).then(|| s.lun[lun as usize])
    }

    fn set(&mut self, index: usize, lun: u8, f: impl FnOnce(&mut Lun)) {
        if let Some(s) = self.devices[index].storage.as_mut().filter(|s| lun < s.luns) {
            f(&mut s.lun[lun as usize]);
        }
    }

    fn disk_name(&self, index: usize, lun: u8) -> String {
        let d = &self.devices[index];
        let path = self.path(d.parent, d.port);
        if lun == 0 { format!("{path}") } else { format!("{path}:{lun}") }
    }

    fn probe(&mut self, index: usize, lun: u8) {
        let Some(was) = self.lun(index, lun) else { return };
        let Some((bounce, _)) = buffers() else { return };
        let mut inq = [0u8; 36];
        match self.scsi(index, lun, &[INQUIRY, 0, 0, 0, 36, 0], Dir::In, 36, PROBE_TIMEOUT_US) {
            Ok(n) if n >= 5 => dma::copy_out(bounce, &mut inq[..n.min(36)]),
            Ok(_) | Err(Fault::Reset | Fault::Check(_)) => return self.again(index, lun),
            Err(_) => return,
        }
        let name = self.disk_name(index, lun);
        let model = model(&inq);
        let kind = inq[0] & 0x1F;
        if inq[0] >> 5 != 0 || !matches!(kind, 0x00 | 0x0E) {
            if inq[0] >> 5 == 0 {
                println!("{name}: {model} is not a disk (SCSI type {kind:#04x}), ignored");
            }
            return self.set(index, lun, |l| l.state = State::Off);
        }
        let removable = inq[1] & 0x80 != 0;
        self.set(index, lun, |l| l.removable = removable);
        let geometry = self.ready(index, lun).and_then(|_| self.capacity(index, lun));
        let (blocks, size) = match geometry {
            Ok((blocks, size)) if blocks > 0 => (blocks, size),
            Ok(_) => return self.no_medium(index, lun, was.state, &name, &model),
            Err(Fault::Check(s)) if s.no_medium() => return self.no_medium(index, lun, was.state, &name, &model),
            Err(Fault::Check(_) | Fault::Reset) => return self.again(index, lun),
            Err(_) => return,
        };
        if !size.is_power_of_two() || !(512..=4096).contains(&size) {
            println!("{name}: {model} has {size}-byte blocks, not supported");
            return self.set(index, lun, |l| l.state = State::Off);
        }
        let Ok(read_only) = self.write_protected(index, lun) else { return };
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        let disk = Disk {
            bus: self.number,
            index: index as u8,
            lun,
            generation,
            block_size: size as usize,
            blocks,
            read_only,
        };
        let id = block::add(&name, &model, removable, Box::new(disk));
        let next = timer::now() + ticks(MEDIA_POLL_US);
        self.set(index, lun, |l| {
            *l = Lun { state: State::Ready, next, tries: 0, removable, sync: true, block_size: size, id, generation };
        });
        println!(
            "{name}: {model}, {}{}{}",
            block::size_text(blocks as u128 * size as u128),
            if removable { ", removable" } else { "" },
            if read_only { ", read-only" } else { "" }
        );
    }

    fn no_medium(&mut self, index: usize, lun: u8, was: State, name: &str, model: &str) {
        if was == State::Probe {
            println!("{name}: {model}, no medium");
        }
        let next = timer::now() + ticks(MEDIA_POLL_US);
        self.set(index, lun, |l| {
            l.state = State::Empty;
            l.tries = 0;
            l.next = next;
        });
    }

    fn again(&mut self, index: usize, lun: u8) {
        let Some(l) = self.lun(index, lun) else { return };
        let now = timer::now();
        if l.state == State::Probe && l.tries + 1 < PROBE_TRIES {
            return self.set(index, lun, |l| {
                l.tries += 1;
                l.next = now + ticks(RETRY_US);
            });
        }
        if l.state == State::Probe {
            println!("{}: did not become ready", self.disk_name(index, lun));
        }
        self.set(index, lun, |l| {
            l.state = State::Empty;
            l.tries = 0;
            l.next = now + ticks(MEDIA_POLL_US);
        });
    }

    fn check_medium(&mut self, index: usize, lun: u8) {
        match self.scsi(index, lun, &[TEST_UNIT_READY, 0, 0, 0, 0, 0], Dir::None, 0, PROBE_TIMEOUT_US) {
            Err(Fault::Check(s)) if s.no_medium() => return self.lose_medium(index, lun, State::Empty),
            Err(Fault::Check(s)) if s.key == UNIT_ATTENTION && s.asc == MEDIUM_CHANGED => {
                return self.lose_medium(index, lun, State::Probe);
            }
            Err(Fault::Gone | Fault::Dead) => return,
            _ => {}
        }
        let next = timer::now() + ticks(IN_PLACE_POLL_US);
        self.set(index, lun, |l| l.next = next);
    }

    fn lose_medium(&mut self, index: usize, lun: u8, then: State) {
        let Some(l) = self.lun(index, lun) else { return };
        if l.state == State::Ready {
            block::remove(l.id);
            println!("{}: medium removed", self.disk_name(index, lun));
        }
        let next = timer::now() + ticks(if then == State::Probe { RETRY_US } else { MEDIA_POLL_US });
        self.set(index, lun, |l| {
            l.state = then;
            l.tries = 0;
            l.next = next;
        });
    }

    fn ready(&mut self, index: usize, lun: u8) -> Result<(), Fault> {
        let mut attentions = 0;
        loop {
            match self.scsi(index, lun, &[TEST_UNIT_READY, 0, 0, 0, 0, 0], Dir::None, 0, PROBE_TIMEOUT_US) {
                Ok(_) => return Ok(()),
                Err(Fault::Check(s)) if s.key == UNIT_ATTENTION && !s.no_medium() && attentions < 4 => attentions += 1,
                Err(e) => return Err(e),
            }
        }
    }

    fn capacity(&mut self, index: usize, lun: u8) -> Result<(u64, u32), Fault> {
        let (bounce, _) = buffers().ok_or(Fault::Dead)?;
        let mut b = [0u8; 12];
        if self.scsi(index, lun, &[READ_CAPACITY, 0, 0, 0, 0, 0, 0, 0, 0, 0], Dir::In, 8, PROBE_TIMEOUT_US)? < 8 {
            return Err(Fault::Reset);
        }
        dma::copy_out(bounce, &mut b[..8]);
        let last = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        let size = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
        if last != u32::MAX {
            return Ok((last as u64 + 1, size));
        }
        let mut cdb = [0u8; 16];
        cdb[0] = READ_CAPACITY16;
        cdb[1] = 0x10;
        cdb[13] = 32;
        if self.scsi(index, lun, &cdb, Dir::In, 32, PROBE_TIMEOUT_US)? < 12 {
            return Err(Fault::Reset);
        }
        dma::copy_out(bounce, &mut b);
        let last = u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        Ok((last.checked_add(1).ok_or(Fault::Reset)?, u32::from_be_bytes([b[8], b[9], b[10], b[11]])))
    }

    fn write_protected(&mut self, index: usize, lun: u8) -> Result<bool, Fault> {
        let (bounce, _) = buffers().ok_or(Fault::Dead)?;
        match self.scsi(index, lun, &[MODE_SENSE, 0, 0x3F, 0, 192, 0], Dir::In, 192, PROBE_TIMEOUT_US) {
            Ok(n) if n >= 3 => {
                let mut head = [0u8; 3];
                dma::copy_out(bounce, &mut head);
                Ok(head[2] & 0x80 != 0)
            }
            Ok(_) | Err(Fault::Check(_) | Fault::Reset) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn geometry(&self, index: usize, lun: u8, len: usize) -> Result<(usize, usize), block::Error> {
        let l = self.lun(index, lun).filter(|l| l.state == State::Ready).ok_or(block::Error::Gone)?;
        let s = self.devices[index].storage.ok_or(block::Error::Gone)?;
        let size = l.block_size as usize;
        if len == 0 || !len.is_multiple_of(size) {
            return Err(block::Error::Range);
        }
        Ok((size, (s.chunk / size).max(1) * size))
    }

    fn disk_read(&mut self, index: usize, lun: u8, lba: u64, buf: &mut [u8]) -> Result<(), block::Error> {
        let (bounce, _) = buffers().ok_or(block::Error::Io)?;
        let (size, chunk) = self.geometry(index, lun, buf.len())?;
        let mut at = lba;
        for part in buf.chunks_mut(chunk) {
            let n = (part.len() / size) as u32;
            let (cdb, len) = rw_cdb(false, at, n);
            self.rw(index, lun, &cdb[..len], Dir::In, part.len())
                .map_err(|f| self.report(index, lun, &format!("read at block {at}"), f))?;
            dma::copy_out(bounce, part);
            at += n as u64;
        }
        Ok(())
    }

    fn disk_write(&mut self, index: usize, lun: u8, lba: u64, buf: &[u8]) -> Result<(), block::Error> {
        let (bounce, _) = buffers().ok_or(block::Error::Io)?;
        let (size, chunk) = self.geometry(index, lun, buf.len())?;
        let mut at = lba;
        for part in buf.chunks(chunk) {
            let n = (part.len() / size) as u32;
            let (cdb, len) = rw_cdb(true, at, n);
            dma::copy_in(bounce, part);
            self.rw(index, lun, &cdb[..len], Dir::Out, part.len())
                .map_err(|f| self.report(index, lun, &format!("write at block {at}"), f))?;
            at += n as u64;
        }
        Ok(())
    }

    fn disk_flush(&mut self, index: usize, lun: u8) -> Result<(), block::Error> {
        let l = self.lun(index, lun).filter(|l| l.state == State::Ready).ok_or(block::Error::Gone)?;
        if !l.sync {
            return Ok(());
        }
        match self.rw(index, lun, &[SYNC_CACHE, 0, 0, 0, 0, 0, 0, 0, 0, 0], Dir::None, 0) {
            Ok(()) => Ok(()),
            Err((block::Error::Io, Some(s))) if s.key == ILLEGAL_REQUEST => {
                self.set(index, lun, |l| l.sync = false);
                Ok(())
            }
            Err(f) => Err(self.report(index, lun, "cache flush", f)),
        }
    }

    fn report(&self, index: usize, lun: u8, what: &str, (e, sense): Failure) -> block::Error {
        if e != block::Error::Gone {
            let name = self.disk_name(index, lun);
            match sense {
                Some(s) => println!("{name}: {what} failed: {} ({s})", e.text()),
                None => println!("{name}: {what} failed: {}", e.text()),
            }
        }
        e
    }

    fn rw(&mut self, index: usize, lun: u8, cdb: &[u8], dir: Dir, len: usize) -> Result<(), Failure> {
        let start = timer::now();
        let (give_up, window) = (start + ticks(READY_WAIT_US), start + ticks(RETRY_WINDOW_US));
        let (mut transport, mut media, mut attention) = (0u8, 0u8, 0u8);
        loop {
            let sense = match self.scsi(index, lun, cdb, dir, len, IO_TIMEOUT_US) {
                Ok(n) if n == len => return Ok(()),
                Err(Fault::Gone) => return Err((block::Error::Gone, None)),
                Err(Fault::Dead) => return Err((block::Error::Io, None)),
                Ok(_) | Err(Fault::Reset) => {
                    transport += 1;
                    if transport > RETRIES || timer::now() > window {
                        return Err((block::Error::Io, None));
                    }
                    continue;
                }
                Err(Fault::Check(s)) => s,
            };
            let removable = self.lun(index, lun).is_some_and(|l| l.removable);
            match sense.key {
                _ if sense.no_medium() => {
                    self.lose_medium(index, lun, State::Empty);
                    return Err((block::Error::Gone, Some(sense)));
                }
                UNIT_ATTENTION if sense.asc == MEDIUM_CHANGED && removable => {
                    self.lose_medium(index, lun, State::Probe);
                    return Err((block::Error::Gone, Some(sense)));
                }
                UNIT_ATTENTION if attention < 4 => attention += 1,
                NOT_READY if timer::now() < give_up => self.pause(RETRY_US),
                DATA_PROTECT => return Err((block::Error::ReadOnly, Some(sense))),
                ILLEGAL_REQUEST if sense.asc == LBA_RANGE => return Err((block::Error::Range, Some(sense))),
                UNIT_ATTENTION | NOT_READY | ILLEGAL_REQUEST => return Err((block::Error::Io, Some(sense))),
                _ if media < 2 => media += 1,
                _ => return Err((block::Error::Io, Some(sense))),
            }
        }
    }

    fn scsi(&mut self, index: usize, lun: u8, cdb: &[u8], dir: Dir, len: usize, timeout_us: u64) -> Result<usize, Fault> {
        let (bounce, small) = buffers().ok_or(Fault::Dead)?;
        let (passed, n) = self.bot(index, lun, cdb, dir, bounce, len, timeout_us)?;
        if passed {
            return Ok(n);
        }
        let request = [REQUEST_SENSE, 0, 0, 0, SENSE_LEN as u8, 0];
        let (passed, n) = self.bot(index, lun, &request, Dir::In, small + SENSE_AT, SENSE_LEN, PROBE_TIMEOUT_US)?;
        let mut b = [0u8; SENSE_LEN];
        dma::copy_out(small + SENSE_AT, &mut b[..n.min(SENSE_LEN)]);
        let sense = match b[0] & 0x7F {
            _ if !passed || n < 3 => Sense { key: 0xF, asc: 0, ascq: 0 },
            0x72 | 0x73 => Sense { key: b[1] & 0xF, asc: b[2], ascq: b[3] },
            _ if n >= 14 => Sense { key: b[2] & 0xF, asc: b[12], ascq: b[13] },
            _ => Sense { key: b[2] & 0xF, asc: 0, ascq: 0 },
        };
        Err(Fault::Check(sense))
    }

    #[allow(clippy::too_many_arguments)]
    fn bot(
        &mut self,
        index: usize,
        lun: u8,
        cdb: &[u8],
        dir: Dir,
        addr: usize,
        len: usize,
        timeout_us: u64,
    ) -> Result<(bool, usize), Fault> {
        let (_, small) = buffers().ok_or(Fault::Dead)?;
        // One command at a time on the transport: whatever the lane has in
        // flight finishes before this command's first byte goes out.
        self.lane_settle(index);
        let used = self.devices[index].used;
        let Some(s) = self.devices[index].storage.as_mut().filter(|_| used) else { return Err(Fault::Gone) };
        s.tag = s.tag.wrapping_add(1);
        let s = *s;
        let mut cbw = [0u8; CBW_LEN];
        cbw[..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
        cbw[4..8].copy_from_slice(&s.tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        cbw[12] = if dir == Dir::In { 0x80 } else { 0 };
        cbw[13] = lun;
        cbw[14] = cdb.len() as u8;
        cbw[15..15 + cdb.len()].copy_from_slice(cdb);
        dma::copy_in(small, &cbw);
        match self.bulk(index, s.pipe_out, small, CBW_LEN, CBW_TIMEOUT_US) {
            Ok(CBW_LEN) => {}
            Err(Error::Gone) => return Err(Fault::Gone),
            _ => return Err(self.reset_recovery(index)),
        }
        let mut got = 0;
        if dir != Dir::None && len > 0 {
            let (pipe, ep) = if dir == Dir::In { (s.pipe_in, s.ep_in) } else { (s.pipe_out, s.ep_out) };
            match self.bulk(index, pipe, addr, len, timeout_us) {
                Ok(n) if n <= len => got = n,
                Err(Error::Stall) if self.clear_halt(index, pipe, ep) => {}
                Err(Error::Gone) => return Err(Fault::Gone),
                _ => return Err(self.reset_recovery(index)),
            }
        }
        let csw = self.status(index, &s, timeout_us)?;
        let signature = u32::from_le_bytes([csw[0], csw[1], csw[2], csw[3]]);
        let tag = u32::from_le_bytes([csw[4], csw[5], csw[6], csw[7]]);
        let residue = u32::from_le_bytes([csw[8], csw[9], csw[10], csw[11]]) as usize;
        if signature != CSW_SIGNATURE || tag != s.tag || csw[12] > 1 {
            return Err(self.reset_recovery(index));
        }
        if dir == Dir::Out {
            got = len.saturating_sub(residue);
        }
        Ok((csw[12] == 0, got))
    }

    fn status(&mut self, index: usize, s: &Storage, timeout_us: u64) -> Result<[u8; CSW_LEN], Fault> {
        let (_, small) = buffers().ok_or(Fault::Dead)?;
        for attempt in 0..2 {
            match self.bulk(index, s.pipe_in, small + CSW_AT, CSW_LEN, timeout_us) {
                Ok(CSW_LEN) => {
                    let mut csw = [0u8; CSW_LEN];
                    dma::copy_out(small + CSW_AT, &mut csw);
                    return Ok(csw);
                }
                Ok(0) if attempt == 0 => {}
                Err(Error::Stall) if attempt == 0 && self.clear_halt(index, s.pipe_in, s.ep_in) => {}
                Err(Error::Gone) => return Err(Fault::Gone),
                _ => break,
            }
        }
        Err(self.reset_recovery(index))
    }

    fn bulk(&mut self, index: usize, pipe: u8, addr: usize, len: usize, timeout_us: u64) -> Result<usize, Error> {
        self.host.bulk_start(pipe, addr, len)?;
        let start = timer::now();
        let deadline = start + ticks(timeout_us);
        let step = ticks(if self.devices[index].parent == NONE { ROOT_CHECK_US } else { HUB_CHECK_US });
        let mut check = start + step;
        let mut input = start + ticks(INPUT_US);
        loop {
            match self.host.bulk_poll(pipe) {
                Poll::Data(n) => return Ok(n),
                Poll::Failed(e) => return Err(e),
                Poll::Pending => {}
            }
            let now = timer::now();
            if now >= check {
                if !self.present(index) {
                    self.host.bulk_cancel(pipe);
                    self.detach(index);
                    return Err(Error::Gone);
                }
                check = timer::now() + step;
            }
            if now >= input {
                self.poll_input(now);
                power::watchdog_pet(crate::WATCHDOG_SECONDS);
                input = timer::now() + ticks(INPUT_US);
            }
            if now > deadline {
                self.host.bulk_cancel(pipe);
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
    }

    fn clear_halt(&mut self, index: usize, pipe: u8, ep: u8) -> bool {
        self.host.bulk_reset(pipe);
        let setup = Setup { request_type: 0x02, request: 1, value: 0, index: ep as u16, length: 0 };
        self.control(index, setup, Data::None).is_ok()
    }

    fn reset_recovery(&mut self, index: usize) -> Fault {
        if !self.present(index) {
            self.detach(index);
            return Fault::Gone;
        }
        let Some(s) = self.devices[index].storage else { return Fault::Gone };
        let setup = Setup { request_type: 0x21, request: 0xFF, value: 0, index: s.interface as u16, length: 0 };
        let reset = self.control(index, setup, Data::None).is_ok();
        self.pause(RESET_PAUSE_US);
        if reset && self.clear_halt(index, s.pipe_in, s.ep_in) && self.clear_halt(index, s.pipe_out, s.ep_out) {
            return Fault::Reset;
        }
        if !self.present(index) {
            self.detach(index);
            return Fault::Gone;
        }
        self.restart(index);
        Fault::Dead
    }

    fn restart(&mut self, index: usize) {
        let now = timer::now();
        let d = self.devices[index];
        let path = self.path(d.parent, d.port);
        if self.last_restart.is_some_and(|t| now < t + ticks(RESTART_GAP_US)) {
            println!("{path}: storage stopped responding; unplug it and plug it in again");
            if let Some(s) = d.storage {
                s.unregister();
            }
            self.devices[index].storage = None;
            return;
        }
        self.last_restart = Some(now);
        println!("{path}: storage stopped responding; resetting it");
        self.detach(index);
        if d.parent == NONE {
            self.root_pending |= 1 << d.port;
            self.root_ready_at[d.port as usize] = now;
        } else if let Some(mut hub) = self.devices[d.parent as usize].hub {
            hub.pending |= 1 << d.port;
            hub.ready_at = now;
            self.devices[d.parent as usize].hub = Some(hub);
        }
    }

    fn present(&mut self, index: usize) -> bool {
        let d = self.devices[index];
        if !d.used {
            return false;
        }
        if d.parent == NONE {
            return self.host.port_present(d.port);
        }
        for _ in 0..2 {
            if let Ok((status, change)) = self.port_status(d.parent as usize, d.port) {
                return status & (PS_CONNECTION | PS_ENABLE) == PS_CONNECTION | PS_ENABLE && change & PC_CONNECTION == 0;
            }
        }
        false
    }

    pub(super) fn poll_input(&mut self, now: u64) {
        for i in 0..MAX_DEVICES {
            if self.devices[i].used && self.devices[i].functions.iter().any(Option::is_some) {
                self.poll_functions(i, now);
            }
        }
    }

    fn pause(&mut self, us: u64) {
        let end = timer::deadline_us(us);
        loop {
            let now = timer::now();
            if now >= end {
                return;
            }
            self.poll_input(now);
            power::watchdog_pet(crate::WATCHDOG_SECONDS);
            timer::delay_us(timer::ticks_to_us(end - now).clamp(1, INPUT_US));
        }
    }
}

// ---- Asynchronous bulk-only transport: one lane per device --------------------
//
// The synchronous `bot` blocks its caller for the whole command; on the Wyse the
// boot stick is a USB disk, so a swap write or a page-in on core 0 held the run
// loop for the life of the transfer. A lane splits the same command into its three
// bulk phases (command block out, data, status block in) and advances them from
// `block::poll` as the host controller's completions land: core 0 pays for the
// descriptors and the copy through the lane's buffer, never for the transfer.
//
// The rules that keep it correct:
//   - One owner. The transport takes one command at a time, so a lane runs one
//     job at a time, and everything else queues behind it. The lane owns the
//     device's bulk pipes while a job runs.
//   - Each job has its own command block, status block and tag. The tag is drawn
//     from the device's counter, so it never repeats one the synchronous path used,
//     and the status block is checked against this job's tag and no other.
//   - A drain before anything synchronous. `bot` (every synchronous command, the
//     probe and the medium test included) first runs the lane until it is idle.
//   - The data goes through the lane's own buffer, never the synchronous one, so a
//     second disk or a synchronous command cannot overwrite a transfer in flight.
//     A write is copied in when its command starts and a read is copied out when
//     its status block says it passed. Cost: one memory copy of at most 128 KiB per
//     command on core 0 (about 10 to 20 microseconds), against a transfer of
//     milliseconds that no longer holds the loop.
//
// Errors (a stall, a timeout, a failed status) run the same reset recovery the
// synchronous path runs, which does wait, on core 0, for a device that has already
// stopped answering. That is the error path only, bounded by the recovery's own
// pauses, and it ends in a retry or a failed request.

/// Requests a lane takes at once: room for the two write batches the swap layer can
/// have out, and two page-in reads beside them.
const LANE_DEPTH: usize = 4;
const LANE_TRIES: u8 = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Command,
    Data,
    Status,
}

/// One command of the transport.
struct Job {
    req: u64,
    lun: u8,
    write: bool,
    cdb: [u8; 16],
    cdb_len: usize,
    /// The caller's buffer for this piece, and its length.
    at: usize,
    bytes: usize,
    /// This attempt's command block and tag; the status block is checked against it.
    tag: u32,
    phase: Phase,
    deadline: u64,
    got: usize,
    tries: u8,
}

struct Lane {
    bounce: usize,
    small: usize,
    running: Option<Job>,
    queued: VecDeque<Job>,
    /// Requests with pieces outstanding: pieces left and whether all passed.
    left: BTreeMap<u64, (usize, bool)>,
    /// Finished requests the block layer has not been told about yet.
    done: alloc::vec::Vec<(u64, bool)>,
}

static LANES: SpinLock<BTreeMap<u64, Lane>> = SpinLock::new(BTreeMap::new());

fn lane_key(bus: u8, index: usize) -> u64 {
    (u64::from(bus) << 8) | index as u64
}

enum Step {
    Pending,
    Over(bool),
}

impl Lane {
    fn idle(&self) -> bool {
        self.running.is_none() && self.queued.is_empty()
    }

    fn piece_done(&mut self, req: u64, ok: bool) {
        let Some(e) = self.left.get_mut(&req) else { return };
        e.0 -= 1;
        e.1 &= ok;
        if e.0 == 0 {
            let ok = e.1;
            self.left.remove(&req);
            self.done.push((req, ok));
        }
    }
}

impl<H: Host> Bus<H> {
    /// Give the device a lane, once: its buffers come from the same DMA-safe
    /// memory the synchronous path uses and are kept across a replug. Only the
    /// Wyse has one: the Pi boards keep the synchronous path until the lane is
    /// proven there.
    fn lane_open(&mut self, index: usize) {
        if !cfg!(feature = "wyse") {
            return;
        }
        let key = lane_key(self.number, index);
        if let Some(l) = LANES.lock().get_mut(&key) {
            l.running = None;
            l.queued.clear();
            l.left.clear();
            return;
        }
        let (Some(bounce), Some(small)) = (super::dma_buffer(BOUNCE, BOUNCE_ALIGN), super::dma_buffer(SMALL, SMALL)) else { return };
        LANES.lock().insert(key, Lane { bounce, small, running: None, queued: VecDeque::new(), left: BTreeMap::new(), done: alloc::vec::Vec::new() });
    }

    fn lane_busy(&self, index: usize) -> bool {
        LANES.lock().get(&lane_key(self.number, index)).is_some_and(|l| !l.idle())
    }

    /// Run the lane until it has nothing left, for a caller that is about to use
    /// the transport itself. Each job carries its own deadline, so this ends.
    fn lane_settle(&mut self, index: usize) {
        while self.lane_busy(index) {
            self.lane_pump(index);
            power::watchdog_pet(crate::WATCHDOG_SECONDS);
            core::hint::spin_loop();
        }
    }

    pub(super) fn lane_queue(&mut self, index: usize, lun: u8, req: u64, runs: &[(u64, u64, usize)], write: bool) -> bool {
        let Some(s) = self.devices[index].storage.filter(|_| self.devices[index].used) else { return false };
        let Some(l) = s.lun.get(lun as usize).filter(|l| l.state == State::Ready) else { return false };
        let key = lane_key(self.number, index);
        let size = l.block_size as usize;
        let piece = (s.chunk / size).max(1) * size;
        let mut jobs: alloc::vec::Vec<Job> = alloc::vec::Vec::new();
        for &(lba, n, at) in runs {
            let (mut lba, mut at, mut left) = (lba, at, n as usize * size);
            while left > 0 {
                let bytes = left.min(piece);
                let (cdb, cdb_len) = rw_cdb(write, lba, (bytes / size) as u32);
                jobs.push(Job { req, lun, write, cdb, cdb_len, at, bytes, tag: 0, phase: Phase::Command, deadline: 0, got: 0, tries: 0 });
                lba += (bytes / size) as u64;
                at += bytes;
                left -= bytes;
            }
        }
        if jobs.is_empty() {
            return false;
        }
        {
            let mut lanes = LANES.lock();
            let Some(lane) = lanes.get_mut(&key) else { return false };
            if lane.left.len() >= LANE_DEPTH {
                return false;
            }
            lane.left.insert(req, (jobs.len(), true));
            if write {
                lane.queued.extend(jobs);
            } else {
                // A read is something a thread is waiting for; a write is housekeeping.
                // It goes ahead of the writes still queued (not the one running). It can
                // never be a read of a page whose write is queued: that page is still in
                // memory, and is read from there.
                for j in jobs.into_iter().rev() {
                    lane.queued.push_front(j);
                }
            }
        }
        self.lane_pump(index);
        true
    }

    /// Queue a cache flush behind the writes the lane holds. A disk that has said it knows no
    /// such command, or that has no lane, is left to the plain flush.
    fn lane_flush(&mut self, index: usize, lun: u8, req: u64) -> block::Flush {
        if !self.lun(index, lun).is_some_and(|l| l.state == State::Ready && l.sync) {
            return block::Flush::Unsupported;
        }
        {
            let mut lanes = LANES.lock();
            let Some(lane) = lanes.get_mut(&lane_key(self.number, index)) else { return block::Flush::Unsupported };
            if lane.left.len() >= LANE_DEPTH {
                return block::Flush::Busy;
            }
            lane.left.insert(req, (1, true));
            let mut cdb = [0u8; 16];
            cdb[0] = SYNC_CACHE;
            lane.queued.push_back(Job { req, lun, write: true, cdb, cdb_len: 10, at: 0, bytes: 0, tag: 0, phase: Phase::Command, deadline: 0, got: 0, tries: 0 });
        }
        self.lane_pump(index);
        block::Flush::Queued(req)
    }

    /// Advance the lane: finish the running job if its phase is over, start the
    /// next. Never waits for the device; a phase that has not completed returns.
    pub(super) fn lane_pump(&mut self, index: usize) {
        let key = lane_key(self.number, index);
        loop {
            let running = LANES.lock().get_mut(&key).and_then(|l| l.running.take());
            let Some(mut job) = running else {
                let next = LANES.lock().get_mut(&key).and_then(|l| l.queued.pop_front());
                let Some(mut job) = next else { return };
                if self.lane_start(index, &mut job) {
                    if let Some(l) = LANES.lock().get_mut(&key) {
                        l.running = Some(job);
                    }
                    return;
                }
                if let Some(l) = LANES.lock().get_mut(&key) {
                    l.piece_done(job.req, false);
                }
                continue;
            };
            match self.lane_step(index, &mut job) {
                Step::Pending => {
                    if let Some(l) = LANES.lock().get_mut(&key) {
                        l.running = Some(job);
                    }
                    return;
                }
                Step::Over(ok) => {
                    if ok && !job.write {
                        let bounce = LANES.lock().get(&key).map_or(0, |l| l.bounce);
                        if bounce != 0 {
                            let out = unsafe { core::slice::from_raw_parts_mut(job.at as *mut u8, job.bytes) };
                            dma::copy_out(bounce, out);
                        }
                    }
                    if let Some(l) = LANES.lock().get_mut(&key) {
                        l.piece_done(job.req, ok);
                    }
                }
            }
        }
    }

    /// The command block goes out. A write's data is copied into the lane's
    /// buffer here, once per attempt.
    fn lane_start(&mut self, index: usize, job: &mut Job) -> bool {
        let used = self.devices[index].used;
        let Some(s) = self.devices[index].storage.as_mut().filter(|_| used) else { return false };
        s.tag = s.tag.wrapping_add(1);
        job.tag = s.tag;
        let s = *s;
        let Some((bounce, small)) = LANES.lock().get(&lane_key(self.number, index)).map(|l| (l.bounce, l.small)) else { return false };
        // A cache flush moves no data and has no buffer.
        if job.write && job.bytes > 0 {
            let data = unsafe { core::slice::from_raw_parts(job.at as *const u8, job.bytes) };
            dma::copy_in(bounce, data);
        }
        let mut cbw = [0u8; CBW_LEN];
        cbw[..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
        cbw[4..8].copy_from_slice(&job.tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&(job.bytes as u32).to_le_bytes());
        cbw[12] = if job.write { 0 } else { 0x80 };
        cbw[13] = job.lun;
        cbw[14] = job.cdb_len as u8;
        cbw[15..15 + job.cdb_len].copy_from_slice(&job.cdb[..job.cdb_len]);
        dma::copy_in(small, &cbw);
        job.phase = Phase::Command;
        job.got = 0;
        job.deadline = timer::now() + ticks(CBW_TIMEOUT_US);
        self.host.bulk_start(s.pipe_out, small, CBW_LEN).is_ok()
    }

    fn lane_step(&mut self, index: usize, job: &mut Job) -> Step {
        let used = self.devices[index].used;
        let Some(s) = self.devices[index].storage.filter(|_| used) else { return Step::Over(false) };
        let key = lane_key(self.number, index);
        let Some((bounce, small)) = LANES.lock().get(&key).map(|l| (l.bounce, l.small)) else { return Step::Over(false) };
        let pipe = match job.phase {
            Phase::Command => s.pipe_out,
            Phase::Data if job.write => s.pipe_out,
            Phase::Data | Phase::Status => s.pipe_in,
        };
        let polled = self.host.bulk_poll(pipe);
        let fault = match polled {
            Poll::Pending if timer::now() < job.deadline => return Step::Pending,
            Poll::Pending => {
                self.host.bulk_cancel(pipe);
                true
            }
            Poll::Failed(Error::Gone) => return Step::Over(false),
            Poll::Failed(Error::Stall) if job.phase == Phase::Data => {
                // The device ended the data phase early: clear the halt and read
                // the status block, which says what happened.
                let ep = if job.write { s.ep_out } else { s.ep_in };
                if !self.clear_halt(index, pipe, ep) {
                    return self.lane_recover(index, job);
                }
                job.phase = Phase::Status;
                return self.lane_next(index, job, s, bounce, small);
            }
            Poll::Failed(_) => true,
            Poll::Data(n) => {
                match job.phase {
                    Phase::Command if n != CBW_LEN => true,
                    Phase::Status if n != CSW_LEN => true,
                    Phase::Command => {
                        job.phase = if job.bytes > 0 { Phase::Data } else { Phase::Status };
                        return self.lane_next(index, job, s, bounce, small);
                    }
                    Phase::Data => {
                        job.got = n;
                        job.phase = Phase::Status;
                        return self.lane_next(index, job, s, bounce, small);
                    }
                    Phase::Status => return self.lane_verify(index, job, small),
                }
            }
        };
        if fault { self.lane_recover(index, job) } else { Step::Pending }
    }

    /// Start the transfer for the phase the job has just moved into.
    fn lane_next(&mut self, index: usize, job: &mut Job, s: Storage, bounce: usize, small: usize) -> Step {
        let (pipe, at, len, us) = match job.phase {
            Phase::Command => (s.pipe_out, small, CBW_LEN, CBW_TIMEOUT_US),
            Phase::Data => (if job.write { s.pipe_out } else { s.pipe_in }, bounce, job.bytes, IO_TIMEOUT_US),
            Phase::Status => (s.pipe_in, small + CSW_AT, CSW_LEN, IO_TIMEOUT_US),
        };
        job.deadline = timer::now() + ticks(us);
        if self.host.bulk_start(pipe, at, len).is_ok() { Step::Pending } else { self.lane_recover(index, job) }
    }

    fn lane_verify(&mut self, index: usize, job: &mut Job, small: usize) -> Step {
        let mut csw = [0u8; CSW_LEN];
        dma::copy_out(small + CSW_AT, &mut csw);
        let signature = u32::from_le_bytes([csw[0], csw[1], csw[2], csw[3]]);
        let tag = u32::from_le_bytes([csw[4], csw[5], csw[6], csw[7]]);
        let residue = u32::from_le_bytes([csw[8], csw[9], csw[10], csw[11]]) as usize;
        if signature != CSW_SIGNATURE || tag != job.tag || csw[12] > 1 {
            return self.lane_recover(index, job);
        }
        if job.write {
            job.got = job.bytes.saturating_sub(residue);
        }
        if csw[12] == 0 && job.got == job.bytes {
            return Step::Over(true);
        }
        // A failed status, or fewer bytes than asked for: try the command again,
        // as the synchronous path does for a unit attention, a few times.
        self.lane_again(index, job)
    }

    fn lane_again(&mut self, index: usize, job: &mut Job) -> Step {
        if job.bytes == 0 {
            // A refused flush: who asked does it the plain way, which reads why it was refused.
            return Step::Over(false);
        }
        job.tries += 1;
        if job.tries >= LANE_TRIES {
            let name = self.disk_name(index, job.lun);
            println!("{name}: asynchronous {} failed", if job.write { "write" } else { "read" });
            return Step::Over(false);
        }
        if self.lane_start(index, job) { Step::Pending } else { Step::Over(false) }
    }

    /// A transport fault: reset recovery, then the command again if the device
    /// came back, a failed request if it did not.
    fn lane_recover(&mut self, index: usize, job: &mut Job) -> Step {
        match self.reset_recovery(index) {
            Fault::Reset => self.lane_again(index, job),
            _ => Step::Over(false),
        }
    }
}

/// The device went away: fail everything its lane holds, so no request waits for
/// a completion that cannot come.
fn lane_fail(key: u64) {
    let mut lanes = LANES.lock();
    let Some(l) = lanes.get_mut(&key) else { return };
    l.running = None;
    l.queued.clear();
    let reqs: alloc::vec::Vec<u64> = l.left.keys().copied().collect();
    l.left.clear();
    l.done.extend(reqs.into_iter().map(|r| (r, false)));
}

fn rw_cdb(write: bool, lba: u64, n: u32) -> ([u8; 16], usize) {
    let mut c = [0u8; 16];
    if lba + n as u64 <= 1 << 32 && n <= 0xFFFF {
        c[0] = if write { WRITE10 } else { READ10 };
        c[2..6].copy_from_slice(&(lba as u32).to_be_bytes());
        c[7..9].copy_from_slice(&(n as u16).to_be_bytes());
        (c, 10)
    } else {
        c[0] = if write { WRITE16 } else { READ16 };
        c[2..10].copy_from_slice(&lba.to_be_bytes());
        c[10..14].copy_from_slice(&n.to_be_bytes());
        (c, 16)
    }
}

fn model(inq: &[u8; 36]) -> String {
    let field = |b: &[u8]| -> String {
        let text: String = b.iter().map(|&c| if (0x20..0x7F).contains(&c) { c as char } else { ' ' }).collect();
        String::from(text.trim())
    };
    let (vendor, product) = (field(&inq[8..16]), field(&inq[16..32]));
    match (vendor.is_empty(), product.is_empty()) {
        (true, true) => String::from("USB disk"),
        (false, true) => vendor,
        (true, false) => product,
        (false, false) => format!("{vendor} {product}"),
    }
}

struct Disk {
    bus: u8,
    index: u8,
    lun: u8,
    generation: u32,
    block_size: usize,
    blocks: u64,
    read_only: bool,
}

impl Disk {
    fn check(&self, lba: u64, len: usize) -> Result<(), block::Error> {
        let n = (len / self.block_size) as u64;
        if len == 0 || !len.is_multiple_of(self.block_size) || lba.checked_add(n).is_none_or(|end| end > self.blocks) {
            return Err(block::Error::Range);
        }
        Ok(())
    }

    fn key(&self) -> u64 {
        lane_key(self.bus, self.index as usize)
    }

    fn with<R>(&self, f: impl FnOnce(&mut Bus<Controller>, usize, u8) -> Result<R, block::Error>) -> Result<R, block::Error> {
        let mut buses = BUSES.take().ok_or(block::Error::Busy)?;
        let bus = buses.get_mut(self.bus as usize).and_then(Option::as_mut).ok_or(block::Error::Gone)?;
        let index = self.index as usize;
        if !bus.lun(index, self.lun).is_some_and(|l| l.state == State::Ready && l.generation == self.generation) {
            return Err(block::Error::Gone);
        }
        f(bus, index, self.lun)
    }
}

impl block::Device for Disk {
    fn block_size(&self) -> usize {
        self.block_size
    }

    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), block::Error> {
        self.check(lba, buf.len())?;
        self.with(|bus, index, lun| bus.disk_read(index, lun, lba, buf))
    }

    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), block::Error> {
        if self.read_only {
            return Err(block::Error::ReadOnly);
        }
        self.check(lba, buf.len())?;
        self.with(|bus, index, lun| bus.disk_write(index, lun, lba, buf))
    }

    fn flush(&mut self) -> Result<(), block::Error> {
        if self.read_only {
            return Ok(());
        }
        self.with(|bus, index, lun| bus.disk_flush(index, lun))
    }

    fn queue_flush(&mut self, req: u64) -> block::Flush {
        if self.read_only {
            return block::Flush::Unsupported;
        }
        match self.with(|bus, index, lun| Ok(bus.lane_flush(index, lun, req))) {
            Ok(f) => f,
            Err(block::Error::Busy) => block::Flush::Busy,
            Err(_) => block::Flush::Unsupported,
        }
    }

    fn queues(&self) -> bool {
        LANES.lock().contains_key(&self.key())
    }

    fn room(&self) -> usize {
        LANES.lock().get(&self.key()).map_or(0, |l| LANE_DEPTH.saturating_sub(l.left.len()))
    }

    fn depth(&self) -> usize {
        LANE_DEPTH
    }

    fn queue(&mut self, req: u64, runs: &[(u64, u64, usize)], write: bool) -> bool {
        if self.read_only && write {
            return false;
        }
        self.with(|bus, index, lun| Ok(bus.lane_queue(index, lun, req, runs, write))).unwrap_or(false)
    }

    fn progress(&mut self, done: &mut dyn FnMut(u64, bool)) {
        let key = self.key();
        match self.with(|bus, index, _| {
            bus.lane_pump(index);
            Ok(())
        }) {
            Err(block::Error::Gone) => lane_fail(key),
            _ => {}
        }
        let finished: alloc::vec::Vec<(u64, bool)> = LANES.lock().get_mut(&key).map(|l| core::mem::take(&mut l.done)).unwrap_or_default();
        for (req, ok) in finished {
            done(req, ok);
        }
    }
}
