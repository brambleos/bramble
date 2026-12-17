//! Host tests for the AHCI driver against a simulated controller.
//!
//! The simulator models: both register layouts (pre-1.3 and 1.3.1),
//! the BIOS-to-OS handoff (friendly and unfriendly firmware), the
//! link-detect/COMRESET sequence, the NCQ and 16-bit command paths,
//! completion signalling (SDB/CI/IS), fatal-error recovery, and the
//! identify probe at different FIS data offsets.

use std::cell::UnsafeCell;
use std::sync::Arc;

use super::ahci::*;

// ---------------------------------------------------------------- arena

/// Flat identity-mapped memory with a bump allocator.  Physical
/// addresses are offsets into the arena; the Dma impl below
/// implements the driver's memory contract against it.
/// The simulated DMA arena.  The `Dma` trait hands out `&self`, and
/// the tests are single-threaded, so the state lives in `UnsafeCell`s
/// guarded by that single-threadedness.
struct Arena {
    base: UnsafeCell<usize>,
    mem: UnsafeCell<Vec<u8>>,
    next: UnsafeCell<usize>,
    /// Every (kind, addr, len) of a cache-maintenance call, for
    /// assertion in tests.
    cache_ops: UnsafeCell<Vec<(u8, usize, usize)>>,
}

impl Arena {
    fn new(size: usize) -> Arena {
        Arena {
            base: UnsafeCell::new(0x4000_0000),
            mem: UnsafeCell::new(vec![0; size]),
            next: UnsafeCell::new(0),
            cache_ops: UnsafeCell::new(Vec::new()),
        }
    }

    fn base(&self) -> usize {
        unsafe { *self.base.get() }
    }

    /// Test helper: move the address space above 4 GiB so the
    /// upper-32 descriptor registers carry a non-zero value.
    fn raise(&self) {
        unsafe { *self.base.get() = 0x4_0000_0000 };
    }

    fn alloc(&self, len: usize) -> Option<(usize, usize)> {
        let end = unsafe { *self.next.get() }.checked_add(len)?;
        if end > unsafe { (*self.mem.get()).len() } {
            return None;
        }
        let off = unsafe { *self.next.get() };
        unsafe { *self.next.get() = end };
        Some((self.base() + off, off))
    }

    fn in_arena(&self, addr: usize) -> bool {
        let end = self.base() + unsafe { (*self.mem.get()).len() };
        (self.base()..end).contains(&addr)
    }

    fn write(&self, addr: usize, data: &[u8]) {
        let off = addr - self.base();
        let mem = unsafe { &mut *self.mem.get() };
        mem[off..off + data.len()].copy_from_slice(data);
    }

    fn read(&self, addr: usize, len: usize) -> Vec<u8> {
        let off = addr - self.base();
        let mem = unsafe { &mut *self.mem.get() };
        mem[off..off + len].to_vec()
    }

    fn op(&self, kind: u8, addr: usize, len: usize) {
        unsafe { (*self.cache_ops.get()).push((kind, addr, len)) };
    }

    /// Raw bytes, for the simulator's direct accesses.
    fn mem(&self) -> &[u8] {
        unsafe { &*self.mem.get() }
    }
    #[allow(clippy::mut_from_ref)]
    fn mem_mut(&self) -> &mut [u8] {
        unsafe { &mut *self.mem.get() }
    }
    /// The recorded cache-maintenance operations.
    fn ops(&self) -> &[(u8, usize, usize)] {
        unsafe { &*self.cache_ops.get() }
    }
}

// The tests are single-threaded; shared (Arc) access is safe under
// that invariant.
unsafe impl Sync for Arena {}

/// Shared with the HBA's own DMA view, so the kernel-side writes and
/// the simulator-side reads hit the same memory.
#[derive(Clone)]
struct SimDma {
    arena: Arc<Arena>,
}

impl Dma for SimDma {
    fn alloc_pages(&self, n: usize) -> Option<(u64, u64)> {
        let (v, _) = self.arena.alloc(n * 4096)?;
        Some((v as u64, v as u64))
    }
    fn map(&self, virt: u64) -> Option<u64> {
        self.arena.in_arena(virt as usize).then_some(virt)
    }
    fn rmem(&self, virt: u64, dst: &mut [u8]) {
        dst.copy_from_slice(&self.arena.read(virt as usize, dst.len()));
    }
    fn wmem(&self, virt: u64, data: &[u8]) {
        self.arena.write(virt as usize, data);
    }
    fn free(&self, _virt: u64, _len: usize) {}
    fn clean(&self, phys: u64, len: usize) {
        self.arena.op(1, phys as usize, len);
    }
    fn invalidate(&self, phys: u64, len: usize) {
        self.arena.op(2, phys as usize, len);
    }
}

// ---------------------------------------------------------------- hba

#[derive(Clone, Copy, PartialEq, Debug)]
enum Version {
    /// AHCI 1.3.1: CAP2.BOH set, 1.3-style BOHC, 64-bit DMA,
    /// 16-slot NCQ pool.
    V3,
    /// AHCI 1.3.1 with a full 32-slot NCQ pool.
    V332,
    /// AHCI 1.2: classic OS/BIOS BOHC fields, 64-bit DMA.
    Classic,
    /// AHCI 1.0 style: no CAP2, no BOHC, no 64-bit DMA.
    Legacy,
}

/// A simulated SATA device attached to a port.
struct SimDisk {
    sectors: u64,
    ncq: bool,
    depth: u8,
    model: [u8; 40],
    store: Vec<u8>,
    /// Error mask to inject on the next command (fatal HBA event).
    inject: u32,
    /// 48-bit LBA support; when clear the device only takes the
    /// 28-bit LBA form.
    lba48: bool,
    /// Logical sector size in bytes, for word 106/117-118.
    lss: u16,
}

impl SimDisk {
    fn new(
        sectors: u64,
        ncq: bool,
        depth: u8,
        model: &str,
        lba48: bool,
    ) -> SimDisk {
        let mut store = vec![0; sectors as usize * 512];
        for i in 0..sectors as usize {
            for j in 0..512 {
                store[i * 512 + j] = ((i >> (j % 4)) ^ j) as u8;
            }
        }
        let mut m = [0u8; 40];
        for (i, b) in model.as_bytes().iter().enumerate() {
            m[i] = *b;
        }
        SimDisk { sectors, ncq, depth, model: m, store, inject: 0, lba48, lss: 512 }
    }

    fn set_lss(&mut self, lss: u16) {
        self.lss = lss;
    }

