use alloc::vec;
use alloc::vec::Vec;

pub const SLOT_SIZE: u32 = 4096;
pub const MAX_SLOTS: u32 = 128;
pub const MAX_SLOTS_PER_SIDE: u32 = 64;
pub const VERSION: u16 = 8;
pub const VERSION_MIN: u16 = 3;
pub const MAGIC: u32 = fourcc(*b"VCHI");
pub const HEADER: u32 = 8;
pub const MAX_MESSAGE: u32 = SLOT_SIZE - HEADER;
pub const DEBUG_MAX: u32 = 11;
const CLAIMED: u32 = 0x4000_0000;

pub const PADDING: u32 = 0;
pub const CONNECT: u32 = 1;
pub const OPEN: u32 = 2;
pub const OPENACK: u32 = 3;
pub const CLOSE: u32 = 4;
pub const DATA: u32 = 5;
pub const BULK_RX: u32 = 6;
pub const BULK_TX: u32 = 7;
pub const BULK_RX_DONE: u32 = 8;
pub const BULK_TX_DONE: u32 = 9;
pub const PAUSE: u32 = 10;
pub const RESUME: u32 = 11;
pub const REMOTE_USE: u32 = 12;
pub const REMOTE_RELEASE: u32 = 13;
pub const REMOTE_USE_ACTIVE: u32 = 14;

pub const ZERO_MAGIC: usize = 0;
pub const ZERO_VERSION: usize = 4;
pub const ZERO_SIZE: usize = 8;
pub const ZERO_SLOT_SIZE: usize = 12;
pub const ZERO_MAX_SLOTS: usize = 16;
pub const ZERO_PER_SIDE: usize = 20;
pub const ZERO_PLATFORM: usize = 24;
pub const MASTER: usize = 32;
pub const SLAVE: usize = MASTER + SHARED_SIZE;
pub const SLOT_INFO: usize = SLAVE + SHARED_SIZE;
pub const SLOT_ZERO_SIZE: usize = SLOT_INFO + 4 * MAX_SLOTS as usize;

pub const INITIALISED: usize = 0;
pub const SLOT_FIRST: usize = 4;
pub const SLOT_LAST: usize = 8;
pub const SLOT_SYNC: usize = 12;
pub const TRIGGER: usize = 16;
pub const TX_POS: usize = 28;
pub const RECYCLE: usize = 32;
pub const SLOT_QUEUE_RECYCLE: usize = 44;
pub const SYNC_TRIGGER: usize = 48;
pub const SYNC_RELEASE: usize = 60;
pub const SLOT_QUEUE: usize = 72;
pub const DEBUG: usize = SLOT_QUEUE + 4 * MAX_SLOTS_PER_SIDE as usize;
pub const SHARED_SIZE: usize = DEBUG + 4 * DEBUG_MAX as usize;
pub const ARMED: usize = 0;
pub const FIRED: usize = 4;

const _: () = assert!(SHARED_SIZE == 372 && SLOT_ZERO_SIZE == 1288 && SLOT_ZERO_SIZE <= SLOT_SIZE as usize);

pub trait Memory {
    fn read32(&self, at: usize) -> u32;
    fn write32(&mut self, at: usize, value: u32);
    fn read(&self, at: usize, out: &mut [u8]);
    fn write(&mut self, at: usize, data: &[u8]);
    fn fence(&self);
    fn doorbell(&mut self);
}

pub const fn fourcc(c: [u8; 4]) -> u32 {
    u32::from_be_bytes(c)
}

pub const fn msgid(kind: u32, src: u32, dst: u32) -> u32 {
    kind << 24 | (src & 0xFFF) << 12 | (dst & 0xFFF)
}

pub const fn kind(id: u32) -> u32 {
    (id & !CLAIMED) >> 24
}

pub const fn src(id: u32) -> u32 {
    (id >> 12) & 0xFFF
}

pub const fn dst(id: u32) -> u32 {
    id & 0xFFF
}

pub const fn stride(size: u32) -> u32 {
    (size + 2 * HEADER - 1) & !(HEADER - 1)
}

