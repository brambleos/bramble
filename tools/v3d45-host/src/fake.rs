use std::collections::BTreeMap;

use crate::drm::{self, Caps, Env, Events, Hw, Ident, Step, Unit, User};

pub const USER_BASE: u64 = 0x10_0000;
pub const USER_SIZE: usize = 1 << 20;

pub struct FakeUser {
    pub mem: Vec<u8>,
}

impl FakeUser {
    pub fn new() -> Self {
        FakeUser { mem: vec![0; USER_SIZE] }
    }

    fn range(&self, at: u64, len: u64) -> Option<core::ops::Range<usize>> {
        let start = at.checked_sub(USER_BASE)? as usize;
        let end = start.checked_add(len as usize)?;
        (end <= self.mem.len()).then_some(start..end)
    }

    pub fn put(&mut self, at: u64, data: &[u8]) {
        let r = self.range(at, data.len() as u64).unwrap();
        self.mem[r].copy_from_slice(data);
    }

    pub fn get(&self, at: u64, len: usize) -> Vec<u8> {
        self.mem[self.range(at, len as u64).unwrap()].to_vec()
    }
}

impl User for FakeUser {
    fn read(&mut self, at: u64, len: u64) -> Option<Vec<u8>> {
        let r = self.range(at, len)?;
        Some(self.mem[r].to_vec())
    }

    fn write(&mut self, at: u64, data: &[u8]) -> bool {
        match self.range(at, data.len() as u64) {
            Some(r) => {
                self.mem[r].copy_from_slice(data);
                true
            }
            None => false,
        }
    }
}

pub const BUS_OFFSET: u64 = 0x4_0000_0000;

#[derive(Default)]
pub struct FakeEnv {
    pub words: BTreeMap<u64, u32>,
    pub zeroed: Vec<(u64, u64)>,
    pub logs: Vec<String>,
    pub barriers: u32,
}

impl Env for FakeEnv {
    fn zero(&mut self, phys: u64, len: u64) {
        self.zeroed.push((phys, len));
    }

    fn write32(&mut self, phys: u64, value: u32) {
        self.words.insert(phys, value);
    }

    fn read32(&mut self, phys: u64) -> u32 {
        self.words.get(&phys).copied().unwrap_or(0)
    }

    fn bus(&self, phys: u64) -> u64 {
        phys + BUS_OFFSET
    }

    fn barrier(&mut self) {
        self.barriers += 1;
    }

    fn log(&mut self, line: &str) {
        self.logs.push(line.to_string());
    }
}

pub const FAKE_IDENT: Ident = Ident { uifcfg: 0x5a, hub: [0x0001_0042, 0x1111, 0x2222, 0x0000_0e00], core: [0x0444_3356, 0x8100_1242, 0x3] };
pub const PTE_VALID: u32 = 1 << 31;

#[derive(Default)]
pub struct FakeHw {
    pub started: Vec<Step>,
    pub pending: Events,
    pub table: Option<u64>,
    pub scratch: Option<u64>,
    pub progress: Option<u64>,
    pub quiesced: u32,
    pub reach: u64,
    pub setups: u32,
    pub flushes: u32,
    pub resets: u32,
    pub given: Vec<(u32, u32)>,
    pub refused: u32,
    pub fail_reset: bool,
    pub fail_flush: bool,
    pub fail_start: bool,
    pub caps: Caps,
}

impl FakeHw {
    pub fn new() -> Self {
        FakeHw { caps: Caps { tfu: true, csd: true, clean: true }, reach: 1 << 40, ..Default::default() }
    }

    pub fn last(&self) -> Option<Unit> {
        self.started.last().map(|s| s.unit())
    }
}

impl Hw for FakeHw {
    fn ident(&self) -> Ident {
        FAKE_IDENT
    }

    fn caps(&self) -> Caps {
        self.caps
    }

    fn reach(&self) -> u64 {
        self.reach
    }

    fn pte(&self, bus: u64) -> u32 {
        PTE_VALID | (bus >> 12) as u32
    }

    fn pte_none(&self) -> u32 {
        0
    }

    fn setup(&mut self, table_bus: u64, scratch_bus: u64) -> Result<(), &'static str> {
        self.setups += 1;
        self.table = Some(table_bus);
        self.scratch = Some(scratch_bus);
        Ok(())
    }

    fn flush_tlb(&mut self) -> Result<(), &'static str> {
        if self.fail_flush {
            return Err("the flush never finished");
        }
        self.flushes += 1;
        Ok(())
    }

    fn start(&mut self, step: &Step) -> Result<bool, &'static str> {
        if self.fail_start {
            return Err("a cache flush never finished");
        }
        self.started.push(*step);
        Ok(*step == Step::Clean)
    }

    fn progress(&mut self, unit: Unit) -> Option<u64> {
        if matches!(unit, Unit::Bin | Unit::Render | Unit::Csd) { self.progress } else { None }
    }

    fn events(&mut self) -> Events {
        core::mem::take(&mut self.pending)
    }

    fn give_memory(&mut self, va: u32, size: u32) {
        self.given.push((va, size));
    }

    fn refuse_memory(&mut self) {
        self.refused += 1;
    }

    fn reset(&mut self) -> Result<(), &'static str> {
        self.resets += 1;
        if self.fail_reset { Err("the reset bit never cleared") } else { Ok(()) }
    }

    fn quiesce(&mut self) {
        self.quiesced += 1;
    }

    fn state(&mut self) -> String {
        format!("fake state, {} steps started", self.started.len())
    }
}

pub const POOL: u64 = 0x1000_0000;
pub const POOL_SIZE: u64 = 32 << 20;
pub const VA_END: u64 = 64 << 20;

pub type Dev = drm::Device<FakeHw, FakeEnv>;

pub fn device() -> Dev {
    let layout = drm::Layout::new(POOL, POOL + POOL_SIZE, VA_END).unwrap();
    drm::Device::new(FakeHw::new(), FakeEnv::default(), layout).unwrap()
}