    /// Build the 512-byte IDENTIFY packet, byte-swap model words as
    /// the device must send them.
    fn identify(&self) -> [u8; 512] {
        let mut d = [0u8; 512];
        d[0] = 1; // generic ATA
        if self.ncq {
            d[153] |= 0x01; // word 76 bit 8: NCQ supported
        }
        // Word 75 bits 4:0: (queue depth - 1); 31 means 32.
        d[150] = self.depth.saturating_sub(1) & 0x1f;
        if self.lba48 {
            d[167] |= 4; // word 83 bit 10: 48-bit LBA
        }
        d[200..208].copy_from_slice(&self.sectors.to_le_bytes());
        d[2..6].copy_from_slice(&(self.sectors as u32).to_le_bytes());
        // Word 106 bit 12: the logical sector size lives in words
        // 117-118, the 23-bit value in units of 2-byte words
        // (word 117 holds the low 16 bits, word 118 bits 15:13 the
        // top 3); bit 12 clear means 512 bytes.
        if self.lss != 512 {
            d[213] = 0x10;
            let v = (self.lss as u32) / 2;
            d[234..236].copy_from_slice(&((v & 0xffff) as u16).to_le_bytes());
            d[236..238].copy_from_slice(&(((v >> 16) & 0x7) as u16).to_le_bytes());
        }
        // Model number: words 27-46, bytes swapped within each word.
        for w in 0..20 {
            let a = 54 + w * 2;
            d[a] = self.model[2 * w + 1];
            d[a + 1] = self.model[2 * w];
        }
        d
    }
}

/// One simulated HBA port: register file + device + engine state.
struct SimPort {
    reg: [u32; 20], // 0x00..0x4C, word addressed
    disk: Option<SimDisk>,
    cr: bool, // command engine running (CR bit 15)
    fr: bool, // FIS receive engine running (FR bit 14)
}

impl SimPort {
    fn new() -> SimPort {
        SimPort { reg: [0; 20], disk: None, cr: false, fr: false }
    }
}

/// The simulated controller.  Implements both register layouts and
/// a small command engine that executes commands as the HBA would.
struct SimHba {
    version: Version,
    reg: [u32; 16], // global 0x00..0x3C
    ports: [SimPort; 8],
    /// BIOS-owned flag at handoff; cleared by friendly firmware once
    /// the OS asks for ownership.
    bios_owned: bool,
    friendly: bool,
    /// When set, a CI write does not run the command engine, so a
    /// test can accumulate commands in flight and service them on
    /// demand.
    defer: bool,
    dma: SimDma,
}

impl SimHba {
    fn new(version: Version, port0: Option<SimDisk>, nports: u8) -> SimHba {
        // CAP: S64A 31, SNCQ 30, NCS 12:8 (0-based), NP 4:0 (0-based);
        // the layout is identical in every published revision.
        let ncs = match version {
            Version::V332 => 31,
            _ => 15,
        };
        let mut cap = (1u32 << 30) | ((ncs as u32) << 8) | (((nports - 1) as u32 & 0x1f) << 4);
        if !matches!(version, Version::Legacy) {
            cap |= 1u32 << 31; // S64A
        }
        let mut h = SimHba {
            version,
            reg: [0; 16],
            ports: [(); 8].map(|_| SimPort::new()),
            bios_owned: false,
            friendly: true,
            defer: false,
            dma: SimDma {
                arena: Arc::new(Arena::new(16 * 1024 * 1024)),
            },
        };
        // Global layout, identical in 1.0 and 1.3.1: CAP 0x00, GHC
        // 0x04, IS 0x08, PI 0x0c, VS 0x10; 1.3.1 adds CAP2 0x24 and
        // BOHC 0x28.
        h.reg[0] = cap;
        h.reg[2] = 0; // IS
        // PI: every port CAP.NP counts is implemented, as on q35's ICH9
        // (six ports, PI 0x3f); the disk, if any, is on port 0.
        h.reg[3] = ((1u64 << nports) - 1) as u32;
        h.reg[4] = match version {
            Version::V3 | Version::V332 => 0x0001_0301, // 1.3.1
            Version::Classic => 0x0001_0200, // 1.2: old BOHC layout
            Version::Legacy => 0x0001_0100, // 1.0: no BOHC at all
        };
        // CAP2 (0x24, word 9) exists only in 1.3.1; its BOH bit (0)
        // is what tells the driver the BOHC register is implemented.
        h.reg[9] = match version {
            Version::V3 | Version::V332 => 1,
            _ => 0,
        };
        if let Some(d) = port0 {
            h.ports[0].disk = Some(d);
        }
        // Ports with a device report attached after the detect
        // sequence; empty ports report host-phy only.
        for p in h.ports.iter_mut() {
            if p.disk.is_none() {
                p.reg[9] = 0xffff_ffff; // SIG: no device
            }
        }
        h
    }

    fn set_bios(&mut self, friendly: bool) {
        self.bios_owned = true;
        self.friendly = friendly;
        match self.version {
            Version::V3 | Version::V332 => self.reg[10] = BOH_BOS,
            Version::Classic => self.reg[10] = BOH_BIOS_FIELD,
            // 1.0 has no BOHC register; there is nothing to own.
            Version::Legacy => {}
        }
    }

    fn set_defer(&mut self, defer: bool) {
        self.defer = defer;
    }

    /// Run the engine over every pending CI bit (deferred mode).
    fn service(&mut self) {
        let mut pend = [(0usize, 0u32); 8];
        let mut n = 0;
        for (p, port) in self.ports.iter().enumerate() {
            if port.reg[14] != 0 {
                pend[n] = (p, port.reg[14]);
                n += 1;
            }
        }
        for (p, ci) in pend[..n].iter().copied() {
            self.on_ci(p, ci);
        }
        self.poke();
    }

    // ------------------------------------------------ registers

    fn port_of(&self, off: u32) -> (usize, usize) {
        let p = ((off - 0x100) / 0x80) as usize;
        let w = ((off - 0x100) % 0x80 / 4) as usize;
        (p, w)
    }

    /// Refresh the global interrupt status (0x08, every revision) from
    /// the per-port PxIS registers.
    fn poke(&mut self) {
        let mut v = self.reg[2] & !0xffff;
        for (p, port) in self.ports.iter().enumerate() {
            if port.reg[4] != 0 {
                v |= 1 << p;
            }
        }
        self.reg[2] = v;
    }
}

/// A shared, Copy handle to the simulated HBA.  The interior is an
/// `UnsafeCell`: the tests are single-threaded, and it must be legal
/// for the driver under test to own one copy while the test holds
/// another.
#[derive(Clone)]
struct HbaRef {
    h: Arc<UnsafeCell<SimHba>>,
}

// The tests are single-threaded; the driver only requires `Send`.
unsafe impl Send for HbaRef {}

// The harness is strictly single-threaded: one test owns its HBA at
// a time, so the shared handle may be shared across Arcs.
unsafe impl Send for SimHba {}
unsafe impl Sync for SimHba {}

impl HbaRef {
    // The tests are single-threaded; a plain Arc is the intended
    // sharing form here.
    #[allow(clippy::arc_with_non_send_sync)]
    fn new(version: Version, port0: Option<SimDisk>, nports: u8) -> HbaRef {
        HbaRef { h: Arc::new(UnsafeCell::new(SimHba::new(version, port0, nports))) }
    }
    fn get(&self) -> &SimHba {
        unsafe { &*self.h.get() }
    }
    #[allow(clippy::mut_from_ref)]
    fn get_mut(&self) -> &mut SimHba {
        unsafe { &mut *self.h.get() }
    }
}

impl Regs for HbaRef {
    fn read32(&self, off: u32) -> u32 {
        let h = self.get();
        if off < 0x100 {
            return h.reg[(off / 4) as usize];
        }
        let (p, w) = h.port_of(off);
        let mut v = h.ports[p].reg[w];
        if w == 6 {
            // PxCMD: mirror the engine status bits (CR 15, FR 14) into
            // the read value; both are read-only.
            v &= !(0x1 << 14 | 0x1 << 15);
            v |= if h.ports[p].cr { 1 << 15 } else { 0 };
            v |= if h.ports[p].fr { 1 << 14 } else { 0 };
        }
        v
    }