pub fn slot_at(index: u32) -> usize {
    index as usize * SLOT_SIZE as usize
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Side {
    pub sync: u32,
    pub first: u32,
    pub last: u32,
}

impl Side {
    pub fn count(&self) -> u32 {
        self.last + 1 - self.first
    }

    fn owns(&self, slot: u32) -> bool {
        (self.first..=self.last).contains(&slot)
    }
}

pub fn split(slots: u32) -> Option<[Side; 2]> {
    let n = slots.checked_sub(1)?;
    let half = n / 2;
    if n < 4 || slots > MAX_SLOTS || half - 1 > MAX_SLOTS_PER_SIDE {
        return None;
    }
    Some([Side { sync: 1, first: 2, last: half }, Side { sync: 1 + half, first: 2 + half, last: n }])
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Opening,
    Open,
    Refused,
    Closed,
}

#[derive(Clone, Copy)]
struct Service {
    fourcc: u32,
    state: State,
    remote: u32,
    version: u16,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    Connected(u16),
    Opened { port: u32, fourcc: u32, version: u16 },
    Refused { port: u32, fourcc: u32 },
    Closed { port: u32, fourcc: u32 },
    Data { port: u32, data: Vec<u8> },
    Fault(&'static str),
}

pub struct Link {
    master: Side,
    slave: Side,
    tx_pos: u32,
    tx_slot: u32,
    used: u32,
    available: u32,
    rx_pos: u32,
    rx_slot: Option<u32>,
    connected: bool,
    paused: bool,
    version: u16,
    services: Vec<Service>,
    fault: Option<&'static str>,
    pub sent: u64,
    pub received: u64,
    pub dropped: u64,
    pub released: u64,
}

impl Link {
    pub fn init(mem: &mut impl Memory, slots: u32, platform: [u32; 2]) -> Option<Link> {
        let [master, slave] = split(slots)?;
        mem.write(0, &[0; SLOT_ZERO_SIZE]);
        mem.write32(ZERO_MAGIC, MAGIC);
        mem.write32(ZERO_VERSION, VERSION as u32 | (VERSION_MIN as u32) << 16);
        mem.write32(ZERO_SIZE, SLOT_ZERO_SIZE as u32);
        mem.write32(ZERO_SLOT_SIZE, SLOT_SIZE);
        mem.write32(ZERO_MAX_SLOTS, MAX_SLOTS);
        mem.write32(ZERO_PER_SIDE, MAX_SLOTS_PER_SIDE);
        mem.write32(ZERO_PLATFORM, platform[0]);
        mem.write32(ZERO_PLATFORM + 4, platform[1]);
        for (base, side) in [(MASTER, master), (SLAVE, slave)] {
            mem.write32(base + SLOT_SYNC, side.sync);
            mem.write32(base + SLOT_FIRST, side.first);
            mem.write32(base + SLOT_LAST, side.last);
        }
        for i in 0..slave.count() {
            mem.write32(SLAVE + SLOT_QUEUE + 4 * i as usize, slave.first + i);
        }
        mem.write32(SLAVE + SLOT_QUEUE_RECYCLE, slave.count());
        mem.write32(SLAVE + TX_POS, 0);
        mem.write32(SLAVE + SYNC_RELEASE + FIRED, 1);
        mem.write32(slot_at(slave.sync), msgid(PADDING, 0, 0));
        mem.write32(SLAVE + DEBUG, DEBUG_MAX);
        mem.fence();
        mem.write32(SLAVE + INITIALISED, 1);
        mem.fence();
        Some(Link {
            master,
            slave,
            tx_pos: 0,
            tx_slot: 0,
            used: 0,
            available: slave.count(),
            rx_pos: 0,
            rx_slot: None,
            connected: false,
            paused: false,
            version: 0,
            services: Vec::new(),
            fault: None,
            sent: 0,
            received: 0,
            dropped: 0,
            released: 0,
        })
    }

    pub fn sides(&self) -> [Side; 2] {
        [self.master, self.slave]
    }

    pub fn ready(&self, mem: &impl Memory) -> bool {
        mem.read32(MASTER + INITIALISED) != 0
    }

    pub fn versions(&self, mem: &impl Memory) -> (u16, u16) {
        let v = mem.read32(ZERO_VERSION);
        (v as u16, (v >> 16) as u16)
    }

    pub fn connected(&self) -> bool {
        self.connected
    }

    pub fn version(&self) -> u16 {
        self.version
    }

    pub fn fault(&self) -> Option<&'static str> {
        self.fault
    }

    pub fn state(&self, port: u32) -> Option<State> {
        self.services.get(port as usize).map(|s| s.state)
    }

    pub fn peer_version(&self, port: u32) -> Option<u16> {
        self.services.get(port as usize).map(|s| s.version)
    }

    pub fn free_slots(&self, mem: &impl Memory) -> u32 {
        mem.read32(SLAVE + SLOT_QUEUE_RECYCLE).wrapping_sub(self.used)
    }

    fn signal(mem: &mut impl Memory, event: usize) {
        mem.fence();
        mem.write32(event + FIRED, 1);
        mem.fence();
        if mem.read32(event + ARMED) != 0 {
            mem.doorbell();
        }
    }

    fn fits(&mut self, mem: &impl Memory, sizes: impl Iterator<Item = usize>) -> bool {
        self.available = mem.read32(SLAVE + SLOT_QUEUE_RECYCLE);
        let (mut pos, mut used) = (self.tx_pos, self.used);
        for size in sizes {
            if size > MAX_MESSAGE as usize {
                return false;
            }
            let st = stride(size as u32);
            let off = pos % SLOT_SIZE;
            if off != 0 && st > SLOT_SIZE - off {
                pos = pos.wrapping_add(SLOT_SIZE - off);
            }
            if pos.is_multiple_of(SLOT_SIZE) {
                if self.available.wrapping_sub(used) as i32 <= 0 {
                    return false;
                }
                used = used.wrapping_add(1);
            }
            pos = pos.wrapping_add(st);
        }
        true
    }

    fn put(&mut self, mem: &mut impl Memory, id: u32, data: &[u8]) {
        let st = stride(data.len() as u32);
        let off = self.tx_pos % SLOT_SIZE;
        if off != 0 && st > SLOT_SIZE - off {
            let at = slot_at(self.tx_slot) + off as usize;
            mem.write32(at + 4, SLOT_SIZE - off - HEADER);
            mem.write32(at, msgid(PADDING, 0, 0));
            self.tx_pos = self.tx_pos.wrapping_add(SLOT_SIZE - off);
        }
        if self.tx_pos.is_multiple_of(SLOT_SIZE) {
            let q = (self.tx_pos / SLOT_SIZE) % MAX_SLOTS_PER_SIDE;
            let slot = mem.read32(SLAVE + SLOT_QUEUE + 4 * q as usize);
            if !self.slave.owns(slot) {
                self.fault = Some("the firmware handed back a slot that is not ours");
                return;
            }
            self.tx_slot = slot;
            self.used = self.used.wrapping_add(1);
        }
        let at = slot_at(self.tx_slot) + (self.tx_pos % SLOT_SIZE) as usize;
        mem.write(at + HEADER as usize, data);
        mem.write32(at + 4, data.len() as u32);
        mem.write32(at, id);
        self.tx_pos = self.tx_pos.wrapping_add(st);
        self.sent += 1;
    }

    pub fn queue(&mut self, mem: &mut impl Memory, msgs: &[(u32, &[u8])]) -> bool {
        if self.fault.is_some() || self.paused || !self.fits(mem, msgs.iter().map(|m| m.1.len())) {
            return false;
        }
        for &(id, data) in msgs {
            self.put(mem, id, data);
            if self.fault.is_some() {
                return false;
            }
        }
        mem.fence();
        mem.write32(SLAVE + TX_POS, self.tx_pos);
        Self::signal(mem, MASTER + TRIGGER);
        true
    }

    pub fn connect(&mut self, mem: &mut impl Memory) -> bool {
        self.queue(mem, &[(msgid(CONNECT, 0, 0), &[])])
    }

    pub fn open(&mut self, mem: &mut impl Memory, fourcc: u32, version: u16, min: u16) -> Option<u32> {
        let port = self.services.len() as u32;
        let mut payload = [0u8; 12];
        payload[0..4].copy_from_slice(&fourcc.to_le_bytes());
        payload[8..10].copy_from_slice(&version.to_le_bytes());
        payload[10..12].copy_from_slice(&min.to_le_bytes());
        if !self.queue(mem, &[(msgid(OPEN, port, 0), &payload)]) {
            return None;
        }
        self.services.push(Service { fourcc, state: State::Opening, remote: 0, version: 0 });
        Some(port)
    }

    pub fn send(&mut self, mem: &mut impl Memory, port: u32, parts: &[&[u8]]) -> bool {
        let Some(s) = self.services.get(port as usize).filter(|s| s.state == State::Open) else { return false };
        let id = msgid(DATA, port, s.remote);
        let msgs: Vec<(u32, &[u8])> = parts.iter().map(|p| (id, *p)).collect();
        self.queue(mem, &msgs)
    }

    fn release(&mut self, mem: &mut impl Memory, slot: u32) {
        let r = mem.read32(MASTER + SLOT_QUEUE_RECYCLE);
        mem.write32(MASTER + SLOT_QUEUE + 4 * (r % MAX_SLOTS_PER_SIDE) as usize, slot);
        mem.fence();
        mem.write32(MASTER + SLOT_QUEUE_RECYCLE, r.wrapping_add(1));
        Self::signal(mem, MASTER + RECYCLE);
        self.released += 1;
    }

    fn stop(&mut self, why: &'static str, out: &mut Vec<Event>) {
        if self.fault.is_none() {
            self.fault = Some(why);
            out.push(Event::Fault(why));
        }
    }

    pub fn poll(&mut self, mem: &mut impl Memory) -> Vec<Event> {
        let mut out = Vec::new();
        if self.fault.is_some() {
            return out;
        }
        let end = mem.read32(MASTER + TX_POS);
        mem.fence();
        if (end.wrapping_sub(self.rx_pos) as i32) < 0 || !end.is_multiple_of(HEADER) {
            self.stop("the firmware's write position is not ahead of ours", &mut out);
            return out;
        }
        while self.rx_pos != end && self.fault.is_none() {
            let slot = match self.rx_slot {
                Some(s) => s,
                None => {
                    let q = (self.rx_pos / SLOT_SIZE) % MAX_SLOTS_PER_SIDE;
                    let s = mem.read32(MASTER + SLOT_QUEUE + 4 * q as usize);
                    if !self.master.owns(s) {
                        self.stop("the firmware queued a slot that is not its own", &mut out);
                        break;
                    }
                    self.rx_slot = Some(s);
                    s
                }
            };
            let off = self.rx_pos % SLOT_SIZE;
            let at = slot_at(slot) + off as usize;
            let id = mem.read32(at);
            let size = mem.read32(at + 4);
            if size > MAX_MESSAGE || off + stride(size) > SLOT_SIZE {
                self.stop("a message from the firmware runs past the end of its slot", &mut out);
                break;
            }
            if stride(size) > end.wrapping_sub(self.rx_pos) {
                self.stop("a message from the firmware runs past its write position", &mut out);
                break;
            }
            self.handle(mem, id, size, at + HEADER as usize, &mut out);
            self.rx_pos = self.rx_pos.wrapping_add(stride(size));
            if self.rx_pos.is_multiple_of(SLOT_SIZE) {
                self.release(mem, slot);
                self.rx_slot = None;
            }
        }
        out
    }

    fn handle(&mut self, mem: &mut impl Memory, id: u32, size: u32, at: usize, out: &mut Vec<Event>) {
        let port = dst(id);
        let from = src(id);
        match kind(id) {
            PADDING => {}
            CONNECT => {
                self.connected = true;
                self.version = self.versions(mem).0;
                out.push(Event::Connected(self.version));
            }
            OPEN => {
                self.queue(mem, &[(msgid(CLOSE, 0, from), &[])]);
            }
            OPENACK => {
                if let Some(s) = self.services.get_mut(port as usize).filter(|s| s.state == State::Opening) {
                    s.remote = from;
                    s.version = if size >= 2 { mem.read32(at) as u16 } else { 0 };
                    s.state = State::Open;
                    out.push(Event::Opened { port, fourcc: s.fourcc, version: s.version });
                }
            }
            CLOSE => {
                let Some(s) = self.services.get_mut(port as usize) else { return };
                match s.state {
                    State::Opening => {
                        s.state = State::Refused;
                        out.push(Event::Refused { port, fourcc: s.fourcc });
                    }
                    State::Open if s.remote == from => {
                        s.state = State::Closed;
                        let (fourcc, remote) = (s.fourcc, s.remote);
                        self.queue(mem, &[(msgid(CLOSE, port, remote), &[])]);
                        out.push(Event::Closed { port, fourcc });
                    }
                    _ => {}
                }
            }
            DATA => match self.services.get(port as usize) {
                Some(s) if s.state == State::Open && s.remote == from => {
                    let mut data = vec![0u8; size as usize];
                    mem.read(at, &mut data);
                    self.received += 1;
                    out.push(Event::Data { port, data });
                }
                _ => self.dropped += 1,
            },
            PAUSE => {
                self.queue(mem, &[(msgid(PAUSE, 0, 0), &[])]);
                self.paused = true;
            }
            RESUME => self.paused = false,
            REMOTE_USE => {
                self.queue(mem, &[(msgid(REMOTE_USE_ACTIVE, 0, 0), &[])]);
            }
            REMOTE_RELEASE | REMOTE_USE_ACTIVE => {}
            _ => self.dropped += 1,
        }
    }
}
