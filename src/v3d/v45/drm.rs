use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::heap::{Heap, PAGE};

pub const ENOENT: i64 = -2;
pub const EIO: i64 = -5;
pub const ENOMEM: i64 = -12;
pub const EACCES: i64 = -13;
pub const EFAULT: i64 = -14;
pub const ENODEV: i64 = -19;
pub const EINVAL: i64 = -22;
pub const ENOTTY: i64 = -25;
pub const ETIME: i64 = -62;
pub const BLOCK: i64 = i64::MIN;

pub const DRM_TYPE: u64 = 0x64;
pub const NR_VERSION: u64 = 0x00;
pub const NR_GEM_CLOSE: u64 = 0x09;
pub const NR_GET_CAP: u64 = 0x0c;
pub const NR_SUBMIT_CL: u64 = 0x40;
pub const NR_WAIT_BO: u64 = 0x41;
pub const NR_CREATE_BO: u64 = 0x42;
pub const NR_MMAP_BO: u64 = 0x43;
pub const NR_GET_PARAM: u64 = 0x44;
pub const NR_GET_BO_OFFSET: u64 = 0x45;
pub const NR_SUBMIT_TFU: u64 = 0x46;
pub const NR_SUBMIT_CSD: u64 = 0x47;
pub const NR_SYNC_FENCE: u64 = 0x7f;
pub const NR_SYNCOBJ_CREATE: u64 = 0xbf;
pub const NR_SYNCOBJ_DESTROY: u64 = 0xc0;
pub const NR_SYNCOBJ_WAIT: u64 = 0xc3;
pub const NR_SYNCOBJ_RESET: u64 = 0xc4;
pub const NR_SYNCOBJ_SIGNAL: u64 = 0xc5;
pub const NR_SYNCOBJ_TRANSFER: u64 = 0xcc;

pub const PARAM_UIFCFG: u32 = 0;
pub const PARAM_HUB_IDENT1: u32 = 1;
pub const PARAM_HUB_IDENT2: u32 = 2;
pub const PARAM_HUB_IDENT3: u32 = 3;
pub const PARAM_CORE0_IDENT0: u32 = 4;
pub const PARAM_CORE0_IDENT1: u32 = 5;
pub const PARAM_CORE0_IDENT2: u32 = 6;
pub const PARAM_SUPPORTS_TFU: u32 = 7;
pub const PARAM_SUPPORTS_CSD: u32 = 8;
pub const PARAM_SUPPORTS_CACHE_FLUSH: u32 = 9;
pub const PARAM_SUPPORTS_PERFMON: u32 = 10;
pub const PARAM_SUPPORTS_MULTISYNC_EXT: u32 = 11;
pub const PARAM_SUPPORTS_CPU_QUEUE: u32 = 12;
pub const PARAM_MAX_PERF_COUNTERS: u32 = 13;
pub const PARAM_SUPPORTS_SUPER_PAGES: u32 = 14;
pub const PARAM_GLOBAL_RESET_COUNTER: u32 = 15;
pub const PARAM_CONTEXT_RESET_COUNTER: u32 = 16;

pub const SUBMIT_CL_FLUSH_CACHE: u32 = 1;
pub const SYNC_CREATE_SIGNALED: u32 = 1;
pub const SYNC_WAIT_ALL: u32 = 1;
pub const SYNC_WAIT_FOR_SUBMIT: u32 = 2;
pub const SYNC_WAIT_AVAILABLE: u32 = 4;
pub const SYNC_WAIT_DEADLINE: u32 = 8;

pub const MAX_BO_SIZE: u64 = 64 << 20;
pub const MAX_JOBS: usize = 16;
pub const MAX_BOS: u32 = 4096;
pub const MAX_SYNCS: u32 = 256;
pub const WATCHDOG_NS: u64 = 500_000_000;
pub const STEP_LIMIT_NS: u64 = 10_000_000_000;
pub const OVERFLOW_SIZE: u64 = 256 << 10;
pub const OVERFLOW_MAX: u32 = 32;
pub const FAULTS_SHOWN: u32 = 8;
pub const MAP_SHIFT: u32 = 32;
pub const PTE_BYTES: u64 = 4;
pub const NAME: &[u8] = b"v3d";
pub const DATE: &[u8] = b"20261209";
pub const DESC: &[u8] = b"Bramble V3D 4.2 and 7.1";

pub trait Env {
    fn zero(&mut self, phys: u64, len: u64);
    fn write32(&mut self, phys: u64, value: u32);
    fn read32(&mut self, phys: u64) -> u32;
    fn bus(&self, phys: u64) -> u64;
    fn barrier(&mut self);
    fn log(&mut self, line: &str);
}

pub trait User {
    fn read(&mut self, at: u64, len: u64) -> Option<Vec<u8>>;
    fn write(&mut self, at: u64, data: &[u8]) -> bool;
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Ident {
    pub uifcfg: u32,
    pub hub: [u32; 4],
    pub core: [u32; 3],
}

impl Ident {
    pub fn version(&self) -> (u32, u32) {
        (self.core[0] >> 24, self.core[1] & 0xF)
    }

    pub fn slices(&self) -> u32 {
        (self.core[1] >> 4) & 0xF
    }

    pub fn qpus(&self) -> u32 {
        self.slices() * ((self.core[1] >> 8) & 0xF)
    }