    fn write32(&self, off: u32, v: u32) {
        self.get_mut().write32_mut(off, v);
    }
}

impl SimHba {
    fn write32_mut(&mut self, off: u32, mut v: u32) {
        if off < 0x100 {
            if off == 0x28 {
                self.on_boh(v);
                return;
            }
            // Global registers, identical in 1.0 and 1.3.1: CAP, PI
            // and VS are read-only; IS clears on write-1; GHC is the
            // only plain writable register in this range.
            match off {
                // CAP, PI, VS and CAP2 are read-only.
                0x00 | 0x0C | 0x10 | 0x24 => {}
                0x08 => self.reg[2] &= !v, // IS: RWC
                _ => self.reg[(off / 4) as usize] = v,
            }
            return;
        }
        let (p, w) = self.port_of(off);
        let port = &mut self.ports[p];
        let mut ci: Option<u32> = None;
        match w {
            4 => {
                port.reg[4] &= !v; // PxIS: RWC
            }
            12 => {
                port.reg[12] &= !v; // PxSERR: W1C
            }
            13 => {
                port.reg[13] |= v; // PxSACT: RW1
            }
            14 => {
                // PxCI: RW1.  Only bits that transition 0 to 1 submit
                // a command; the rest of the value is a no-op.
                let was = port.reg[14];
                port.reg[14] = was | v;
                ci = Some(v & !was);
            }
            6 => {
                let was = port.reg[6];
                // CLO (bit 3): force the task file to idle.
                if v & 0x8 != 0 {
                    port.reg[8] &= !0x90; // TFD: clear BSY (7) + DRQ (3)
                }
                if (was & 1) != 0 && (v & 1) == 0 {
                    // ST cleared: HBA drops all slot state.
                    port.reg[13] = 0; // SACT
                    port.reg[14] = 0; // CI
                    port.cr = false;
                    port.fr = false;
                }
                port.cr = v & 1 != 0;
                port.fr = port.cr && v & 0x10 != 0; // FRE (bit 4)
                // CLO auto-clears once the task file is idle.
                if port.reg[8] & 0x90 == 0 {
                    v &= !0x8;
                }
                port.reg[6] = v;
            }
            11 => {
                let was = port.reg[11] & 3;
                let det = v & 3;
                port.reg[11] = v;
                match det {
                    0 => {
                        port.reg[10] &= !3;
                        // COMRESET released (DET=1 held it): the device
                        // answers with COMINIT and the link trains; a port
                        // with nothing plugged in stays at DET=0.
                        if was == 1 && port.disk.is_some() {
                            port.reg[10] |= 3;
                            port.reg[9] = 0x0000_0101; // SIG: SATA device
                            port.reg[8] = 0; // TFD: BSY/DRQ clear
                        }
                    }
                    1 => {
                        port.reg[10] = (port.reg[10] & !3) | 1;
                    }
                    // Partial: the link trains up to ready.
                    2 | 3 => {
                        port.reg[10] = (port.reg[10] & !3) | 3;
                        if port.disk.is_some() {
                            port.reg[9] = 0x0000_0101; // SIG: SATA device
                            port.reg[8] = 0; // TFD: BSY/DRQ clear
                        } else {
                            port.reg[9] = 0xffff_ffff;
                        }
                    }
                    _ => {}
                }
            }
            _ => {
                port.reg[w] = v;
            }
        }
        if let Some(ci) = ci && !self.defer {
            self.on_ci(p, ci);
        }
        self.poke();
    }
}

const BOH_BOS: u32 = 1 << 0;
const BOH_OOS: u32 = 1 << 1;
const BOH_OS_FIELD: u32 = 0x0f;
const BOH_BIOS_FIELD: u32 = 0xf0;

impl SimHba {
    fn on_boh(&mut self, v: u32) {
        match self.version {
            Version::V3 | Version::V332 => {
                let r = self.reg[10];
                if self.bios_owned && (v & BOH_OOS) != 0 && (r & BOH_OOS) == 0 {
                    if self.friendly {
                        // Cooperative firmware releases the controller.
                        self.reg[10] = (v | BOH_OOS) & !BOH_BOS;
                        self.bios_owned = false;
                    } else {
                        // Hostile firmware keeps the BIOS semaphore.
                        self.reg[10] = v | BOH_BOS;
                    }
                } else {
                    self.reg[10] = v;
                }
            }
            Version::Classic => {
                // 1.2 layout: the BIOS field (7:4) is read-only for
                // the OS; friendly firmware clears it in response to
                // the OS field (3:0) being written.
                let r = self.reg[10];
                let bios = r & BOH_BIOS_FIELD;
                let os = v & BOH_OS_FIELD;
                if self.bios_owned && os == BOH_OS_FIELD && bios != 0 {
                    if self.friendly {
                        self.reg[10] = os; // firmware releases
                        self.bios_owned = false;
                    } else {
                        self.reg[10] = bios | os; // holds on
                    }
                } else {
                    self.reg[10] = bios | os;
                }
            }
            // No BOHC register at all.
            Version::Legacy => {}
        }
    }

    /// Execute every slot of a newly written PxCI value, as the HBA
    /// command engine would: parse the structures from memory, move
    /// data, post completions.
    fn on_ci(&mut self, p: usize, ci: u32) {
        let mut i = 0;
        while i < 32 && (ci & (1 << i)) != 0 {
            self.exec_slot(p, i as usize);
            i += 1;
        }
    }

    /// Parse the command structures of slot `i` from memory:
    /// (opcode, lba, sectors, PRDT entries).
    fn parse(&self, p: usize, i: usize) -> (u8, u64, u64, Vec<(usize, usize)>) {
        // Command list: the upper word (CLBU) carries the address
        // above 4 GiB on 64-bit HBAs; it is zero on 32-bit ones.
        let clb = ((self.ports[p].reg[1] as u64) << 32 | (self.ports[p].reg[0] as u64)) as usize;
        let hdr = self.dma.arena.read32(clb + i * 32);
        // Header DW0: PRDTL 31:16, W 6, A 5, CFL 4:0.
        let prdtl = ((hdr >> 16) & 0xffff) as usize;
        // The table address: header DW2/DW3 (a 64-bit value; DW3 is
        // zero on 32-bit HBAs).
        let dw2 = self.dma.arena.read32(clb + i * 32 + 8) as u64;
        let dw3 = self.dma.arena.read32(clb + i * 32 + 12) as u64;
        let ctb = ((dw3 << 32) | dw2) as usize;
        // Register (H2D) FIS, SATA 2.6 section 5.8, decoded from the
        // byte layout alone: b0 type, b1 C, b2 command, b3 feature
        // 7:0, b4-6 LBA 23:0, b7 device (bit 6 = 48-bit LBA, bits
        // 3:0 = LBA 27:24 in the 28-bit form), b8-10 LBA 47:24,
        // b11 feature 15:8, b12-13 count.
        let w0 = self.dma.arena.read32(ctb) as u64;
        let w1 = self.dma.arena.read32(ctb + 4) as u64;
        let w2 = self.dma.arena.read32(ctb + 8) as u64;
        let w3 = self.dma.arena.read32(ctb + 12) as u64;
        let op = ((w0 >> 16) & 0xff) as u8;
        let feat = (w0 & 0xff) as u32 | (((w2 >> 24) & 0xff) as u32) << 8;
        let dev = (w1 >> 24) & 0xff;
        let count = (w3 & 0xffff) as u32;
        let lba = if dev & 0x40 != 0 {
            (w1 & 0x00ff_ffff) | ((w2 & 0x00ff_ffff) << 24)
        } else {
            (w1 & 0x00ff_ffff) | ((dev & 0x0f) as u64) << 24
        };
        let sectors = if op == 0x60 || op == 0x61 {
            if feat == 0 { 65536 } else { feat as u64 }
        } else if op == 0xEC || op == 0xEA {
            0
        } else {
            let c = if op == 0x25 || op == 0x35 { count } else { count & 0xff };
            if c == 0 { 256 } else { c as u64 }
        };
        // PRDT: 16-byte entries; DBC in the third dword (22 bits,
        // 0-based).
        let mut prdt = Vec::new();
        for k in 0..prdtl {
            // Entry: DBA (DW0/DW1), reserved (DW2), DBC in DW3.
            let lo = self.dma.arena.read32(ctb + 0x80 + k * 16) as u64;
            let hi = self.dma.arena.read32(ctb + 0x80 + k * 16 + 4) as u64;
            let dba = ((hi << 32) | lo) as usize;
            let dbc = (self.dma.arena.read32(ctb + 0x80 + k * 16 + 12) & 0x003f_ffff) as usize + 1;
            prdt.push((dba, dbc));
        }
        (op, lba, sectors, prdt)
    }

    fn exec_slot(&mut self, p: usize, i: usize) {
        if i > 0 && (self.ports[p].reg[13] & (1 << i)) == 0 {
            return; // 16-bit command outside slot 0: malformed
        }
        let (op, lba, sectors, prdt) = self.parse(p, i);

        if let Some(d) = self.ports[p].disk.as_ref() && d.inject != 0 {
            // Fatal error: the command is dropped; the port is
            // stuck with SACT/CI still set.
            let fatal = (1 << 30) | (1 << 27); // TFES | IFS
            self.ports[p].reg[8] |= 1; // TFD: ERR
            self.ports[p].reg[4] |= fatal | d.inject;
            if let Some(d) = self.ports[p].disk.as_mut() {
                d.inject = 0;
            }
            return;
        }
        match op {
            0xEC => {
                // IDENTIFY: a PIO read; the HBA DMAs the 512-byte
                // payload into the PRDT buffer.
                let data = self.ports[p].disk.as_ref().unwrap().identify();
                let arena = &mut self.dma.arena;
                let base = arena.base();
                if let Some(&(dst, len)) = prdt.first() {
                    let mem = arena.mem_mut();
                    for (j, &b) in data.iter().take(len.min(data.len())).enumerate() {
                        mem[dst - base + j] = b;
                    }
                }
                self.clear_ci(p, i, 1 << 0); // DHRS
            }
            0xEA => {
                // NCATA: no data.
                self.clear_ci(p, i, 1 << 0); // DHRS
            }
            0x24 | 0x25 | 0x26 | 0x34 | 0x35 | 0x36 => {
                // The write commands are the read opcodes with bit 4 set.
                self.move_data(p, lba, sectors, &prdt, op & 0x10 != 0);
                self.clear_ci(p, i, 1 << 0); // DHRS
            }
            0x60 | 0x61 => {
                if let Some(d) = self.ports[p].disk.as_ref() && d.inject == 0 {
                    self.move_data(p, lba, sectors, &prdt, op == 0x61);
                    // SDB FIS: clears the slot's SACT; the HBA
                    // then clears CI and raises SDBS (bit 3).
                    self.ports[p].reg[13] &= !(1 << i);
                    self.clear_ci(p, i, 1 << 3);
                    return;
                }
                self.clear_ci(p, i, 1 << 0);
            }
            _ => {
                self.clear_ci(p, i, 1 << 0);
            }
        }
    }

    fn move_data(&mut self, p: usize, lba: u64, _sectors: u64, prdt: &[(usize, usize)], write: bool) {
        let store = self.ports[p].disk.as_mut().unwrap();
        let arena = &mut self.dma.arena;
        let base = arena.base();
        let mem = arena.mem_mut();
        let mut off = lba * 512;
        for &(dst, len) in prdt {
            let mut done: usize = 0;
            while done < len {
                let chunk = (len - done).min(512);
                let a = dst - base + done;
                if write {
                    for j in 0..chunk {
                        store.store[(off + j as u64) as usize] = mem[a + j];
                    }
                } else {
                    for j in 0..chunk {
                        mem[a + j] = store.store[(off + j as u64) as usize];
                    }
                }
                off += chunk as u64;
                done += chunk;
            }
        }
    }

    fn clear_ci(&mut self, p: usize, i: usize, is_bit: u32) {
        self.ports[p].reg[14] &= !(1 << i);
        self.ports[p].reg[4] |= is_bit;
    }

    /// Test helper: move the DMA arena above 4 GiB.
    fn raise_arena(&mut self) {
        self.dma.arena.raise();
    }

    /// Complete one deferred NCQ slot out of issue order, moving its
    /// data the way the engine would, then post the SDB status.
    fn complete_slot(&mut self, p: usize, i: usize) {
        let (op, lba, sectors, prdt) = self.parse(p, i);
        if op == 0x60 || op == 0x61 {
            self.move_data(p, lba, sectors, &prdt, op == 0x61);
        }
        let port = &mut self.ports[p];
        port.reg[13] &= !(1 << i); // SACT
        port.reg[14] &= !(1 << i); // CI
        port.reg[4] |= 1 << 3; // SDBS
        self.poke();
    }
}

trait Read32 {
    fn read32(&self, addr: usize) -> u32;
}

impl Read32 for Arena {
    fn read32(&self, addr: usize) -> u32 {
        let off = addr - self.base();
        let mem = self.mem();
        u32::from_le_bytes([mem[off], mem[off + 1], mem[off + 2], mem[off + 3]])
    }
}

// ---- tests ----------------------------------------------------------------

/// Build an HBA with one live port and the given BIOS state, then
/// bring the driver up.
fn up(
    version: Version,
    disk: Option<SimDisk>,
    bios: Option<bool>,
) -> (HbaRef, SimDma, Ahci<HbaRef>) {
    let hba = HbaRef::new(version, disk, 1);
    if let Some(friendly) = bios {
        hba.get_mut().set_bios(friendly);
    }
    let dma = hba.get().dma.clone();
    let a = Ahci::new(hba.clone(), &dma).expect("bringup");
    (hba, dma, a)
}

fn ncq_disk(sectors: u64) -> SimDisk {
    SimDisk::new(sectors, true, 32, "WYSE M.2 512GB", true)
}