    pub fn revision(&self) -> u32 {
        (self.hub[3] >> 8) & 0xFF
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Caps {
    pub tfu: bool,
    pub csd: bool,
    pub clean: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Bin,
    Render,
    Tfu,
    Csd,
    Clean,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TfuRegs {
    pub icfg: u32,
    pub iia: u32,
    pub iis: u32,
    pub ica: u32,
    pub iua: u32,
    pub ioa: u32,
    pub ios: u32,
    pub ioc: u32,
    pub coef: [u32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Bin { start: u32, end: u32, qma: u32, qms: u32, qts: u32 },
    Render { start: u32, end: u32 },
    Tfu(TfuRegs),
    Csd([u32; 7]),
    Clean,
}

impl Step {
    pub fn unit(&self) -> Unit {
        match self {
            Step::Bin { .. } => Unit::Bin,
            Step::Render { .. } => Unit::Render,
            Step::Tfu(_) => Unit::Tfu,
            Step::Csd(_) => Unit::Csd,
            Step::Clean => Unit::Clean,
        }
    }
}

#[derive(Default, Debug)]
pub struct Events {
    pub done: Vec<Unit>,
    pub out_of_memory: bool,
    pub fault: Option<String>,
    pub error: Option<String>,
}

pub trait Hw {
    fn ident(&self) -> Ident;
    fn caps(&self) -> Caps;
    fn reach(&self) -> u64;
    fn pte(&self, bus: u64) -> u32;
    fn pte_none(&self) -> u32;
    fn setup(&mut self, table_bus: u64, scratch_bus: u64) -> Result<(), &'static str>;
    fn flush_tlb(&mut self) -> Result<(), &'static str>;
    fn start(&mut self, step: &Step) -> Result<bool, &'static str>;
    fn progress(&mut self, unit: Unit) -> Option<u64>;
    fn events(&mut self) -> Events;
    fn give_memory(&mut self, va: u32, size: u32);
    fn refuse_memory(&mut self);
    fn reset(&mut self) -> Result<(), &'static str>;
    fn quiesce(&mut self);
    fn state(&mut self) -> String;
}

pub struct Layout {
    pub pool: (u64, u64),
    pub table: u64,
    pub scratch: u64,
    pub va: (u64, u64),
}

impl Layout {
    pub fn new(start: u64, end: u64, va_end: u64) -> Option<Layout> {
        let table_size = (va_end / PAGE * PTE_BYTES).next_multiple_of(PAGE);
        if !start.is_multiple_of(PAGE) || end <= start || end - start < table_size + PAGE + (8 << 20) || va_end > 1 << 32 {
            return None;
        }
        Some(Layout { pool: (start + table_size + PAGE, end), table: start, scratch: start + table_size, va: (64 << 10, va_end) })
    }

    pub fn entries(&self) -> u64 {
        self.va.1 / PAGE
    }
}

struct Bo {
    pieces: Vec<(u64, u64)>,
    size: u64,
    va: u64,
    refs: u32,
    last: u64,
    kernel: bool,
}

struct Client {
    handles: BTreeMap<u32, u32>,
    next: u32,
    syncs: BTreeMap<u32, Option<u64>>,
    next_sync: u32,
    resets: u32,
}

struct Job {
    seqno: u64,
    client: u32,
    steps: VecDeque<Step>,
    bos: Vec<u32>,
    extra: Vec<u32>,
    fed: u32,
}

struct Running {
    job: Job,
    unit: Unit,
    deadline: u64,
    limit: u64,
    seen: Option<u64>,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct Stats {
    pub submitted: u64,
    pub finished: u64,
    pub failed: u64,
    pub rejected: u64,
    pub resets: u32,
    pub faults: u32,
    pub overflow: u32,
}

pub struct Call {
    pub nr: u64,
    pub dir: u64,
    pub buf: Vec<u8>,
    pub list: Vec<u32>,
    pub out: Vec<(u64, Vec<u8>)>,
}

type Freed = (Vec<(u64, u64)>, u64, u64);

pub struct Device<H: Hw, E: Env> {
    pub hw: H,
    pub env: E,
    ident: Ident,
    caps: Caps,
    layout: Layout,
    pool: Heap,
    vas: Heap,
    bos: BTreeMap<u32, Bo>,
    next_bo: u32,
    clients: BTreeMap<u32, Client>,
    next_client: u32,
    queue: VecDeque<Job>,
    running: Option<Running>,
    emitted: u64,
    finished: u64,
    pending: Vec<Freed>,
    tlb_dirty: bool,
    in_irq: bool,
    owed: bool,
    pub stats: Stats,
    dead: Option<&'static str>,
}

pub fn get_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

pub fn get_u64(b: &[u8], at: usize) -> u64 {
    get_u32(b, at) as u64 | (get_u32(b, at + 4) as u64) << 32
}

pub fn put_u32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

pub fn put_u64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

pub fn pieces(pool: &mut Heap, size: u64) -> Option<Vec<(u64, u64)>> {
    let size = size.checked_next_multiple_of(PAGE).filter(|&s| s > 0)?;
    if pool.available() < size {
        return None;
    }
    if let Some(at) = pool.alloc(size) {
        return Some(alloc::vec![(at, size)]);
    }
    let mut got = Vec::new();
    let mut left = size;
    while left > 0 {
        let (at, len) = pool.free.pop()?;
        let take = len.min(left);
        if take < len {
            pool.free.push((at, len - take));
        }
        got.push((at + len - take, take));
        left -= take;
    }
    got.reverse();
    Some(got)
}

fn shape(nr: u64, size: usize) -> Option<u64> {
    let (dir, sizes): (u64, &[usize]) = match nr {
        NR_VERSION => (3, &[64]),
        NR_GEM_CLOSE => (1, &[8]),
        NR_GET_CAP => (3, &[16]),
        NR_SYNCOBJ_CREATE | NR_SYNCOBJ_DESTROY | NR_GET_BO_OFFSET => (3, &[8]),
        NR_SYNCOBJ_WAIT => (3, &[32, 40]),
        NR_SYNCOBJ_RESET | NR_SYNCOBJ_SIGNAL | NR_SYNC_FENCE | NR_WAIT_BO | NR_CREATE_BO | NR_MMAP_BO | NR_GET_PARAM => (3, &[16]),
        NR_SYNCOBJ_TRANSFER => (3, &[32]),
        NR_SUBMIT_CL => (3, &[72]),
        NR_SUBMIT_TFU => (1, &[80, 88]),
        NR_SUBMIT_CSD => (1, &[88]),
        _ => return None,
    };
    sizes.contains(&size).then_some(dir)
}

pub fn parse(request: u64, arg: u64, user: &mut dyn User) -> Result<Call, i64> {
    let (dir, size, kind, nr) = (request >> 30, ((request >> 16) & 0x3FFF) as usize, (request >> 8) & 0xFF, request & 0xFF);
    if kind != DRM_TYPE {
        return Err(ENOTTY);
    }
    if shape(nr, size) != Some(dir) {
        return Err(EINVAL);
    }
    let buf = user.read(arg, size as u64).ok_or(EFAULT)?;
    let array = match nr {
        NR_SUBMIT_CL => Some((get_u64(&buf, 40), get_u32(&buf, 48), MAX_BOS)),
        NR_SUBMIT_CSD => Some((get_u64(&buf, 48), get_u32(&buf, 56), MAX_BOS)),
        NR_SYNCOBJ_WAIT => Some((get_u64(&buf, 0), get_u32(&buf, 16), MAX_SYNCS)),
        NR_SYNCOBJ_RESET | NR_SYNCOBJ_SIGNAL => Some((get_u64(&buf, 0), get_u32(&buf, 8), MAX_SYNCS)),
        _ => None,
    };
    let mut list = Vec::new();
    if let Some((at, count, max)) = array {
        if count > max {
            return Err(EINVAL);
        }
        if count > 0 {
            let raw = user.read(at, count as u64 * 4).ok_or(EFAULT)?;
            list = raw.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
        }
    }
    Ok(Call { nr, dir, buf, list, out: Vec::new() })
}

pub fn finish(call: &Call, arg: u64, result: i64, user: &mut dyn User) -> i64 {
    if result != 0 {
        return result;
    }
    if call.dir & 2 != 0 && !user.write(arg, &call.buf) {
        return EFAULT;
    }
    for (at, data) in &call.out {
        if !data.is_empty() && !user.write(*at, data) {
            return EFAULT;
        }
    }
    0
}

impl<H: Hw, E: Env> Device<H, E> {
    pub fn new(hw: H, env: E, layout: Layout) -> Result<Self, &'static str> {
        let ident = hw.ident();
        let caps = hw.caps();
        let pool = Heap::new(layout.pool.0, layout.pool.1 - layout.pool.0);
        let vas = Heap::new(layout.va.0, layout.va.1 - layout.va.0);
        let mut d = Device {
            hw,
            env,
            ident,
            caps,
            layout,
            pool,
            vas,
            bos: BTreeMap::new(),
            next_bo: 1,
            clients: BTreeMap::new(),
            next_client: 1,
            queue: VecDeque::new(),
            running: None,
            emitted: 0,
            finished: 0,
            pending: Vec::new(),
            tlb_dirty: false,
            in_irq: false,
            owed: false,
            stats: Stats::default(),
            dead: None,
        };
        if d.env.bus(d.layout.pool.1 - 1) >= d.hw.reach() || d.env.bus(d.layout.table) % PAGE != 0 {
            return Err("its memory lies outside what the GPU can reach");
        }
        let none = d.hw.pte_none();
        let table = d.layout.table;
        for i in 0..d.layout.entries() {
            d.env.write32(table + i * PTE_BYTES, none);
        }
        d.env.zero(d.layout.scratch, PAGE);
        d.env.barrier();
        let (table, scratch) = (d.env.bus(table), d.env.bus(d.layout.scratch));
        if let Err(why) = d.hw.setup(table, scratch).and_then(|_| d.hw.flush_tlb()) {
            d.hw.quiesce();
            return Err(why);
        }
        Ok(d)
    }

    pub fn ident(&self) -> Ident {
        self.ident
    }

    pub fn dead(&self) -> Option<&'static str> {
        self.dead
    }

    pub fn memory(&self) -> (u64, u64) {
        (self.pool.available(), self.layout.pool.1 - self.layout.pool.0)
    }

    pub fn counts(&self) -> (u64, u64, usize) {
        (self.emitted, self.finished, self.bos.len())
    }

    pub fn open(&mut self) -> Option<u32> {
        if self.dead.is_some() {
            return None;
        }
        let id = self.next_client;
        self.next_client = self.next_client.wrapping_add(1).max(1);
        self.clients.insert(id, Client { handles: BTreeMap::new(), next: 1, syncs: BTreeMap::new(), next_sync: 1, resets: 0 });
        Some(id)
    }

    pub fn close(&mut self, client: u32) {
        if let Some(c) = self.clients.remove(&client) {
            for bo in c.handles.into_values() {
                self.unref(bo);
            }
        }
    }

    pub fn map(&mut self, client: u32, offset: u64, len: u64) -> Result<(Vec<u64>, u64, u32), i64> {
        let id = u32::try_from(offset >> MAP_SHIFT).map_err(|_| EINVAL)?;
        if offset & ((1 << MAP_SHIFT) - 1) != 0 || !self.clients.get(&client).is_some_and(|c| c.handles.values().any(|&b| b == id)) {
            return Err(EINVAL);
        }
        let bo = self.bos.get_mut(&id).ok_or(EINVAL)?;
        if bo.kernel {
            return Err(EACCES);
        }
        if len == 0 || len > bo.size {
            return Err(EINVAL);
        }
        bo.refs += 1;
        let pages = bo.pieces.iter().flat_map(|&(at, n)| (0..n / PAGE).map(move |i| at + i * PAGE)).collect();
        Ok((pages, bo.size, id))
    }

    pub fn unref(&mut self, id: u32) {
        let Some(bo) = self.bos.get_mut(&id) else { return };
        bo.refs -= 1;
        if bo.refs > 0 {
            return;
        }
        let Some(bo) = self.bos.remove(&id) else { return };
        let none = self.hw.pte_none();
        let table = self.layout.table;
        for page in 0..bo.size / PAGE {
            self.env.write32(table + (bo.va / PAGE + page) * PTE_BYTES, none);
        }
        self.env.barrier();
        self.tlb_dirty = true;
        self.pending.push((bo.pieces, bo.va, bo.size));
        if self.running.is_none() {
            self.settle();
        }
    }

    fn settle(&mut self) {
        if self.dead.is_some() || (!self.tlb_dirty && self.pending.is_empty()) {
            return;
        }
        if let Err(why) = self.hw.flush_tlb() {
            self.kill("its MMU did not flush its TLB", why);
            return;
        }
        self.tlb_dirty = false;
        for (pieces, va, size) in core::mem::take(&mut self.pending) {
            for (at, n) in pieces {
                self.pool.release(at, n);
            }
            self.vas.release(va, size);
        }
    }

    fn kill(&mut self, what: &'static str, why: &str) {
        if self.dead.is_some() {
            return;
        }
        self.env.log(&format!("v3d: the GPU is off: {what} ({why}); apps that open OpenGL now draw with softpipe"));
        self.dead = Some(what);
        self.owed = false;
        self.hw.quiesce();
        if let Some(r) = self.running.take() {
            self.retire(r.job, false);
        }
        while let Some(job) = self.queue.pop_front() {
            self.retire(job, false);
        }
    }

    fn alloc_bo(&mut self, size: u64, kernel: bool) -> Result<u32, i64> {
        let size = size.checked_next_multiple_of(PAGE).filter(|&s| s > 0).ok_or(EINVAL)?;
        let pieces = match pieces(&mut self.pool, size) {
            Some(p) => p,
            None if !self.pending.is_empty() && self.running.is_some() => return Err(BLOCK),
            None => return Err(ENOMEM),
        };
        let Some(va) = self.vas.alloc(size) else {
            for (at, n) in pieces {
                self.pool.release(at, n);
            }
            return Err(if self.pending.is_empty() { ENOMEM } else { BLOCK });
        };
        for &(at, n) in &pieces {
            self.env.zero(at, n);
        }
        let table = self.layout.table;
        let mut page = va / PAGE;
        for &(at, n) in &pieces {
            for i in 0..n / PAGE {
                let pte = self.hw.pte(self.env.bus(at + i * PAGE));
                self.env.write32(table + page * PTE_BYTES, pte);
                page += 1;
            }
        }
        self.env.barrier();
        self.tlb_dirty = true;
        let id = self.next_bo;
        self.next_bo = self.next_bo.checked_add(1).ok_or(ENOMEM)?;
        self.bos.insert(id, Bo { pieces, size, va, refs: 1, last: 0, kernel });
        Ok(id)
    }

    fn lookup(&self, client: u32, handle: u32) -> Option<u32> {
        self.clients.get(&client)?.handles.get(&handle).copied()
    }

    fn sync_ok(&self, client: u32, handle: u32) -> bool {
        handle == 0 || self.clients.get(&client).is_some_and(|c| c.syncs.contains_key(&handle))
    }

    fn signaled(&self, fence: Option<u64>) -> bool {
        fence.is_some_and(|f| f <= self.finished)
    }

    pub fn call(&mut self, client: u32, call: &mut Call, now: u64, retry: &mut Option<u64>) -> i64 {
        if !self.clients.contains_key(&client) {
            return ENODEV;
        }
        self.service(now);
        let b = &mut call.buf;
        match call.nr {
            NR_VERSION => {
                let mut out = Vec::new();
                for (at, text) in [(16, NAME), (32, DATE), (48, DESC)] {
                    let room = get_u64(b, at) as usize;
                    let ptr = get_u64(b, at + 8);
                    if room > 0 && ptr != 0 {
                        out.push((ptr, text[..text.len().min(room)].to_vec()));
                    }
                    put_u64(b, at, text.len() as u64);
                }
                put_u32(b, 0, 1);
                put_u32(b, 4, 0);
                put_u32(b, 8, 0);
                call.out = out;
                0
            }
            NR_GEM_CLOSE => match self.clients.get_mut(&client).and_then(|c| c.handles.remove(&get_u32(b, 0))) {
                Some(id) => {
                    self.unref(id);
                    0
                }
                None => EINVAL,
            },
            NR_GET_CAP => EINVAL,
            NR_GET_PARAM => self.get_param(client, b),
            NR_CREATE_BO => self.create_bo(client, b),
            NR_MMAP_BO => {
                if get_u32(b, 4) != 0 {
                    return EINVAL;
                }
                match self.lookup(client, get_u32(b, 0)) {
                    Some(id) => {
                        put_u64(b, 8, (id as u64) << MAP_SHIFT);
                        0
                    }
                    None => EINVAL,
                }
            }
            NR_GET_BO_OFFSET => match self.lookup(client, get_u32(b, 0)) {
                Some(id) => {
                    put_u32(b, 4, self.bos[&id].va as u32);
                    0
                }
                None => EINVAL,
            },
            NR_WAIT_BO => {
                if get_u32(b, 4) != 0 {
                    return EINVAL;
                }
                match self.lookup(client, get_u32(b, 0)) {
                    Some(id) => {
                        let last = self.bos[&id].last;
                        let timeout = get_u64(b, 8);
                        self.wait_until(|d| last <= d.finished, timeout, true, now, retry)
                    }
                    None => EINVAL,
                }
            }
            NR_SUBMIT_CL => self.submit_cl(client, b, &call.list, now),
            NR_SUBMIT_TFU => self.submit_tfu(client, b, now),
            NR_SUBMIT_CSD => self.submit_csd(client, b, &call.list, now),
            NR_SYNCOBJ_CREATE => {
                let flags = get_u32(b, 4);
                if flags & !SYNC_CREATE_SIGNALED != 0 {
                    return EINVAL;
                }
                let Some(c) = self.clients.get_mut(&client) else { return ENODEV };
                if c.syncs.len() >= 4096 {
                    return ENOMEM;
                }
                let handle = c.next_sync;
                let Some(next) = c.next_sync.checked_add(1) else { return ENOMEM };
                c.next_sync = next;
                c.syncs.insert(handle, (flags & SYNC_CREATE_SIGNALED != 0).then_some(0));
                put_u32(b, 0, handle);
                0
            }
            NR_SYNCOBJ_DESTROY => {
                if get_u32(b, 4) != 0 {
                    return EINVAL;
                }
                match self.clients.get_mut(&client).and_then(|c| c.syncs.remove(&get_u32(b, 0))) {
                    Some(_) => 0,
                    None => EINVAL,
                }
            }
            NR_SYNCOBJ_WAIT => self.sync_wait(client, b, &call.list, now, retry),
            NR_SYNCOBJ_RESET | NR_SYNCOBJ_SIGNAL => {
                if get_u32(b, 12) != 0 || call.list.is_empty() {
                    return EINVAL;
                }
                let value = if call.nr == NR_SYNCOBJ_SIGNAL { Some(0) } else { None };
                let Some(c) = self.clients.get_mut(&client) else { return ENODEV };
                if call.list.iter().any(|h| !c.syncs.contains_key(h)) {
                    return EINVAL;
                }
                for h in &call.list {
                    c.syncs.insert(*h, value);
                }
                0
            }
            NR_SYNCOBJ_TRANSFER => {
                let (src, dst) = (get_u32(b, 0), get_u32(b, 4));
                if get_u64(b, 8) != 0 || get_u64(b, 16) != 0 || get_u32(b, 24) != 0 || get_u32(b, 28) != 0 {
                    return EINVAL;
                }
                let Some(c) = self.clients.get_mut(&client) else { return ENODEV };
                match (c.syncs.get(&src).copied(), c.syncs.contains_key(&dst)) {
                    (Some(Some(fence)), true) => {
                        c.syncs.insert(dst, Some(fence));
                        0
                    }
                    (Some(None), true) => EINVAL,
                    _ => ENOENT,
                }
            }
            NR_SYNC_FENCE => {
                let (handle, set, fence) = (get_u32(b, 0), get_u32(b, 4), get_u64(b, 8));
                let (emitted, finished) = (self.emitted, self.finished);
                let Some(c) = self.clients.get_mut(&client) else { return ENODEV };
                let Some(slot) = c.syncs.get_mut(&handle) else { return EINVAL };
                match set {
                    0 => match *slot {
                        Some(f) => {
                            put_u64(b, 8, if f <= finished { 0 } else { f });
                            0
                        }
                        None => EINVAL,
                    },
                    1 if fence <= emitted => {
                        *slot = Some(fence);
                        0
                    }
                    _ => EINVAL,
                }
            }
            _ => EINVAL,
        }
    }

    fn get_param(&self, client: u32, b: &mut [u8]) -> i64 {
        if get_u32(b, 4) != 0 {
            return EINVAL;
        }
        let id = self.ident;
        let value = match get_u32(b, 0) {
            PARAM_UIFCFG => id.uifcfg as u64,
            PARAM_HUB_IDENT1 => id.hub[1] as u64,
            PARAM_HUB_IDENT2 => id.hub[2] as u64,
            PARAM_HUB_IDENT3 => id.hub[3] as u64,
            PARAM_CORE0_IDENT0 => id.core[0] as u64,
            PARAM_CORE0_IDENT1 => id.core[1] as u64,
            PARAM_CORE0_IDENT2 => id.core[2] as u64,
            PARAM_SUPPORTS_TFU => self.caps.tfu as u64,
            PARAM_SUPPORTS_CSD => (self.caps.csd && self.caps.clean) as u64,
            PARAM_SUPPORTS_CACHE_FLUSH => self.caps.clean as u64,
            PARAM_SUPPORTS_PERFMON | PARAM_SUPPORTS_MULTISYNC_EXT | PARAM_SUPPORTS_CPU_QUEUE | PARAM_MAX_PERF_COUNTERS | PARAM_SUPPORTS_SUPER_PAGES => 0,
            PARAM_GLOBAL_RESET_COUNTER => self.stats.resets as u64,
            PARAM_CONTEXT_RESET_COUNTER => self.clients.get(&client).map_or(0, |c| c.resets) as u64,
            _ => return EINVAL,
        };
        put_u64(b, 8, value);
        0
    }

    fn create_bo(&mut self, client: u32, b: &mut [u8]) -> i64 {
        let (size, flags) = (get_u32(b, 0) as u64, get_u32(b, 4));
        if flags != 0 || size == 0 || size > MAX_BO_SIZE {
            return EINVAL;
        }
        if self.dead.is_some() {
            return ENODEV;
        }
        let Some(c) = self.clients.get(&client) else { return ENODEV };
        let handle = c.next;
        if handle == u32::MAX {
            return ENOMEM;
        }
        let id = match self.alloc_bo(size, false) {
            Ok(id) => id,
            Err(e) => return e,
        };
        let Some(c) = self.clients.get_mut(&client) else { return ENODEV };
        c.next += 1;
        c.handles.insert(handle, id);
        put_u32(b, 8, handle);
        put_u32(b, 12, self.bos[&id].va as u32);
        0
    }

    fn hold(&mut self, client: u32, handles: &[u32]) -> Result<Vec<u32>, i64> {
        let mut ids = Vec::with_capacity(handles.len());
        for &h in handles {
            match self.lookup(client, h) {
                Some(id) => ids.push(id),
                None => return Err(EINVAL),
            }
        }
        for id in &ids {
            if let Some(bo) = self.bos.get_mut(id) {
                bo.refs += 1;
            }
        }
        Ok(ids)
    }

    fn inside(&self, ids: &[u32], at: u32, end: bool) -> bool {
        ids.iter().filter_map(|id| self.bos.get(id)).any(|bo| {
            let (s, e) = (bo.va, bo.va + bo.size);
            let at = at as u64;
            if end { s < at && at <= e } else { s <= at && at < e }
        })
    }

    fn reject(&mut self, why: &str) -> i64 {
        self.stats.rejected += 1;
        if self.stats.rejected <= FAULTS_SHOWN as u64 {
            self.env.log(&format!("v3d: rejected a job: {why}"));
        }
        EINVAL
    }

    fn enqueue(&mut self, client: u32, steps: VecDeque<Step>, bos: Vec<u32>, out_sync: u32, now: u64) -> u64 {
        self.emitted += 1;
        let seqno = self.emitted;
        for id in &bos {
            if let Some(bo) = self.bos.get_mut(id) {
                bo.last = seqno;
            }
        }
        if out_sync != 0
            && let Some(c) = self.clients.get_mut(&client)
        {
            c.syncs.insert(out_sync, Some(seqno));
        }
        self.stats.submitted += 1;
        self.queue.push_back(Job { seqno, client, steps, bos, extra: Vec::new(), fed: 0 });
        self.service(now);
        seqno
    }

    fn admit(&self) -> Result<(), i64> {
        if self.dead.is_some() {
            return Err(EIO);
        }
        if self.queue.len() >= MAX_JOBS {
            return Err(BLOCK);
        }
        Ok(())
    }

    fn submit_cl(&mut self, client: u32, b: &mut [u8], handles: &[u32], now: u64) -> i64 {
        let w = |i: usize| get_u32(b, i * 4);
        let (bcl_start, bcl_end, rcl_start, rcl_end) = (w(0), w(1), w(2), w(3));
        let (in_bcl, in_rcl, out_sync, qma, qms, qts) = (w(4), w(5), w(6), w(7), w(8), w(9));
        let (flags, perfmon, pad, ext) = (get_u32(b, 52), get_u32(b, 56), get_u32(b, 60), get_u64(b, 64));
        if flags & !SUBMIT_CL_FLUSH_CACHE != 0 || perfmon != 0 || pad != 0 || ext != 0 {
            return EINVAL;
        }
        if flags & SUBMIT_CL_FLUSH_CACHE != 0 && !self.caps.clean {
            return EINVAL;
        }
        if rcl_end <= rcl_start || bcl_end < bcl_start || handles.is_empty() {
            return self.reject("empty or reversed command list");
        }
        if ![in_bcl, in_rcl, out_sync].iter().all(|&s| self.sync_ok(client, s)) {
            return EINVAL;
        }
        if let Err(e) = self.admit() {
            return e;
        }
        let ids = match self.hold(client, handles) {
            Ok(ids) => ids,
            Err(e) => return e,
        };
        let binning = bcl_end > bcl_start;
        let fits = self.inside(&ids, rcl_start, false)
            && self.inside(&ids, rcl_end, true)
            && (!binning || (self.inside(&ids, bcl_start, false) && self.inside(&ids, bcl_end, true)));
        if !fits {
            for id in ids {
                self.unref(id);
            }
            return self.reject("a command list lies outside the job's buffers");
        }
        let tiles = qma == 0 || (qms > 0 && self.inside(&ids, qma, false) && qma.checked_add(qms).is_some_and(|e| self.inside(&ids, e, true)));
        if !tiles || (qts != 0 && !self.inside(&ids, qts, false)) {
            for id in ids {
                self.unref(id);
            }
            return self.reject("the binner's tile memory lies outside the job's buffers");
        }
        let mut steps = VecDeque::new();
        if binning {
            steps.push_back(Step::Bin { start: bcl_start, end: bcl_end, qma, qms, qts });
        }
        steps.push_back(Step::Render { start: rcl_start, end: rcl_end });
        if flags & SUBMIT_CL_FLUSH_CACHE != 0 {
            steps.push_back(Step::Clean);
        }
        self.enqueue(client, steps, ids, out_sync, now);
        0
    }

    fn submit_tfu(&mut self, client: u32, b: &mut [u8], now: u64) -> i64 {
        if !self.caps.tfu {
            return EINVAL;
        }
        let w = |i: usize| get_u32(b, i * 4);
        let regs = TfuRegs {
            icfg: w(0),
            iia: w(1),
            iis: w(2),
            ica: w(3),
            iua: w(4),
            ioa: w(5),
            ios: w(6),
            coef: [w(7), w(8), w(9), w(10)],
            ioc: if b.len() >= 88 { get_u32(b, 80) } else { 0 },
        };
        let handles = [w(11), w(12), w(13), w(14)];
        let (in_sync, out_sync, flags, ext) = (w(15), w(16), w(17), get_u64(b, 72));
        if flags != 0 || ext != 0 || (b.len() >= 88 && get_u32(b, 84) != 0) {
            return EINVAL;
        }
        if handles[0] == 0 || !self.sync_ok(client, in_sync) || !self.sync_ok(client, out_sync) {
            return EINVAL;
        }
        if let Err(e) = self.admit() {
            return e;
        }
        let used: Vec<u32> = handles.iter().copied().filter(|&h| h != 0).collect();
        let ids = match self.hold(client, &used) {
            Ok(ids) => ids,
            Err(e) => return e,
        };
        self.enqueue(client, VecDeque::from([Step::Tfu(regs)]), ids, out_sync, now);
        0
    }

    fn submit_csd(&mut self, client: u32, b: &mut [u8], handles: &[u32], now: u64) -> i64 {
        if !(self.caps.csd && self.caps.clean) {
            return EINVAL;
        }
        let mut cfg = [0u32; 7];
        for (i, c) in cfg.iter_mut().enumerate() {
            *c = get_u32(b, i * 4);
        }
        let (in_sync, out_sync, perfmon, ext, flags, pad) = (get_u32(b, 60), get_u32(b, 64), get_u32(b, 68), get_u64(b, 72), get_u32(b, 80), get_u32(b, 84));
        if perfmon != 0 || ext != 0 || flags != 0 || pad != 0 || !self.sync_ok(client, in_sync) || !self.sync_ok(client, out_sync) {
            return EINVAL;
        }
        if let Err(e) = self.admit() {
            return e;
        }
        let ids = match self.hold(client, handles) {
            Ok(ids) => ids,
            Err(e) => return e,
        };
        if cfg[..3].iter().any(|c| c >> 16 == 0) {
            self.enqueue(client, VecDeque::new(), ids, out_sync, now);
            return 0;
        }
        if !self.inside(&ids, cfg[5] & !0x7, false) || (cfg[6] != 0 && !self.inside(&ids, cfg[6], false)) {
            for id in ids {
                self.unref(id);
            }
            return self.reject("a compute shader or its uniforms lie outside the job's buffers");
        }
        self.enqueue(client, VecDeque::from([Step::Csd(cfg), Step::Clean]), ids, out_sync, now);
        0
    }

    fn sync_wait(&mut self, client: u32, b: &mut [u8], handles: &[u32], now: u64, retry: &mut Option<u64>) -> i64 {
        let (timeout, flags) = (get_u64(b, 8) as i64, get_u32(b, 20));
        if flags & !(SYNC_WAIT_ALL | SYNC_WAIT_FOR_SUBMIT | SYNC_WAIT_AVAILABLE | SYNC_WAIT_DEADLINE) != 0 || handles.is_empty() {
            return EINVAL;
        }
        let Some(c) = self.clients.get(&client) else { return ENODEV };
        let mut fences = Vec::with_capacity(handles.len());
        for h in handles {
            match c.syncs.get(h) {
                Some(&f) => fences.push(f),
                None => return EINVAL,
            }
        }
        if flags & SYNC_WAIT_FOR_SUBMIT == 0 && fences.iter().any(|f| f.is_none()) {
            return EINVAL;
        }
        let all = flags & SYNC_WAIT_ALL != 0;
        let ready = |d: &Self| {
            let Some(c) = d.clients.get(&client) else { return true };
            let state = |h: &u32| {
                let f = c.syncs.get(h).copied().flatten();
                if flags & SYNC_WAIT_AVAILABLE != 0 { f.is_some() } else { d.signaled(f) }
            };
            if all { handles.iter().all(state) } else { handles.iter().any(state) }
        };
        let r = self.wait_until(ready, timeout.max(0) as u64, false, now, retry);
        if r == 0
            && !all
            && let Some(c) = self.clients.get(&client)
        {
            let first = handles.iter().position(|h| {
                let f = c.syncs.get(h).copied().flatten();
                if flags & SYNC_WAIT_AVAILABLE != 0 { f.is_some() } else { f.is_some_and(|f| f <= self.finished) }
            });
            put_u32(b, 24, first.unwrap_or(0) as u32);
        }
        r
    }

    fn wait_until(&mut self, ready: impl Fn(&Self) -> bool, timeout: u64, relative: bool, now: u64, retry: &mut Option<u64>) -> i64 {
        if ready(self) {
            *retry = None;
            return 0;
        }
        if self.dead.is_some() {
            *retry = None;
            return EIO;
        }
        let deadline = *retry.get_or_insert_with(|| {
            if relative {
                if timeout > 1 << 62 { u64::MAX } else { now.saturating_add(timeout) }
            } else {
                timeout
            }
        });
        if now >= deadline {
            *retry = None;
            return ETIME;
        }
        BLOCK
    }

    fn feed(&mut self) {
        let more = matches!(&self.running, Some(r) if r.unit == Unit::Bin && r.job.fed < OVERFLOW_MAX);
        if !more {
            self.hw.refuse_memory();
            return;
        }
        let id = match self.alloc_bo(OVERFLOW_SIZE, true) {
            Ok(id) => id,
            Err(_) => {
                self.hw.refuse_memory();
                return;
            }
        };
        if let Err(why) = self.hw.flush_tlb() {
            self.env.log(&format!("v3d: the GPU's MMU did not flush its TLB ({why}), so the binner gets no more memory"));
            self.unref(id);
            self.hw.refuse_memory();
            return;
        }
        self.tlb_dirty = false;
        let va = self.bos[&id].va as u32;
        if let Some(r) = self.running.as_mut() {
            r.job.extra.push(id);
            r.job.fed += 1;
        }
        self.stats.overflow += 1;
        self.hw.give_memory(va, OVERFLOW_SIZE as u32);
    }

    pub fn interrupt(&mut self, now: u64) {
        self.in_irq = true;
        self.service(now);
        self.in_irq = false;
    }

    pub fn service(&mut self, now: u64) {
        if self.dead.is_some() {
            return;
        }
        if self.owed && !self.in_irq {
            self.recover();
        }
        let ev = self.hw.events();
        if ev.out_of_memory {
            self.feed();
        }
        if let Some(fault) = &ev.fault {
            self.stats.faults += 1;
            if self.stats.faults <= FAULTS_SHOWN {
                self.env.log(&format!("v3d: GPU MMU fault: {fault}"));
            }
        }
        if let Some(r) = self.running.as_mut()
            && !self.owed
        {
            let done = ev.done.contains(&r.unit);
            let failed = match &ev.error {
                _ if done => None,
                Some(e) => Some(format!("stopped with an error ({e})")),
                None if now >= r.limit => Some(String::from("ran past its time limit")),
                None if now >= r.deadline => {
                    let seen = self.hw.progress(r.unit);
                    if seen.is_some() && seen != r.seen {
                        r.seen = seen;
                        r.deadline = now.saturating_add(WATCHDOG_NS);
                        None
                    } else {
                        Some(String::from("timed out"))
                    }
                }
                None => None,
            };
            if let Some(why) = failed {
                let (seqno, unit) = (r.job.seqno, r.unit);
                let state = self.hw.state();
                self.env.log(&format!("v3d: job {seqno} {why} in its {unit:?} step ({state}), reset {} of the GPU", self.stats.resets + 1));
                self.recover();
            } else if done {
                self.advance(now);
            }
        }
        self.kick(now);
    }

    fn advance(&mut self, now: u64) {
        while let Some(mut r) = self.running.take() {
            let Some(step) = r.job.steps.pop_front() else {
                self.retire(r.job, true);
                return;
            };
            r.unit = step.unit();
            match self.hw.start(&step) {
                Ok(true) => self.running = Some(r),
                Ok(false) => {
                    r.deadline = now.saturating_add(WATCHDOG_NS);
                    r.limit = now.saturating_add(STEP_LIMIT_NS);
                    r.seen = self.hw.progress(r.unit);
                    self.running = Some(r);
                    return;
                }
                Err(why) => {
                    self.env.log(&format!("v3d: job {} could not start its {:?} step ({why}), reset {} of the GPU", r.job.seqno, r.unit, self.stats.resets + 1));
                    self.running = Some(r);
                    self.recover();
                    return;
                }
            }
        }
    }

    fn kick(&mut self, now: u64) {
        while self.running.is_none() && self.dead.is_none() && !self.owed {
            let Some(job) = self.queue.pop_front() else {
                self.settle();
                return;
            };
            self.settle();
            if self.dead.is_some() {
                self.retire(job, false);
                return;
            }
            if let Some(va) = self.bad_entry(&job) {
                self.retire(job, false);
                self.kill("its page table was overwritten", &format!("the entry for {va:#x} is wrong"));
                return;
            }
            self.running = Some(Running { job, unit: Unit::Clean, deadline: now, limit: now, seen: None });
            self.advance(now);
        }
    }

    fn bad_entry(&mut self, job: &Job) -> Option<u64> {
        let table = self.layout.table;
        for id in &job.bos {
            let bo = self.bos.get(id)?;
            let (first, last) = (bo.pieces.first()?.0, bo.pieces.last().map(|&(at, n)| at + n - PAGE)?);
            for (va, phys) in [(bo.va, first), (bo.va + bo.size - PAGE, last)] {
                let want = self.hw.pte(self.env.bus(phys));
                if self.env.read32(table + va / PAGE * PTE_BYTES) != want {
                    return Some(va);
                }
            }
        }
        None
    }

    fn retire(&mut self, job: Job, ok: bool) {
        self.finished = self.finished.max(job.seqno);
        self.stats.finished += 1;
        if !ok {
            self.stats.failed += 1;
            if let Some(c) = self.clients.get_mut(&job.client) {
                c.resets += 1;
            }
        }
        for id in job.bos.into_iter().chain(job.extra) {
            self.unref(id);
        }
    }

    fn recover(&mut self) {
        if self.in_irq {
            self.owed = true;
            self.hw.quiesce();
            return;
        }
        self.owed = false;
        self.stats.resets += 1;
        let (table, scratch) = (self.env.bus(self.layout.table), self.env.bus(self.layout.scratch));
        match self.hw.reset().and_then(|_| self.hw.setup(table, scratch)).and_then(|_| self.hw.flush_tlb()) {
            Ok(()) => {
                self.tlb_dirty = false;
                if let Some(r) = self.running.take() {
                    self.retire(r.job, false);
                }
            }
            Err(why) => self.kill("it did not come back after a reset", why),
        }
    }
}