#[test]
fn bringup_v3_friendly() {
    let (hba, _dma, a) = up(Version::V3, Some(ncq_disk(4096)), Some(true));
    assert_eq!(a.active_ports(), &[0]);
    let id = a.identify(0).expect("identity");
    assert_eq!(id.sectors, 4096);
    assert_eq!(id.sector_size, 512);
    assert!(id.lba48);
    assert!(id.ncq);
    assert_eq!(id.ncq_depth, 32);
    assert_eq!(&id.model_str()[..14], *b"WYSE M.2 512GB");
    // The cooperative firmware released the semaphore.
    assert_eq!(hba.get().reg[10], BOH_OOS);
    assert!(!hba.get().bios_owned);
}

#[test]
fn bringup_v3_unfriendly() {
    let hba = HbaRef::new(Version::V3, Some(ncq_disk(4096)), 1);
    hba.get_mut().set_bios(false);
    let dma = hba.get().dma.clone();
    assert!(matches!(Ahci::new(hba, &dma), Err(Error::NoOwnership)));
}

#[test]
fn bringup_classic_friendly() {
    let (hba, _dma, a) = up(Version::Classic, Some(ncq_disk(4096)), Some(true));
    assert_eq!(a.active_ports(), &[0]);
    // Classic layout: the firmware field is clear and the OS field is
    // fully set.
    assert_eq!(hba.get().reg[10] & 0x0f, BOH_OS_FIELD);
    assert!(!hba.get().bios_owned);
}

#[test]
fn bringup_classic_unfriendly() {
    let hba = HbaRef::new(Version::Classic, Some(ncq_disk(4096)), 1);
    hba.get_mut().set_bios(false);
    let dma = hba.get().dma.clone();
    assert!(matches!(Ahci::new(hba, &dma), Err(Error::NoOwnership)));
}

#[test]
fn no_device() {
    let hba = HbaRef::new(Version::V3, None, 2);
    let dma = hba.get().dma.clone();
    assert!(matches!(Ahci::new(hba, &dma), Err(Error::NoDevice)));
}

/// The firmware left a port with a device in exactly the state QEMU's
/// OVMF (SataControllerDxe) and the 5070 BIOS leave behind: PCLB/PxFB
/// programmed, TFES pending, the command engine stopped (ST=0), the
/// drive idle with its task file reporting NS=2 | SR (TFD 0x50).  The
/// kernel must take the port over and identify the disk.  This is the
/// "start without the stick" failure: the old TFD mask (DRQ 0x02,
/// BSY 0x40) read that idle state as busy forever, the wait in
/// `start` timed out, and the controller reported no disk on any port.
#[test]
fn takeover_firmware_leftover() {
    let hba = HbaRef::new(Version::V3, Some(ncq_disk(4096)), 2);
    let p = &mut hba.get_mut().ports[0].reg;
    p[0] = 0x7e8a_e000; // PCLB: the firmware's stale command list
    p[2] = 0x7e8a_f000; // PxFB: the firmware's stale FIS buffer
    p[4] = 1 << 30; // PxIS: TFES pending from the firmware's FIS
    p[6] = 0x6; // PxCMD: SUD|POD, engine stopped
    p[8] = 0x50; // TFD: NS=2 | SR - idle, as on QEMU and the 5070
    p[9] = 0x0000_0101; // SIG: SATA device
    p[10] = 0x113; // SSTS: DET=3, Gen1 (the QEMU value)
    p[11] = 0x300; // SCTL: IPM active
    let dma = hba.get().dma.clone();
    let a = Ahci::new(hba.clone(), &dma).expect("bringup");
    assert_eq!(a.active_ports(), &[0]);
    let id = a.identify(0).expect("identity");
    assert_eq!(id.sectors, 4096);
}

/// Expected on-disk byte for the simulator's seed pattern.
fn seed(i: u64, j: usize) -> u8 {
    ((i >> (j % 4)) ^ (j as u64)) as u8
}

#[test]
fn sync_read_v3() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(4096)), Some(true));
    let mut buf = [0u8; 1024];
    a.port(0).unwrap().read(&hba, &dma, 100, &mut buf).unwrap();
    for (k, &b) in buf.iter().enumerate() {
        assert_eq!(b, seed(100 + k as u64 / 512, k % 512));
    }
    // The completion must have invalidated the destination buffer.
    let ops = dma.arena.ops();
    assert!(
        ops.iter().any(|&(op, p, n)| op == 2 && n == 1024 && p % 4096 == 0),
        "expected an invalidate, got {:?}",
        ops,
    );
}

#[test]
fn sync_write_v3() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(4096)), Some(true));
    let mut buf = [0u8; 2048];
    for (k, b) in buf.iter_mut().enumerate() {
        *b = 0xA5 ^ (k % 7) as u8;
    }
    a.port(0).unwrap().write(&hba, &dma, 2000, &buf).unwrap();
    // The device store must hold exactly what was written.
    let store = &hba.get().ports[0].disk.as_ref().unwrap().store;
    for k in 0..2048 {
        assert_eq!(store[2000 * 512 + k], buf[k]);
    }
    // And the source was cleaned before the HBA read it.
    let ops = dma.arena.ops();
    assert!(
        ops.iter().any(|&(op, _, n)| op == 1 && n == 2048),
        "expected a clean, got {:?}",
        ops,
    );
}

#[test]
fn sync_write_readback_classic() {
    let (hba, dma, mut a) = up(Version::Classic, Some(ncq_disk(4096)), Some(true));
    let mut buf = [0u8; 512];
    for (k, b) in buf.iter_mut().enumerate() {
        *b = (k * 3) as u8;
    }
    a.port(0).unwrap().write(&hba, &dma, 7, &buf).unwrap();
    let mut back = [0u8; 512];
    a.port(0).unwrap().read(&hba, &dma, 7, &mut back).unwrap();
    assert_eq!(&buf[..], &back[..]);
}

#[test]
fn ncq_queue_progress() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(65536)), Some(true));
    hba.get_mut().set_defer(true);
    let mut bufs = Vec::new();
    for _ in 0..16 {
        bufs.push(dma.arena.alloc(4096).expect("alloc").0);
    }
    // NCS 15+1 = 16 slots: all sixteen commands are accepted.
    for r in 0u64..16 {
        let ok = a
            .port(0)
            .unwrap()
            .queue(&hba, &dma, r, &[(r * 8, 8, bufs[r as usize] as u64)], false);
        assert!(ok, "queue {r}");
    }
    assert_eq!(a.port(0).unwrap().depth(), 16);
    assert_eq!(a.port(0).unwrap().room(), 0);
    // The pool is full: the seventeenth must be refused.
    assert!(!a
        .port(0)
        .unwrap()
        .queue(&hba, &dma, 16, &[(16 * 8, 8, bufs[0] as u64)], false));
    hba.get_mut().set_defer(false);
    hba.get_mut().service();
    let mut done: Vec<(u64, bool)> = Vec::new();
    a.port(0)
        .unwrap()
        .progress(&hba, &dma, &mut |req, ok| done.push((req, ok)));
    assert_eq!(done.len(), 16);
    assert!(done.iter().all(|&(_, ok)| ok));
    assert_eq!(a.port(0).unwrap().depth(), 0);
    // Each buffer holds its own sector range.
    for r in 0u64..16 {
        let got = dma.arena.read(bufs[r as usize], 8);
        for (k, g) in got.iter().enumerate() {
            assert_eq!(*g, seed(r * 8 + k as u64 / 512, k % 512));
        }
    }
}

#[test]
fn ncq_error_recovers() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(65536)), Some(true));
    hba.get_mut().set_defer(true);
    let b0 = dma.arena.alloc(4096).expect("alloc").0;
    let b1 = dma.arena.alloc(4096).expect("alloc").0;
    assert!(a.port(0).unwrap().queue(&hba, &dma, 1, &[(0, 8, b0 as u64)], false));
    assert!(a.port(0).unwrap().queue(&hba, &dma, 2, &[(8, 8, b1 as u64)], false));
    // The next command to run aborts with a fatal link error.
    hba.get_mut().ports[0].disk.as_mut().unwrap().inject = (1 << 30) | (1 << 27);
    hba.get_mut().service();
    let mut done: Vec<(u64, bool)> = Vec::new();
    a.port(0)
        .unwrap()
        .progress(&hba, &dma, &mut |req, ok| done.push((req, ok)));
    // The port-wide fatal event marks every in-flight slot failed.
    assert_eq!(done.len(), 2);
    assert!(done.iter().all(|&(_, ok)| !ok));
    // The port must still be usable afterwards: a fresh sync read.
    hba.get_mut().set_defer(false);
    let mut buf = [0u8; 512];
    a.port(0).unwrap().read(&hba, &dma, 40, &mut buf).unwrap();
    for (k, &x) in buf.iter().enumerate() {
        assert_eq!(x, seed(40, k));
    }
}

#[test]
fn flush_completes() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(4096)), Some(true));
    assert!(a.port(0).unwrap().flush(&hba, &dma).is_ok());
}

/// A flush goes out alone: not while reads are with the disk, and no read
/// goes out beside it. It is answered once, through `progress`.
#[test]
fn queued_flush_goes_alone() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(65536)), Some(true));
    let b = dma.arena.alloc(4096).expect("alloc").0 as u64;
    hba.get_mut().set_defer(true);
    assert!(a.port(0).unwrap().queue(&hba, &dma, 1, &[(0, 8, b)], false));
    assert_eq!(a.port(0).unwrap().queue_flush(&hba, &dma, 2), crate::block::Flush::Busy);
    let mut got = std::vec::Vec::new();
    hba.get_mut().service();
    a.progress(0, &dma, &mut |r, ok| got.push((r, ok)));
    assert_eq!(got, [(1, true)]);

    assert_eq!(a.port(0).unwrap().queue_flush(&hba, &dma, 3), crate::block::Flush::Queued(3));
    assert!(!a.port(0).unwrap().queue(&hba, &dma, 4, &[(0, 8, b)], false));
    assert_eq!(a.port(0).unwrap().queue_flush(&hba, &dma, 5), crate::block::Flush::Busy);
    got.clear();
    a.progress(0, &dma, &mut |r, ok| got.push((r, ok)));
    assert!(got.is_empty());
    hba.get_mut().service();
    a.progress(0, &dma, &mut |r, ok| got.push((r, ok)));
    a.progress(0, &dma, &mut |r, ok| got.push((r, ok)));
    assert_eq!(got, [(3, true)]);

    assert!(a.port(0).unwrap().queue(&hba, &dma, 6, &[(0, 8, b)], false));
}

#[test]
fn ack_clears_global() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(4096)), Some(true));
    let mut buf = [0u8; 512];
    a.port(0).unwrap().read(&hba, &dma, 0, &mut buf).unwrap();
    // The completion left the port bit in the global status.
    assert_ne!(hba.get().reg[2] & 1, 0);
    let n = a.ack();
    assert_eq!(n, 1);
    assert_eq!(hba.get().reg[2] & 1, 0);
}

#[test]
fn queue_refuses_noncontiguous() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(65536)), Some(true));
    let b = dma.arena.alloc(8192).expect("alloc").0;
    let ok = a
        .port(0)
        .unwrap()
        .queue(&hba, &dma, 1, &[(0, 8, b as u64), (16, 8, (b + 4096) as u64)], false);
    assert!(!ok);
}

#[test]
fn queue_refuses_when_full() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(65536)), Some(true));
    hba.get_mut().set_defer(true);
    let b = dma.arena.alloc(4096).expect("alloc").0;
    // Fill all 16 slots of the pool.
    for r in 0u64..16 {
        assert!(a.port(0).unwrap().queue(&hba, &dma, r, &[(r * 8, 8, b as u64)], false));
    }
    assert_eq!(a.port(0).unwrap().room(), 0);
    // The pool is full: the next one must be refused.
    assert!(!a.port(0).unwrap().queue(&hba, &dma, 16, &[(16 * 8, 8, b as u64)], false));
}

#[test]
fn sixteen_bit_device() {
    // No NCQ, 28-bit LBA only.
    let disk = SimDisk::new(16384, false, 0, "OLD 2.5IN", false);
    let (hba, dma, mut a) = up(Version::V3, Some(disk), Some(true));
    let id = a.identify(0).unwrap();
    assert!(!id.ncq);
    assert!(!id.lba48);
    // queue is unavailable without NCQ.
    let b = dma.arena.alloc(4096).expect("alloc").0;
    assert!(!a.port(0).unwrap().queue(&hba, &dma, 1, &[(0, 8, b as u64)], false));
    assert_eq!(a.port(0).unwrap().room(), 1);
    assert_eq!(a.port(0).unwrap().depth(), 0);
    let mut buf = [0u8; 1024];
    a.port(0).unwrap().read(&hba, &dma, 250, &mut buf).unwrap();
    for (k, &x) in buf.iter().enumerate() {
        assert_eq!(x, seed(250 + k as u64 / 512, k % 512));
    }
}

#[test]
fn ncq_depth_caps_slots() {
    // Device advertises depth 8 -> 8 NCQ slots, below the 16 NCS.
    let disk = SimDisk::new(16384, true, 8, "DEEP8", true);
    let (_hba, _dma, mut a) = up(Version::V3, Some(disk), Some(true));
    let id = a.identify(0).unwrap();
    assert!(id.ncq);
    assert_eq!(id.ncq_depth, 8);
    assert_eq!(a.port(0).unwrap().room(), 8);
}

/// A single 10 MiB run must split into three PRDT entries of at
/// most 4 MiB each and every byte must arrive.
#[test]
fn multi_prdt_request() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(65536)), Some(true));
    hba.get_mut().set_defer(true);
    let b = dma.arena.alloc(10 * 1024 * 1024).expect("alloc").0;
    let n = (10 * 1024 * 1024 / 512) as u64;
    assert!(a.port(0).unwrap().queue(&hba, &dma, 7, &[(0, n, b as u64)], false));
    hba.get_mut().set_defer(false);
    hba.get_mut().service();
    let mut done: Vec<(u64, bool)> = Vec::new();
    a.port(0)
        .unwrap()
        .progress(&hba, &dma, &mut |req, ok| done.push((req, ok)));
    assert_eq!(done, vec![(7, true)]);
    for i in 0..n {
        let off = (i as usize) * 512;
        let got = dma.arena.read(b + off, 512);
        let want: Vec<u8> = (0..512).map(|k| seed(i, k)).collect();
        assert_eq!(got, want, "sector {i}");
    }
}




/// A 32-slot NCQ pool takes all 32 reads at once; the engine runs
/// them and progress() reports every request exactly once.
#[test]
fn ncq_32_queued() {
    let (hba, dma, mut a) = up(Version::V332, Some(ncq_disk(65536)), Some(true));
    hba.get_mut().set_defer(true);
    let mut bufs = Vec::new();
    for i in 0..32 {
        let b = dma.arena.alloc(4096).expect("alloc").0;
        assert!(a.port(0).unwrap().queue(&hba, &dma, (100 + i) as u64, &[(i as u64 * 8, 8, b as u64)], false), "slot {i}");
        bufs.push(b);
    }
    assert_eq!(a.port(0).unwrap().room(), 0);
    assert_eq!(a.port(0).unwrap().depth(), 32);
    hba.get_mut().set_defer(false);
    hba.get_mut().service();
    let mut done: Vec<(u64, bool)> = Vec::new();
    a.port(0)
        .unwrap()
        .progress(&hba, &dma, &mut |req, ok| done.push((req, ok)));
    assert_eq!(done.len(), 32);
    assert!(done.iter().all(|d| d.1));
    done.sort();
    assert_eq!(done[0].0, 100);
    assert_eq!(done[31].0, 131);
    // Spot-check the data: every request's first sector.
    for (i, b) in bufs.iter().enumerate() {
        let got = dma.arena.read(*b, 512);
        let want: Vec<u8> = (0..512).map(|k| seed(i as u64 * 8, k)).collect();
        assert_eq!(got, want, "request {i}");
    }
}

/// Completions arrive out of issue order; progress() must report
/// them in arrival order, one per arrival.
#[test]
fn ncq_out_of_order_completions() {
    let (hba, dma, mut a) = up(Version::V332, Some(ncq_disk(65536)), Some(true));
    hba.get_mut().set_defer(true);
    for i in 0..32 {
        let b = dma.arena.alloc(4096).expect("alloc").0;
        assert!(a
            .port(0)
            .unwrap()
            .queue(&hba, &dma, (100 + i) as u64, &[(i as u64 * 8, 8, b as u64)], false));
    }
    // Complete the top five tags in reverse, one at a time.
    let mut done: Vec<(u64, bool)> = Vec::new();
    for i in 0..5 {
        hba.get_mut().complete_slot(0, 31 - i);
        a.port(0)
            .unwrap()
            .progress(&hba, &dma, &mut |req, ok| done.push((req, ok)));
    }
    assert_eq!(
        done,
        vec![(131, true), (130, true), (129, true), (128, true), (127, true)]
    );
    assert_eq!(a.port(0).unwrap().depth(), 27);
    // The engine then finishes the rest in slot order.
    hba.get_mut().set_defer(false);
    hba.get_mut().service();
    a.port(0)
        .unwrap()
        .progress(&hba, &dma, &mut |req, ok| done.push((req, ok)));
    assert_eq!(done.len(), 32);
    assert!(done.iter().all(|d| d.1));
    assert_eq!(a.port(0).unwrap().room(), 32);
}

/// The upper-32 descriptor registers are only programmed when the
/// HBA reports 64-bit addressing.
#[test]
fn s64a_gates_upper_registers() {
    let hba = HbaRef::new(Version::V3, Some(ncq_disk(4096)), 1);
    hba.get_mut().set_bios(true);
    hba.get_mut().raise_arena(); // DMA base 0x4_0000_0000 (above 4 GiB)
    let dma = hba.get().dma.clone();
    let _a = Ahci::new(hba.clone(), &dma).expect("bringup");
    let h = hba.get();
    assert_eq!(h.ports[0].reg[1], 4); // CLBU: 0x4_0000_0000's high word
    assert_eq!(h.ports[0].reg[3], 4); // FBU
    // A 32-bit HBA must leave them untouched (they are read-only
    // zeros there).
    let (hba, _dma, mut a) = up(Version::Legacy, Some(ncq_disk(4096)), None);
    assert_eq!(hba.get().ports[0].reg[1], 0);
    assert_eq!(hba.get().ports[0].reg[3], 0);
    assert!(a.port(0).unwrap().ncq());
}

/// Word 106 bit 12 routes the sector size to words 117-118.
#[test]
fn four_k_sector_decode() {
    let mut disk = ncq_disk(4096);
    disk.set_lss(4096);
    let (_hba, _dma, a) = up(Version::V3, Some(disk), Some(true));
    let id = a.identify(0).unwrap();
    assert_eq!(id.sector_size, 4096);
}

/// Byte-exact encoding of the command FIS, checked against the SATA
/// 2.6 Register (H2D) FIS layout independently of the driver's
/// constants.
fn fis20(arena: &Arena, ctb: usize) -> [u8; 20] {
    let mut w = [0u8; 20];
    for k in 0..5 {
        w[k * 4..k * 4 + 4].copy_from_slice(&arena.read32(ctb + k * 4).to_le_bytes());
    }
    w
}

/// READ FPDMA QUEUED, tag 5, LBA 0x1234_5678, 8 sectors.
#[test]
fn golden_read_fpdma_queued() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(4096)), Some(true));
    hba.get_mut().set_defer(true);
    // Five filler requests so the golden one lands in slot 5.
    for k in 0..5u64 {
        let (v, _) = dma.alloc_pages(1).unwrap();
        assert!(a.port(0).unwrap().queue(&hba, &dma, 100 + k, &[(k * 16, 8, v)], true));
    }
    let (v, _) = dma.alloc_pages(1).unwrap();
    assert!(a.port(0).unwrap().queue(&hba, &dma, 200, &[(0x1234_5678, 8, v)], false));
    let clb = (hba.get().ports[0].reg[1] as u64) << 32 | hba.get().ports[0].reg[0] as u64;
    // The tables run at clb + 0x400 with a 0x100 stride.
    let w = fis20(&hba.get().dma.arena, clb as usize + 0x400 + 5 * 0x100);
    assert_eq!(
        w,
        [
            0x27, 0x80, 0x60, 0x08,
            0x78, 0x56, 0x34, 0x40,
            0x12, 0x00, 0x00, 0x00,
            0x28, 0x00, 0x00, 0x00,
            0, 0, 0, 0,
        ],
    );
    let hdr = hba.get().dma.arena.read32(clb as usize + 5 * 32);
    assert_eq!(hdr & 0x000f, 5); // CFL: 5 dwords
    assert_eq!(hdr & 0x0020, 0); // W clear
    assert_eq!((hdr >> 16) & 0xffff, 1); // one PRDT entry
}

/// IDENTIFY DEVICE: C set, everything else zero.
#[test]
fn golden_identify() {
    let (hba, _dma, _a) = up(Version::V3, Some(ncq_disk(4096)), Some(true));
    let clb = (hba.get().ports[0].reg[1] as u64) << 32 | hba.get().ports[0].reg[0] as u64;
    let w = fis20(&hba.get().dma.arena, clb as usize + 0x400);
    assert_eq!(
        w,
        [
            0x27, 0x80, 0xEC, 0,
            0, 0, 0, 0,
            0, 0, 0, 0,
            0, 0, 0, 0,
            0, 0, 0, 0,
        ],
    );
    assert_eq!(hba.get().dma.arena.read32(clb as usize) & 0x000f, 5);
}

/// WRITE DMA EXT, LBA 0x1_0000_0000, count 0x100 (256 sectors).
#[test]
fn golden_write_dma_ext() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(4096)), Some(true));
    hba.get_mut().set_defer(true);
    let (v, _) = dma.alloc_pages(1).unwrap();
    a.port(0)
        .unwrap()
        .build(
            &hba,
            &dma,
            0,
            0x35,
            true,
            true,
            false,
            0x1_0000_0000,
            0,
            0x100,
            &[(dma.map(v).unwrap(), 256 * 512 - 1)],
        );
    let clb = (hba.get().ports[0].reg[1] as u64) << 32 | hba.get().ports[0].reg[0] as u64;
    let w = fis20(&hba.get().dma.arena, clb as usize + 0x400);
    assert_eq!(
        w,
        [
            0x27, 0x80, 0x35, 0,
            0, 0, 0, 0x40,
            0, 0x01, 0, 0,
            0x00, 0x01, 0, 0,
            0, 0, 0, 0,
        ],
    );
    let hdr = hba.get().dma.arena.read32(clb as usize);
    assert_eq!(hdr & 0x000f, 5); // CFL: 5 dwords
    assert_eq!(hdr & 0x0040, 1 << 6); // W set
}

/// The controller-wide view the kernel adapter uses: `slots` reports the
/// command pool the ports were brought up with, and `progress` completes a
/// port's queued commands without the caller holding the port itself.
#[test]
fn controller_slots_and_progress() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(65536)), Some(true));
    assert_eq!(a.slots(), 16, "CAP.NCS 15 gives sixteen command slots");
    assert_eq!(a.active_ports(), &[0]);
    let buf = dma.arena.alloc(4096).expect("alloc").0;
    hba.get_mut().set_defer(true);
    assert!(a.port(0).unwrap().queue(&hba, &dma, 7, &[(8, 8, buf as u64)], false));
    hba.get_mut().set_defer(false);
    hba.get_mut().service();
    let mut done: Vec<(u64, bool)> = Vec::new();
    a.progress(0, &dma, &mut |req, ok| done.push((req, ok)));
    assert_eq!(done, vec![(7, true)]);
    assert_eq!(a.port(0).unwrap().depth(), 0);
    // A port with no device is a no-op rather than a panic.
    a.progress(3, &dma, &mut |_, _| panic!("port 3 has no disk"));
}

/// A controller with no NCQ still reports the command slots it has, but its
/// port queues nothing: the only path is the synchronous 16-bit one.
#[test]
fn sixteen_bit_port_does_not_queue() {
    let (_hba, _dma, mut a) = up(Version::V3, Some(SimDisk::new(16384, false, 0, "OLD 2.5IN", false)), Some(true));
    assert_eq!(a.slots(), 16);
    assert!(!a.port(0).unwrap().ncq());
    assert_eq!(a.port(0).unwrap().room(), 1);
}

/// A 4096-byte-sector disk: the block layer counts in its own sectors, so a
/// logical block must become eight device sectors, and the data still moves
/// through the bounce buffer in 512-byte units.
#[test]
fn big_sector_disk_read_write() {
    let mut disk = SimDisk::new(65536, true, 32, "4K SECTOR", true);
    disk.lss = 4096;
    let (hba, dma, mut a) = up(Version::V3, Some(disk), Some(true));
    let id = *a.identify(0).unwrap();
    assert_eq!(id.sector_size, 4096);
    let mut buf = vec![0u8; 4096];
    for (k, b) in buf.iter_mut().enumerate() {
        *b = (k as u8).wrapping_mul(11) ^ 0x3c;
    }
    a.port(0).unwrap().write(&hba, &dma, 3, &buf).unwrap();
    let mut back = vec![0u8; 4096];
    a.port(0).unwrap().read(&hba, &dma, 3, &mut back).unwrap();
    assert_eq!(buf, back);
}

/// A 64 KiB synchronous read is one command through the whole bounce buffer,
/// not sixty-four 1 KiB commands: the header's PRDBC says so.
#[test]
fn large_sync_read_is_one_command() {
    let (hba, dma, mut a) = up(Version::V3, Some(ncq_disk(65536)), Some(true));
    hba.get_mut().set_defer(true);
    // With defer on the command never completes, so the bounded wait would
    // fail; issue it by hand through the same path the read uses and look at
    // the header it built.
    let id = *a.identify(0).unwrap();
    assert_eq!(id.sector_size, 512);
    a.port(0).unwrap().build(
        &hba,
        &dma,
        0,
        0x60,
        true,
        false,
        true,
        0,
        128,
        0,
        &[(dma.arena.alloc(65536).expect("alloc").0 as u64, 65535)],
    );
    let clb = (hba.get().ports[0].reg[1] as u64) << 32 | hba.get().ports[0].reg[0] as u64;
    assert_eq!(hba.get().dma.arena.read32(clb as usize + 4), 65536, "PRDBC is the whole 64 KiB");
    assert_eq!((hba.get().dma.arena.read32(clb as usize) >> 16) & 0xffff, 1, "one PRDT entry");
}

/// A port with nothing plugged in never leaves DET=0, so the COMRESET wait
/// fails on it. That is the state of most ports on any controller - q35's
/// AHCI has six, and one disk sits on port 0 - so a failed reset means "no
/// disk here", and the controller must still come up with the port that has
/// one. It used to fail the whole probe with NoDevice.
#[test]
fn a_port_with_no_link_does_not_take_the_controller_down() {
    let hba = HbaRef::new(Version::V3, Some(ncq_disk(4096)), 6);
    // Ports 1..5 have no disk: the model leaves them at SIG 0xffff_ffff and
    // they never reach DET=3.
    let dma = hba.get().dma.clone();
    let ctl = Ahci::new(hba, &dma).expect("the controller comes up with the one disk it has");
    assert_eq!(ctl.active_ports(), &[0], "only port 0 has a disk");
    assert_eq!(ctl.slots(), 16, "and the command slots are still the HBA's");
}

/// Every empty port's COMRESET is released (SCTL.DET back to 0) even though
/// no device answered: a port left at DET=1 stays in reset for the boot, and
/// a drive fitted later could never train on it. The empty ports are probed
/// together, so their cost is one shared window, not one per port.
#[test]
fn an_empty_port_is_not_left_in_reset() {
    let hba = HbaRef::new(Version::V3, Some(ncq_disk(4096)), 6);
    let dma = hba.get().dma.clone();
    let ctl = Ahci::new(hba.clone(), &dma).expect("the controller comes up with the one disk it has");
    assert_eq!(ctl.active_ports(), &[0]);
    for n in 1..6 {
        assert_eq!(hba.get().ports[n].reg[11] & 0xf, 0, "port {n}: SCTL.DET released");
        assert_eq!(hba.get().ports[n].reg[10] & 3, 0, "port {n}: still no link");
    }
}

/// The same controller with nothing at all plugged in is NoDevice, which is
/// what the boot line says: no disk, not no controller.
#[test]
fn every_port_empty_is_no_device() {
    let hba = HbaRef::new(Version::V3, None, 6);
    let dma = hba.get().dma.clone();
    assert_eq!(Ahci::new(hba, &dma).err(), Some(Error::NoDevice));
}
