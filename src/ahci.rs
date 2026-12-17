//! Serial ATA AHCI driver for one host controller, every port with a live
//! disk.  NCQ first, 16-bit as fallback, no core-0 waiting anywhere on the
//! asynchronous path.
//!
//! Register layout, port bring-up, command construction and completion
//! follow the Serial ATA AHCI 1.3.1 specification and ATA8-ACS.  The
//! global and per-port register maps are identical across every
//! published revision (0.95 through 1.3.1); the one revision-dependent
//! part is the BIOS/OS ownership handshake, gated by the CAP2.BOH bit
//! (1.3 and later) or, failing that, the VS version register (1.2): see
//! `take_ownership`.  1.3+ use the BOHC semaphore bits, 1.2 the classic
//! OS/BIOS fields, and 1.0/1.1 have no register at all.  Completion is the same everywhere: a
//! command is done when its PxCI bit (16-bit commands) or its PxSACT
//! bit (NCQ) clears, per AHCI 5.5.3.
//!
//! Core 0 contract: nothing in this module polls.  `read` and `flush` are
//! synchronous, are only called on the boot path before the desktop is
//! live, and spin on a register with a short bound (200 ms) - short because
//! it is a spin, not because a flush is quick: a disk is allowed to hold a
//! flush for tens of seconds, which is why the install engine asks for one
//! with `queue_flush` instead.  `queue` and `queue_flush` issue without
//! waiting; `progress` only ever returns after seeing an HBA interrupt, an
//! explicit nudge, or a command that has run past its deadline, so the
//! desktop path never burns a cycle that was not first earned by hardware.

use crate::block;

/// Physical register access relative to the controller BAR base.
/// Implementations must be `Send` and must not block for long.
pub trait Regs: Send {
    fn read32(&self, off: u32) -> u32;
    fn write32(&self, off: u32, v: u32);
}

/// DMA allocation and cache maintenance for the HBA's descriptors.
/// `alloc_pages` returns a (virtual, physical) pair for `n` contiguous
/// page-aligned pages; the allocation is kept for the device's whole
/// life (the HBA dereferences it at any time), so no free hook is
/// needed.  Cache hooks are no-ops by default for cache-coherent
/// targets; the kernel adapter must invalidate after a read completion
/// and clean before a write issue.
pub trait Dma: Send {
    fn alloc_pages(&self, n: usize) -> Option<(u64, u64)>;
    /// Virtual-to-physical translation for a page-aligned address, for
    /// PRDT entries into caller buffers.
    fn map(&self, virt: u64) -> Option<u64>;
    /// Read `out.len()` bytes from a virtual address into `out`.
    fn rmem(&self, virt: u64, out: &mut [u8]);
    /// Write `data` to a virtual address.
    fn wmem(&self, virt: u64, data: &[u8]);
    /// Release HBA-owned memory (only needed when a probe fails).
    fn free(&self, _virt: u64, _len: usize) {}
    fn clean(&self, _phys: u64, _len: usize) {}
    fn invalidate(&self, _phys: u64, _len: usize) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// No AHCI controller at the given PCI function, or an unknown
    /// revision the register handshake could not place.
    NoHba,
    /// BIOS/UEFI still owns the controller (BOH handshake timed out).
    NoOwnership,
    /// DMA memory for command lists or data could not be allocated.
    NoMemory,
    /// Port has no device, the device is not a disk, or no live port
    /// at all.
    NoDevice,
    /// A bounded wait on the boot path expired (link, reset or a
    /// synchronous command).
    Timeout,
    /// The request could not be issued (unmapped buffer, a size the
    /// device or the slot pool cannot hold, or a transport failure).
    Io,
}

// Global (HBA) register offsets, identical across every published
// AHCI revision (0.95 through 1.3.1): CAP 0x00, GHC 0x04, IS 0x08,
// PI 0x0c, VS 0x10.  1.3.1 additionally defines CCC and EM registers
// from 0x14 up, CAP2 at 0x24 and BOHC at 0x28; only the latter two
// are needed here.
const OFF_CAP: u32 = 0x00;
const OFF_GHC: u32 = 0x04;
const OFF_INT_STAT: u32 = 0x08;
const OFF_PI: u32 = 0x0c;
const OFF_VS: u32 = 0x10;
const OFF_CAP2: u32 = 0x24;
const OFF_BOH: u32 = 0x28;

// CAP bits (the layout is the same in 1.0 and 1.3.1): NCS 12:8 and
// NP 4:0 are 0-based; SNCQ is 30, S64A is 31.
const CAP_NCS_MASK: u32 = 0x0000_1f00;
const CAP_S64A: u32 = 1 << 31;
const CAP_SNCQ: u32 = 1 << 30;
// CAP2 (1.3.1, 0x24): bit 0 indicates that the BOHC register exists;
// without it there is no BIOS/OS handoff at all.
const CAP2_BOH: u32 = 0x01;

// GHC.
const GHC_AE: u32 = 0x8000_0000;
// BOH bits.  1.3.1: BOS 0, OOS 1, BB 4; ownership is OOS set, BOS
// clear.  Pre-1.3: OS field 3:0, BIOS field 7:4; handoff when the OS
// field is all set and the BIOS field all clear.
const BOH_BOS: u32 = 0x01;
const BOH_OOS: u32 = 0x02;
const BOH_BB: u32 = 0x10;
const BOH_OS_FIELD: u32 = 0x0f;
const BOH_BIOS_FIELD: u32 = 0xf0;

// Per-port register offsets, added to the port base (0x100 + n*0x80);
// identical across every published AHCI revision.
const P_OFF_CLB: u32 = 0x00;
const P_OFF_CLBU: u32 = 0x04;
const P_OFF_FB: u32 = 0x08;
const P_OFF_FBU: u32 = 0x0c;
const P_OFF_IS: u32 = 0x10;
const P_OFF_IE: u32 = 0x14;
const P_OFF_CMD: u32 = 0x18;
const P_OFF_TFD: u32 = 0x20;
const P_OFF_SIG: u32 = 0x24;
const P_OFF_SSTS: u32 = 0x28;
const P_OFF_SCTL: u32 = 0x2c;
const P_OFF_SERR: u32 = 0x30;
const P_OFF_SACT: u32 = 0x34;
const P_OFF_CI: u32 = 0x38;
const P_OFF_FBS: u32 = 0x40; // Port Multiplier FIS-based switching
const P_OFF_DEVSLP: u32 = 0x44;

// PxCMD, identical in 1.0 and 1.3.1: ST 0, SUD 1, POD 2, CLO 3,
// FRE 4, MPSS 13, FR 14, CR 15.
const CMD_ST: u32 = 1 << 0;
const CMD_SUD: u32 = 1 << 1;
const CMD_POD: u32 = 1 << 2;
const CMD_CLO: u32 = 1 << 3;
const CMD_FRE: u32 = 1 << 4;
const CMD_CR: u32 = 1 << 15;
// PxIS fatal bits, common to every published AHCI revision: TFES 30,
// HBFS 29, HBDS 28, IFS 27.
const IS_FATAL: u32 = 0x09c0_0000;
// PxIE mask: everything that can make a command finish or fail.
// 1.3.1: TFEE 30, HBFE 29, HBDE 28, IFE 27, INFE 26, OFE 24, SDBE 3,
// DSE 2, PSE 1, DHRE 0.  Older controllers also report each queued
// completion in the low word (tag bits), which the mask covers.
const IE_PORT: u32 = 0x7900_ffff;
// TFD status bits: byte 0 of PxTFD is the ATA status register. ERR 0, DRQ 3,
// DRDY 6, BSY 7. An idle drive reads 0x50 (DRDY, and the old seek-complete
// bit 4), which is how firmware leaves a port it has started from.
const TFD_ERR: u8 = 0x01;
const TFD_DRQ: u8 = 0x08;
const TFD_BSY: u8 = 0x80;
// PxSSTS.DET: 0 offline, 1 phy reset, 2 partial, 3 ready.
const SSTS_DET_OFF: u32 = 0;
const SSTS_DET_RST: u32 = 1;
const SSTS_DET_PART: u32 = 2;
const SSTS_DET_READY: u32 = 3;
// PxSCTL.DET, same encoding.
// SATA signature for a hard disk device.
const SIG_HDD: u32 = 0x0000_0101;
// ATA opcodes.
const CMD_READ_DMA_EXT: u8 = 0x25;
const CMD_WRITE_DMA_EXT: u8 = 0x35;
const CMD_FPDMA_READ: u8 = 0x60;
const CMD_FPDMA_WRITE: u8 = 0x61;
const CMD_IDENTIFY: u8 = 0xec;
// FLUSH CACHE (28-bit) and FLUSH CACHE EXT (48-bit LBA devices).
const CMD_FLUSH: u8 = 0xe7;
const CMD_FLUSH_EXT: u8 = 0xea;
// The 20-byte Register (H2D) FIS, the command form of every CFIS
// slot (SATA 2.6 section 5.8, as placed in the command table by
// AHCI 1.3.1 5.6.4.1): byte 0 the type 0x27, byte 1 the C flag, byte
// 2 the command, bytes 3 and 11 the Feature, bytes 4-6 the LBA 23:0,
// byte 7 the device (bit 6 is the 48-bit LBA flag, bits 3:0 the LBA
// 27:24 in the 28-bit form), bytes 8-10 the LBA 47:24, bytes 12-13
// the Count, bytes 14-19 the ICC, the Control and reserved.
const FIS_TYPE_CMD: u8 = 0x27;
const FIS_C: u8 = 1 << 7; // command, not result
const FIS_DEV_LBA: u8 = 1 << 6; // LBA mode
// Command header DW0, identical in 1.0 and 1.3.1: PRDTL 31:16,
// W 6, A 5, CFL 4:0.  DW1 is PRDBC (the total data bytes).
const H_PRDTL_SH: u32 = 16;
const H_W: u32 = 1 << 6;
const H_CFL: u32 = 5; // the 20-byte Register (H2D) FIS is 5 dwords
// Command table layout (256-byte stride, bytes from the table base):
// CFIS 0x00, ACMD 0x40, reserved item 0x50, PRDT 0x80.
const TBL_CFIS: usize = 0x00;
const TBL_ACMD: usize = 0x40;
const TBL_PRDT: usize = 0x80;
const TBL_PRDT_MAX: usize = 8; // 128 bytes / 16 per entry
// Largest PRDT entry: the DBC field is 22 bits (0-based), so one
// entry carries at most 4 MiB - 1 bytes; the byte count is kept
// sector-aligned and even, which leaves DBC odd.
const PRDT_MAX_RAW: usize = 4 * 1024 * 1024 - 2;
// Max in-flight NCQ commands: also the upper bound of our slot pool.
const MAX_SLOTS: usize = 32;
// Largest byte count one synchronous command moves through the port's
// data buffer. The bounce buffer is 64 KiB, so a 512-byte-sector disk moves
// 128 sectors per command and a 4096-byte-sector disk sixteen.
const MAX_SYNC_BYTES: usize = 64 * 1024;
/// Pages the bounce buffer takes: 16, so `MAX_SYNC_BYTES` is exactly its
/// size and one command can move it whole.
const SYNC_PAGES: usize = MAX_SYNC_BYTES / 4096;
// Bounded spin budgets for the boot-path waits (iterations).
const WAIT_LONG: u32 = 200_000; // link up / COMRESET
const WAIT_SHORT: u32 = 10_000; // command engine idle
/// The queue's deadline for one FLUSH CACHE, in microseconds of the kernel
/// clock. ATA8-ACS gives a flush no bound the host can spin on: the command
/// ends when the device has pushed its write cache out, and a disk with a
/// large cache behind a slow medium takes tens of seconds over it (the ATA
/// figures run to 30 s and past it). The boot-path `flush` cannot wait that
/// long on any core, so it asks for less time than a queue can and the
/// queued flush gets this: nothing is spent waiting for the deadline, which
/// `progress` compares on a lap the run loop was making anyway.
const FLUSH_DEADLINE_US: u64 = 120_000_000;
// Link bring-up, in microseconds of the kernel clock (AHCI 10.4.2 and the
// SATA OOB timing): COMRESET held at least 1 ms; COMINIT from a present
// device within 10 ms of the release; then the link trains, and the device
// clears BSY once it is up (an SSD in well under a second).
const COMRESET_HOLD_US: u64 = 1_000;
const PRESENCE_US: u64 = 10_000;
const LINK_US: u64 = 100_000;
const READY_US: u64 = 1_000_000;

/// The in-flight bookkeeping for a command in one 256-byte command
/// table slot (NCQ tag, or the single synchronous 16-bit slot).
#[repr(C)]
#[derive(Clone, Copy)]
struct Slot {
    /// Async request id (0 when unused), or the sync request marker.
    pub req: u64,
    /// Sector count of the request.
    pub sectors: u32,
    pub write: bool,
    pub ncq: bool,
    pub in_flight: bool,
    /// The kernel clock when the command went out, in microseconds, for the
    /// one command that may legitimately run a long time. Zero in the host
    /// build, which has no clock (see `clock_us`).
    pub began: u64,
    /// How long the device may hold this slot before the driver reports the
    /// command as answered-and-failed. Zero means no deadline here: a data
    /// request's caller watches it and gives its own verdict.
    pub deadline: u64,
    /// PRDT entries: (physical address, byte count - 1).
    pub prdt: [(u64, u32); TBL_PRDT_MAX],
    pub n_prdt: u32,
}

impl Slot {
    const EMPTY: Slot = Slot {
        req: 0,
        sectors: 0,
        write: false,
        ncq: false,
        in_flight: false,
        began: 0,
        deadline: 0,
        prdt: [(0, 0); TBL_PRDT_MAX],
        n_prdt: 0,
    };
}

/// A chunk of pinned, page-aligned DMA memory.
#[derive(Clone, Copy)]
struct Buf {
    pub virt: u64,
    pub phys: u64,
    pub len: usize,
}

impl Buf {
    const NONE: Buf = Buf { virt: 0, phys: 0, len: 0 };
}

/// Decoded IDENTIFY DEVICE data for one disk.
#[derive(Clone, Copy)]
pub struct Identify {
    pub sectors: u64,
    /// Logical sector size in bytes (normally 512; can be 1024).
    pub sector_size: u16,
    /// 48-bit LBA supported (words 83 bit 10).
    pub lba48: bool,
    pub ncq: bool,
    /// NCQ queue depth (0 when NCQ is absent).
    pub ncq_depth: u8,
    pub model: [u8; 40],
}

impl Identify {
    /// Model string, trailing-space trimmed (the stored bytes are
    /// already de-swapped).
    pub fn model_str(&self) -> [u8; 40] {
        let mut out = [0u8; 40];
        let mut n = 0;
        for b in self.model {
            if b == 0 {
                break;
            }
            out[n] = b;
            n += 1;
        }
        while n > 0 && out[n - 1] == b' ' {
            n -= 1;
        }
        out[n..].fill(0);
        out
    }
}

/// One SATA port with a live disk.  Memory (command list, command
/// tables, FIS area, data buffer) is allocated at construction and kept
/// for the port's whole life.
pub struct Port {
    /// Port register base: 0x100 + n * 0x80.
    base: u32,
    ident: Option<Identify>,
    /// The HBA supports 64-bit DMA addressing; the upper-32
    /// descriptor registers are only writable when it does.
    s64a: bool,
    /// NCQ slot pool size; 1 means 16-bit only (no NCQ).
    n_slots: usize,
    slots: [Slot; MAX_SLOTS],
    in_flight: usize,
    list: Buf, // 12 KiB: 32 headers + 32 tables
    fis: Buf,  // 2 pages: received-FIS structure + task-file data
    data: Buf, // 64 KiB synchronous bounce buffer
}

/// One AHCI host controller and its live ports.
pub struct Ahci<R: Regs> {
    regs: R,
    ncs: usize, // NCQ slots the HBA supports (1-based, capped)
    ports: [Option<Port>; 8],
    /// Port numbers that have a live disk, in port order.
    active: [usize; 8],
    n_active: usize,
}

impl<R: Regs> Ahci<R> {
    /// Probe and bring up the controller.  Returns `NoHba` when the
    /// register handshake does not place the revision, `NoOwnership`
    /// when BIOS/UEFI never handed the controller off, and `NoDevice`
    /// when no port has a disk.  This runs on the boot path and spins
    /// with bounded deadlines; it is the only waiting in the module.
    pub fn new(regs: R, dma: &impl Dma) -> Result<Self, Error> {
        // VS is read-only in every revision: major version in bits
        // 31:16, minor in 15:0.  1.3.1 reads 0x0001_0301, 1.2 reads
        // 0x0001_0200, and so on.  An absent or dead controller
        // reads all-ones (or all-zeros) there.
        let vs = regs.read32(OFF_VS);
        if vs == 0 || vs == 0xffff_ffff {
            return Err(Error::NoHba);
        }
        take_ownership(&regs)?;
        let cap = regs.read32(OFF_CAP);
        let ncs = ((cap & CAP_NCS_MASK) >> 8) as usize + 1;
        let ncs = ncs.min(MAX_SLOTS);
        let sncq = cap & CAP_SNCQ != 0;
        let s64a = cap & CAP_S64A != 0;
        // Enable the port phys, then the controller: PxCMD.POD and .SUD are
        // what switch a port's phy on, and a controller enabled over ports
        // whose phys are off has no links to report.
        //
        // The order is the other way round from what a COMRESET needs: the
        // port registers (PxSSTS included) only answer once GHC.AE is set, so
        // every port access before that reads zero. GHC.AE is written last and
        // read back, and only then does the link state mean anything.
        //
        // Cost: one read and one write per implemented port, and one bounded
        // wait for GHC to report the enable, once at boot. No disk is waited
        // on here; a port with nothing plugged in reads DET=0 immediately.
        for n in 0..8u32 {
            let base = 0x100 + n * 0x80;
            regs.write32(base + P_OFF_CMD, regs.read32(base + P_OFF_CMD) | CMD_POD | CMD_SUD);
        }
        // Global enable plus the global interrupt enable (bit 1 of GHC in
        // every revision).
        regs.write32(OFF_GHC, (1 << 31) | 0x02);
        wait_for(|| regs.read32(OFF_GHC) & (1 << 31) != 0, WAIT_SHORT);
        // No port engine is started here: AHCI 5.3.3 starts ST only after
        // the command list is programmed, which happens per port in `start`.
        // A port's phy is on (PxCMD.SUD/.POD above); the probe below gives
        // every port that is not already up one COMRESET.
        let nports = ((cap >> 4) & 0x1f) as usize + 1;
        let nports = nports.min(8);
        // Two passes. The first probes each implemented port's link and asks
        // whether a disk answered: a port already up costs one register read,
        // and only a port that answers needs the whole 12 KiB of DMA memory a
        // started port takes. The second starts and identifies the ports that
        // came up, which is where the memory and the command engine go.
        // Cost: an empty port pays one COMRESET attempt (a bounded wait that
        // ends as soon as the phy reports nothing); a live port pays none
        // when the link is already trained, which is the usual case after a
        // firmware boot.
        // Only the ports PI names exist; the rest of the 32 register blocks
        // are reserved.
        let pi = regs.read32(OFF_PI) & ((1u32 << nports) - 1);
        let up = link_probe(&regs, pi);
        let mut pending = [None; 8];
        let mut n_pending = 0;
        for n in (0..nports).filter(|&n| up & (1 << n) != 0) {
            let base = 0x100 + (n * 0x80) as u32;
            pending[n_pending] = Some((n, PendingPort { base, s64a }));
            n_pending += 1;
        }
        let mut ports: [Option<Port>; 8] = Default::default();
        let mut active = [0; 8];
        let mut n_active = 0;
        for (n, p) in pending[..n_pending].iter().flatten().copied() {
            if let Some(port) = start(&regs, p, ncs, sncq, dma) {
                active[n_active] = n;
                n_active += 1;
                ports[n] = Some(port);
            }
        }
        if n_active == 0 {
            return Err(Error::NoDevice);
        }
        Ok(Ahci {
            regs,
            ncs,
            ports,
            active,
            n_active,
        })
    }

    /// Port numbers that have a live disk.
    pub fn active_ports(&self) -> &[usize] {
        &self.active[..self.n_active]
    }

    /// Command slots the controller offers (CAP.NCS, capped at the driver's
    /// pool): the NCQ depth the ports are brought up with.
    pub fn slots(&self) -> usize {
        self.ncs
    }

    pub fn port(&mut self, n: usize) -> Option<&mut Port> {
        self.ports.get_mut(n).and_then(|p| p.as_mut())
    }

    /// How many in-flight commands the HBA has finished on port `n`,
    /// counted without consuming them: the interrupt path counts for
    /// its own tally, and the waking core's `progress` (through the
    /// block layer's poll) is the one path that completes the slots.
    pub fn port_done(&mut self, n: usize) -> usize {
        if let Some((regs, port)) = self.port_with_regs(n) {
            port.count_done(regs)
        } else {
            0
        }
    }

    /// The `n`-th port together with the controller's register view,
    /// borrowed as disjoint fields: a single command needs both at
    /// once.
    fn port_with_regs(&mut self, n: usize) -> Option<(&R, &mut Port)> {
        let regs = &self.regs;
        let port = self.ports.get_mut(n)?.as_mut()?;
        Some((regs, port))
    }

    pub fn identify(&self, n: usize) -> Option<&Identify> {
        self.ports[n].as_ref().and_then(|p| p.ident.as_ref())
    }

    /// Complete whatever the HBA has finished on port `n`, reporting each
    /// finished request once through `done(req, ok)`. Never waits: it reads
    /// the status registers, so the interrupt handler calls it after `ack`
    /// and a caller that polled calls it on its own schedule.
    pub fn progress(&mut self, n: usize, dma: &impl Dma, done: &mut dyn FnMut(u64, bool)) {
        if let Some((regs, port)) = self.port_with_regs(n) {
            port.progress(regs, dma, done);
        }
    }

    /// Interrupt service: clear every pending port status and report
    /// how many ports had anything to service.  The kernel calls
    /// `block::nudge()` afterwards.
    pub fn ack(&mut self) -> usize {
        let mut n = 0;
        for port in self.ports.iter_mut().flatten() {
            let p = port.r32(&self.regs, P_OFF_IS);
            if p != 0 {
                port.w32(&self.regs, P_OFF_IS, p);
                n += 1;
            }
        }
        if n > 0 {
            // Clear the per-port bits in the global status register.
            let g = self.regs.read32(OFF_INT_STAT);
            self.regs.write32(OFF_INT_STAT, g);
        }
        n
    }
}

/// Take OS ownership of the controller from BIOS/UEFI (AHCI 10.6).
/// The handshake exists only when the controller advertises it: 1.3
/// and later set the CAP2.BOH bit (0x24); 1.2 predates CAP2 and is
/// recognised by its VS minor (0x0200).  1.3+: request by setting OOS
/// and clearing BOS; ownership is OOS set and BOS clear, the firmware
/// releases in response.  1.2: the OS sets its whole field (3:0) and
/// the firmware clears its own (7:4).  1.0, 1.1 and 0.95 have no BOHC
/// register at all, so there is nothing to hand off.
fn take_ownership(regs: &impl Regs) -> Result<(), Error> {
    let cap2 = regs.read32(OFF_CAP2);
    let minor = (regs.read32(OFF_VS) & 0xffff) as u16;
    if (cap2 & CAP2_BOH) != 0 {
        let r = regs.read32(OFF_BOH);
        if (r & BOH_OOS) != 0 && (r & BOH_BOS) == 0 && (r & BOH_BB) == 0 {
            return Ok(()); // already handed off
        }
        // A dead firmware can leave BOS set; the bit is RW, so clear
        // it in the same write as the OOS request.
        regs.write32(OFF_BOH, (r & !BOH_BOS) | BOH_OOS);
        wait_for(
            || {
                let r = regs.read32(OFF_BOH);
                (r & BOH_OOS) != 0 && (r & BOH_BOS) == 0
            },
            WAIT_LONG,
        )
        .ok_or(Error::NoOwnership)
    } else if minor == 0x0200 {
        let r = regs.read32(OFF_BOH);
        if r & BOH_OS_FIELD == BOH_OS_FIELD && r & BOH_BIOS_FIELD == 0 {
            return Ok(()); // firmware already handed off
        }
        // The BIOS field is read-only for the OS; the write is a
        // no-op on those bits.
        regs.write32(OFF_BOH, r | BOH_OS_FIELD);
        wait_for(
            || {
                let r = regs.read32(OFF_BOH);
                r & BOH_OS_FIELD == BOH_OS_FIELD && r & BOH_BIOS_FIELD == 0
            },
            WAIT_LONG,
        )
        .ok_or(Error::NoOwnership)
    } else {
        Ok(())
    }
}

/// A port whose link came up in the first pass, waiting to be started: its
/// register base and whether the HBA addresses 64 bits, which is all the
/// second pass needs from the first.
#[derive(Clone, Copy)]
struct PendingPort {
    base: u32,
    s64a: bool,
}

/// Bring up the links of the ports in `ports` (a PI mask) and return the
/// mask of those whose device came ready.
///
/// A port the firmware left trained reads DET=3 in PxSSTS and is taken as it
/// stands: a COMRESET on a healthy link costs the device a re-identification.
/// Every other port gets a COMRESET (AHCI 10.4.2: SCTL.DET=1 held at least
/// 1 ms, then released with DET=0); a device answers with COMINIT within
/// 10 ms and DET leaves 0, and a port with nothing plugged in stays at DET=0.
///
/// All the ports are reset together and share one deadline, so the cost is
/// one window however many ports there are: nothing when every link is
/// already up; 1 ms hold plus at most 10 ms presence wait when any port reads
/// DET!=3 (the empty-port case, e.g. a Wyse with no M.2 drive); and for a
/// present device, its own link-up and spin-up, bounded by LINK_US/READY_US.
/// All of it is bring-up on the probing core, once.
fn link_probe<R: Regs>(regs: &R, ports: u32) -> u32 {
    let det = |n: u32| regs.read32(0x100 + n * 0x80 + P_OFF_SSTS) & 3;
    let each = |m: u32| (0..8u32).filter(move |&n| m & (1 << n) != 0);
    let mut up = 0u32;
    let mut cold = 0u32;
    for n in each(ports) {
        if det(n) == SSTS_DET_READY {
            up |= 1 << n;
        } else {
            cold |= 1 << n;
        }
    }
    if cold == 0 {
        return up;
    }
    for n in each(cold) {
        regs.write32(0x100 + n * 0x80 + P_OFF_SCTL, SSTS_DET_RST);
    }
    hold_us(COMRESET_HOLD_US);
    for n in each(cold) {
        // Release always, present or not: a port left at DET=1 stays in
        // reset, and nothing could ever train on it.
        regs.write32(0x100 + n * 0x80 + P_OFF_SCTL, 0);
    }
    // Presence: a device's COMINIT moves DET off 0 within the window.
    let mut present = 0u32;
    let _ = wait_us(
        || {
            present = 0;
            for n in each(cold) {
                if det(n) != SSTS_DET_OFF {
                    present |= 1 << n;
                }
            }
            present == cold
        },
        PRESENCE_US,
    );
    let present = each(cold).filter(|&n| det(n) != SSTS_DET_OFF).fold(0u32, |m, n| m | (1 << n));
    for n in each(present) {
        let base = 0x100 + n * 0x80;
        let ready = wait_us(|| det(n) == SSTS_DET_READY, LINK_US).and_then(|()| {
            wait_us(
                || (regs.read32(base + P_OFF_TFD) as u8) & (TFD_BSY | TFD_DRQ) == 0,
                READY_US,
            )
        });
        if ready.is_some() {
            up |= 1 << n;
        }
    }
    up
}

/// Wait for `f`, bounded by `us` microseconds of the kernel clock. The
/// host build (tools/ahci-host) has no clock and its simulated controller
/// answers within a few reads, so there the bound is a read count.
#[cfg(target_os = "none")]
fn wait_us(f: impl FnMut() -> bool, us: u64) -> Option<()> {
    let mut f = f;
    let end = crate::timer::deadline_us(us);
    loop {
        if f() {
            return Some(());
        }
        if crate::timer::now() >= end {
            return f().then_some(());
        }
        core::hint::spin_loop();
    }
}

#[cfg(not(target_os = "none"))]
fn wait_us(f: impl FnMut() -> bool, us: u64) -> Option<()> {
    let mut f = f;
    (0..us.min(u64::from(WAIT_LONG))).any(|_| f()).then_some(())
}

/// The kernel clock in microseconds, for the deadline `progress` compares.
/// The host build (tools/ahci-host) has no clock and its simulated controller
/// answers on the next read, so there the clock is always zero and no command
/// can be late: a deadline is a comparison, never a wait, on either build.
#[cfg(target_os = "none")]
fn clock_us() -> u64 {
    crate::timer::ticks_to_us(crate::timer::now())
}

#[cfg(not(target_os = "none"))]
fn clock_us() -> u64 {
    0
}

/// Hold a COMRESET for `us` microseconds; nothing to hold in the host sim.
#[cfg(target_os = "none")]
fn hold_us(us: u64) {
    crate::timer::delay_us(us);
}

#[cfg(not(target_os = "none"))]
fn hold_us(_us: u64) {}

/// Start a port whose link is up: descriptors, command engine, and the
/// IDENTIFY DEVICE probe that decides whether the port is worth keeping.
fn start<R: Regs>(
    regs: &R,
    p: PendingPort,
    ncs: usize,
    sncq: bool,
    dma: &impl Dma,
) -> Option<Port> {
    let PendingPort { base, s64a } = p;
    // 12 KiB: 32-byte headers x32 (4 KiB) + 256-byte tables x32 (8 KiB).
    let (lv, lp) = dma.alloc_pages(3)?;
    let (fv, fp) = dma.alloc_pages(2)?; // 8 KiB: FIS structure + task-file data
    let (dv, dp) = dma.alloc_pages(SYNC_PAGES)?; // synchronous bounce buffer

    // Stop the engine before touching the descriptors, and wait for
    // it to report idle (CR, bit 15; FR, bit 14, follows ST and FRE
    // as read-only state).  The ST=0 transition aborts every in-flight
    // command and clears SACT and CI; those registers are
    // set-to-activate, so they cannot be cleared with a plain write.
    regs.write32(base + P_OFF_CMD, 0);
    wait_for(|| (regs.read32(base + P_OFF_CMD) & (CMD_CR | 1 << 14)) == 0, WAIT_SHORT)?;
    // Program the descriptors: the command list and the 256-byte
    // received-FIS structure (256-byte aligned at the first page).
    // FRE is bit 4 in every published revision.  The upper-32
    // registers are read-only (treated as zero) unless the HBA
    // reports 64-bit addressing, so they are only programmed then.
    regs.write32(base + P_OFF_CLB, lp as u32);
    regs.write32(base + P_OFF_FB, fp as u32);
    if s64a {
        regs.write32(base + P_OFF_CLBU, (lp >> 32) as u32);
        regs.write32(base + P_OFF_FBU, (fp >> 32) as u32);
    }
    regs.write32(base + P_OFF_CMD, CMD_FRE);
    // Clear the error and interrupt status; both are write-1-to-clear.
    regs.write32(base + P_OFF_SERR, 0xff);
    regs.write32(base + P_OFF_IS, 0xffff_ffff);
    // The task file must be idle before the engine is started.
    wait_for(
        || {
            let t = (regs.read32(base + P_OFF_TFD) & 0xff) as u8;
            t & (TFD_BSY | TFD_DRQ) == 0
        },
        WAIT_SHORT,
    )?;
    // AHCI 5.3.4/5.3.5: ST rides in the same write with FRE still set;
    // PxCMD is a plain register, so a bare ST write would clear FRE and
    // the HBA would never receive the Set Device Bits FIS that clears
    // PxSACT for an NCQ command.
    regs.write32(base + P_OFF_CMD, CMD_ST | CMD_FRE);
    // Interrupts for everything that completes or fails a command.
    regs.write32(base + P_OFF_IE, IE_PORT);

    // IDENTIFY DEVICE via a task-file command on slot 0; the HBA
    // DMAs the 512-byte result into the data buffer's first block.
    let ident = match identify(regs, base, dma, s64a, (dv, dp)) {
        Some(i) => i,
        None => {
            free_all(dma, (lv, lp), (fv, fp), (dv, dp));
            return None;
        }
    };
    let ncq = sncq && ident.ncq;
    let port = Port {
        base,
        ident: Some(ident),
        s64a,
        n_slots: if ncq {
            ncs.min((ident.ncq_depth as usize).max(1)).min(MAX_SLOTS)
        } else {
            1
        },
        slots: [Slot::EMPTY; MAX_SLOTS],
        in_flight: 0,
        list: Buf { virt: lv, phys: lp, len: 12288 },
        fis: Buf { virt: fv, phys: fp, len: 12288 },
        data: Buf { virt: dv, phys: dp, len: SYNC_PAGES * 4096 },
    };
    Some(port)
}

fn free_all(dma: &impl Dma, a: (u64, u64), b: (u64, u64), c: (u64, u64)) {
    dma.free(a.0, 12288);
    dma.free(b.0, 8192);
    dma.free(c.0, SYNC_PAGES * 4096);
}

/// Bounded spin for the boot path.  `f` returns true when done.
fn wait_for(f: impl Fn() -> bool, budget: u32) -> Option<()> {
    let mut i = 0;
    while i < budget {
        if f() {
            return Some(());
        }
        i += 1;
    }
    None
}

/// Run IDENTIFY DEVICE (task-file command, slot 0) and decode the
/// 512-byte result.  IDENTIFY is a PIO command, so the HBA moves the
/// device's PIO data-in FISes into system memory through the command
/// table's PRDT (AHCI 5.5.3.3): one entry pointing at the 512-byte
/// buffer, 511 as the byte count.
fn identify(
    regs: &impl Regs,
    base: u32,
    dma: &impl Dma,
    s64a: bool,
    data: (u64, u64),
) -> Option<Identify> {
    let clb = (regs.read32(base + P_OFF_CLBU) as u64) << 32 | regs.read32(base + P_OFF_CLB) as u64;
    let tbl = clb.wrapping_add(0x400); // table 0
    // Register (H2D) FIS: C set, the command in its field, no LBA,
    // feature and count zero.
    let mut t = [0u8; 256];
    t[TBL_CFIS] = FIS_TYPE_CMD;
    t[TBL_CFIS + 1] = FIS_C;
    t[TBL_CFIS + 2] = CMD_IDENTIFY;
    // The PRDT: the 512-byte result lands in the data buffer.
    let (dva, dvu) = ((data.1 & 0xffff_ffff) as u32, (data.1 >> 32) as u32);
    t[TBL_PRDT..TBL_PRDT + 4].copy_from_slice(&dva.to_le_bytes());
    if s64a {
        t[TBL_PRDT + 4..TBL_PRDT + 8].copy_from_slice(&dvu.to_le_bytes());
    }
    // DBC lives in the entry's third dword (22 bits, 0-based).
    t[TBL_PRDT + 12..TBL_PRDT + 16].copy_from_slice(&511u32.to_le_bytes());
    dma.wmem(tbl, &t);
    // The slot 0 header: one PRDT entry, W clear (the data comes
    // from the device), the 16-byte CFIS.
    let mut h = [0u8; 32];
    let dw0 = (1 << H_PRDTL_SH) | H_CFL;
    h[0..4].copy_from_slice(&dw0.to_le_bytes());
    h[4..8].copy_from_slice(&512u32.to_le_bytes());
    h[8..12].copy_from_slice(&((tbl & 0xffff_ffff) as u32).to_le_bytes());
    if s64a {
        h[12..16].copy_from_slice(&((tbl >> 32) as u32).to_le_bytes());
    }
    dma.wmem(clb, &h);
    dma.clean(clb, 160);
    dma.clean(tbl, 256);
    regs.write32(base + P_OFF_CI, 1);
    wait_for(|| (regs.read32(base + P_OFF_CI) & 1) == 0, WAIT_LONG)?;
    let mut out = [0u8; 512];
    dma.rmem(data.0, &mut out);
    let w = |i: usize| -> u16 { u16::from_le_bytes([out[2 * i], out[2 * i + 1]]) };
    let lba48 = w(83) & 0x400 != 0;
    let sectors = if lba48 {
        u64::from_le_bytes([
            out[200], out[201], out[202], out[203], out[204], out[205], out[206], out[207],
        ])
    } else {
        u32::from_le_bytes([out[2], out[3], out[4], out[5]]) as u64
    };
    if sectors == 0 || sectors == u64::MAX {
        return None;
    }
    // Word 106 bit 12: the logical sector size is the 23-bit value
    // of words 117-118, in 2-byte words (at least 256 words);
    // with bit 12 clear the size is 512 bytes.
    let ss = if w(106) & 0x1000 != 0 {
        let v = (((w(118) as u32) & 0x7) << 16) | (w(117) as u32);
        (v * 2).max(512) as u16
    } else {
        512
    };
    // Words 27-46: the model number, an ASCII string stored with the
    // bytes of each 16-bit word swapped; de-swapped here.
    let mut model = [0u8; 40];
    for i in 0..20 {
        let m = w(27 + i);
        model[2 * i] = (m >> 8) as u8;
        model[2 * i + 1] = (m & 0xff) as u8;
    }
    // Word 75 bits 4:0: (maximum queue depth - 1); word 76 bit 8:
    // Native Command Queuing support.
    Some(Identify {
        sectors,
        sector_size: ss,
        lba48,
        ncq: w(76) & 0x100 != 0,
        ncq_depth: ((w(75) & 0x1f) + 1) as u8,
        model,
    })
}

// 28-bit LBA opcodes, used only on devices without 48-bit LBA.
const CMD_READ_DMA: u8 = 0x24;
const CMD_WRITE_DMA: u8 = 0x34;

impl Port {
    fn r32(&self, regs: &impl Regs, off: u32) -> u32 {
        regs.read32(self.base + off)
    }

    fn w32(&self, regs: &impl Regs, off: u32, v: u32) {
        regs.write32(self.base + off, v)
    }

    fn tbl_virt(&self, i: usize) -> u64 {
        self.list.virt + 0x400 + (i as u64) * 256
    }

    fn tbl_phys(&self, i: usize) -> u64 {
        self.list.phys + 0x400 + (i as u64) * 256
    }

    fn hdr_virt(&self, i: usize) -> u64 {
        self.list.virt + (i as u64) * 32
    }

    fn hdr_phys(&self, i: usize) -> u64 {
        self.list.phys + (i as u64) * 32
    }

    /// Build the command table and header for slot `i` and issue the
    /// command (SACT then CI for NCQ, CI only for 16-bit).  `features`
    /// and `count` are the raw Register (H2D) FIS fields; the caller
    /// picks them per command class.  Public so the host tests can
    /// check the byte-exact command encoding.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &self,
        regs: &impl Regs,
        dma: &impl Dma,
        i: usize,
        opcode: u8,
        c48: bool,
        w: bool,
        ncq: bool,
        lba: u64,
        features: u32,
        count: u32,
        prdt: &[(u64, u32)],
    ) {
        let tbl = self.tbl_phys(i);
        let mut t = [0u8; 256];
        let l = lba.to_le_bytes();
        t[TBL_CFIS] = FIS_TYPE_CMD;
        t[TBL_CFIS + 1] = FIS_C;
        t[TBL_CFIS + 2] = opcode;
        t[TBL_CFIS + 3] = (features & 0xff) as u8;
        // LBA 23:0 in bytes 4-6, in both command forms.
        t[TBL_CFIS + 4] = l[0];
        t[TBL_CFIS + 5] = l[1];
        t[TBL_CFIS + 6] = l[2];
        if c48 {
            // LBA 47:24 in bytes 8-10; the device byte marks the
            // 48-bit form.
            t[TBL_CFIS + 8] = l[3];
            t[TBL_CFIS + 9] = l[4];
            t[TBL_CFIS + 10] = l[5];
            t[TBL_CFIS + 7] = FIS_DEV_LBA;
        } else {
            // 28-bit: LBA 27:24 in the device bits 3:0.
            t[TBL_CFIS + 7] = FIS_DEV_LBA | (l[3] & 0x0f);
        }
        t[TBL_CFIS + 11] = ((features >> 8) & 0xff) as u8;
        t[TBL_CFIS + 12] = (count & 0xff) as u8;
        t[TBL_CFIS + 13] = ((count >> 8) & 0xff) as u8;
        let mut total: u32 = 0;
        for (k, &(a, dbc)) in prdt.iter().enumerate() {
            // Entry: DBA, DBAU, reserved, DBC (22 bits, 0-based,
            // 4 MiB max, in the third dword).  DBAU is read-only
            // unless the HBA reports 64-bit addressing.
            let e = TBL_PRDT + k * 16;
            t[e..e + 4].copy_from_slice(&((a & 0xffff_ffff) as u32).to_le_bytes());
            if self.s64a {
                t[e + 4..e + 8].copy_from_slice(&((a >> 32) as u32).to_le_bytes());
            }
            t[e + 12..e + 16].copy_from_slice(&(dbc & 0x003f_ffff).to_le_bytes());
            total += dbc + 1;
        }
        dma.wmem(self.tbl_virt(i), &t);
        let mut h = [0u8; 32];
        // A command with no data still has the full 20-byte Register FIS in
        // its table (AHCI 1.3.1 4.2.1: CFL is the FIS length, not the data
        // length), so every slot here says five dwords.
        let mut dw0 = ((prdt.len() as u32) << H_PRDTL_SH) | H_CFL;
        if w {
            dw0 |= H_W;
        }
        h[0..4].copy_from_slice(&dw0.to_le_bytes());
        h[4..8].copy_from_slice(&total.to_le_bytes());
        h[8..12].copy_from_slice(&((tbl & 0xffff_ffff) as u32).to_le_bytes());
        if self.s64a {
            h[12..16].copy_from_slice(&((tbl >> 32) as u32).to_le_bytes());
        }
        dma.wmem(self.hdr_virt(i), &h);
        dma.clean(self.hdr_phys(i), 32);
        dma.clean(tbl, 256);
        if ncq {
            // Set Device Bits before the command becomes visible, per
            // AHCI 5.5.1 step 4.  SACT is RW1, so a single-bit write
            // never disturbs other tags.
            self.w32(regs, P_OFF_SACT, 1 << i);
        }
        self.w32(regs, P_OFF_CI, 1 << i);
    }
}

impl Port {
    /// One bounded synchronous data command (read or write) moving
    /// `n` device sectors (512 B each) through the 4 KiB data buffer.
    /// Boot path only; spins on a hardware register with a deadline.
    #[allow(clippy::too_many_arguments)]
    fn sync_data(
        &mut self,
        regs: &impl Regs,
        dma: &impl Dma,
        dev_lba: u64,
        n: u32,
        w: bool,
        src: Option<&[u8]>,
        dst: Option<&mut [u8]>,
    ) -> Result<(), Error> {
        let id = self.ident.as_ref().ok_or(Error::NoDevice)?;
        let c48 = id.lba48;
        let ncq = self.n_slots > 1;
        let bytes = n as usize * 512;
        if w {
            // The copy goes through the DMA interface: on the host
            // simulator it lands in the arena, on the kernel it is a
            // plain memcpy of system memory.
            if let Some(s) = src {
                dma.wmem(self.data.virt, s);
            }
            dma.clean(self.data.phys, bytes);
        }
        // NCQ: sector count in features (16-bit, 0 means 65536), tag in
        // count bits 7:3.  48-bit: 24-bit count, no features.  28-bit:
        // 8-bit count, no features.
        // The tag travels in the CFIS device byte and in count bits 7:3,
        // and the HBA only starts the command when SACT has that bit set
        // (AHCI 5.5.1).  A synchronous command takes the lowest free tag;
        // with nothing queued that is tag 0, the slot the header and the
        // data buffer belong to.
        let tag = self.slots[..self.n_slots].iter().position(|s| !s.in_flight).unwrap_or(0) as u32;
        let (opcode, features, count) = if ncq {
            (
                if w { CMD_FPDMA_WRITE } else { CMD_FPDMA_READ },
                if n == 65536 { 0 } else { n },
                tag << 3,
            )
        } else if c48 {
            (
                if w { CMD_WRITE_DMA_EXT } else { CMD_READ_DMA_EXT },
                0,
                if n == 65536 { 0 } else { n },
            )
        } else {
            (
                if w { CMD_WRITE_DMA } else { CMD_READ_DMA },
                0,
                n,
            )
        };
        // The PRDT: one entry for the data, or none for a command that
        // carries no data at all (a single 512-byte sector needs none when
        // the count is zero, which never happens here).
        let prdt: [(u64, u32); 1] = [(self.data.phys, bytes.saturating_sub(1) as u32)];
        let entries = if bytes == 0 { 0 } else { 1 };
        self.build(
            regs,
            dma,
            tag as usize,
            opcode,
            // FPDMA QUEUED commands always carry the 48-bit LBA form.
            c48 || ncq,
            w,
            ncq,
            dev_lba,
            features,
            count,
            &prdt[..entries],
        );
        let bit = 1u32 << tag;
        if ncq {
            wait_for(|| (self.r32(regs, P_OFF_SACT) & bit) == 0, WAIT_LONG)
                .ok_or(Error::Timeout)?;
        } else {
            wait_for(|| (self.r32(regs, P_OFF_CI) & bit) == 0, WAIT_LONG)
                .ok_or(Error::Timeout)?;
        }
        let tfd = (self.r32(regs, P_OFF_TFD) & 0xff) as u8;
        if tfd & TFD_ERR != 0 {
            return Err(Error::Io);
        }
        if !w {
            dma.invalidate(self.data.phys, bytes);
        }
        if let Some(d) = dst {
            dma.rmem(self.data.virt, d);
        }
        Ok(())
    }

    /// Synchronous read of `buf.len()` bytes at logical block `lba`.
    /// Boot path only; bounded spin. `buf` is a multiple of the device's
    /// logical sector size, which is 512 bytes on every SATA disk here and
    /// 1024 or 4096 on the few that report a bigger one: the sector count
    /// is counted in device sectors, and the data moves in 512-byte units.
    pub fn read(
        &mut self,
        regs: &impl Regs,
        dma: &impl Dma,
        lba: u64,
        buf: &mut [u8],
    ) -> Result<(), Error> {
        let id = *self.ident.as_ref().ok_or(Error::NoDevice)?;
        let ss = id.sector_size.max(512) as usize;
        let cap = self.data.len.min(MAX_SYNC_BYTES);
        let per = (cap / ss).max(1);
        let mut dev_lba = lba * (ss / 512) as u64;
        let mut off = 0;
        while off < buf.len() {
            let take = (buf.len() - off).min(per * ss);
            let n = (take / ss).max(1) as u32;
            let bytes = take.min(n as usize * ss);
            self.sync_data(regs, dma, dev_lba, n, false, None, Some(&mut buf[off..off + bytes]))?;
            off += bytes;
            dev_lba += n as u64;
        }
        Ok(())
    }

    /// Synchronous write of `buf` at logical block `lba`.  Boot path
    /// only; bounded spin.
    pub fn write(
        &mut self,
        regs: &impl Regs,
        dma: &impl Dma,
        lba: u64,
        buf: &[u8],
    ) -> Result<(), Error> {
        let id = *self.ident.as_ref().ok_or(Error::NoDevice)?;
        let ss = id.sector_size.max(512) as usize;
        let cap = self.data.len.min(MAX_SYNC_BYTES);
        let per = (cap / ss).max(1);
        let mut dev_lba = lba * (ss / 512) as u64;
        let mut off = 0;
        while off < buf.len() {
            let take = (buf.len() - off).min(per * ss);
            let n = (take / ss).max(1) as u32;
            let bytes = take.min(n as usize * ss);
            self.sync_data(regs, dma, dev_lba, n, true, Some(&buf[off..off + bytes]), None)?;
            off += bytes;
            dev_lba += n as u64;
        }
        Ok(())
    }

    /// Synchronous FLUSH CACHE (no data).  Boot path only.
    pub fn flush(&mut self, regs: &impl Regs, dma: &impl Dma) -> Result<(), Error> {
        // FLUSH CACHE for 28-bit devices, FLUSH CACHE EXT for 48-bit ones
        // (ATA8-ACS): both a non-data command, so a plain Register (H2D)
        // FIS with no count and no LBA, the device byte 0.
        let c48 = self.ident.as_ref().is_some_and(|i| i.lba48);
        self.build(regs, dma, 0, if c48 { CMD_FLUSH_EXT } else { CMD_FLUSH }, false, false, false, 0, 0, 0, &[]);
        wait_for(|| (self.r32(regs, P_OFF_CI) & 1) == 0, WAIT_LONG)
            .ok_or(Error::Timeout)?;
        let tfd = (self.r32(regs, P_OFF_TFD) & 0xff) as u8;
        if tfd & TFD_ERR != 0 {
            return Err(Error::Io);
        }
        Ok(())
    }

    pub fn identify(&self) -> Option<&Identify> {
        self.ident.as_ref()
    }

    pub fn ncq(&self) -> bool {
        self.n_slots > 1
    }

    /// Free slots for `queue` (NCQ only).
    pub fn room(&self) -> usize {
        self.n_slots - self.in_flight
    }

    /// In-flight async commands.
    pub fn depth(&self) -> usize {
        self.in_flight
    }

    /// How many in-flight slots the HBA has finished, seen from the
    /// registers alone: an NCQ slot whose PxSACT bit cleared, a 16-bit
    /// slot whose PxCI bit cleared. Nothing is consumed here; the
    /// waking core's `progress` is the one path that completes slots.
    fn count_done(&self, regs: &impl Regs) -> usize {
        if self.in_flight == 0 {
            return 0;
        }
        let sact = self.r32(regs, P_OFF_SACT);
        let ci = self.r32(regs, P_OFF_CI);
        self.slots[..self.n_slots]
            .iter()
            .enumerate()
            .filter(|&(i, s)| s.in_flight && (if s.ncq { sact } else { ci }) & (1 << i) == 0)
            .count()
    }
}

impl Port {
    /// Queue one async request (NCQ only; `false` when the device has
    /// no NCQ or the slot pool is full, in which case the caller falls
    /// back to the synchronous path).  `runs` are (lba, n_blocks,
    /// virtual address) tuples, contiguous or merged into one.
    pub fn queue(
        &mut self,
        regs: &impl Regs,
        dma: &impl Dma,
        req: u64,
        runs: &[(u64, u64, u64)],
        write: bool,
    ) -> bool {
        let id = match self.ident.as_ref() {
            Some(i) if self.n_slots > 1 => i,
            _ => return false,
        };
        if runs.is_empty() || self.in_flight >= self.n_slots {
            return false;
        }
        // A queued command may not go out while a command without a tag, the
        // cache flush, is still with the device (AHCI 5.5.1).
        if self.slots[..self.n_slots].iter().any(|s| s.in_flight && !s.ncq) {
            return false;
        }
        // Merge runs: they must form one contiguous LBA range.
        let lba = runs[0].0;
        let mut mut_end = lba + runs[0].1;
        let mut total: u64 = runs[0].1;
        for &(rl, rn, _) in &runs[1..] {
            if rl != mut_end {
                return false;
            }
            mut_end += rn;
            total += rn;
        }
        let mult = (id.sector_size / 512).max(1) as u64;
        let sectors = total * mult;
        if sectors == 0 || sectors > 65536 {
            return false;
        }
        let Some(i) = self.slots[..self.n_slots].iter().position(|s| !s.in_flight) else {
            return false;
        };
        // The tag lives in the CFIS byte the header calls the device
        // register, so it is a slot number, not a constant 0: a queued
        // command carries its slot in count bits 7:3 and the HBA only
        // runs it when SACT has that tag set.  With the tag left at 0
        // the device sees tag 0, SACT bit 0 never clears, and a tag-1
        // command waits for ever.
        let tag = i as u32;
        let count = tag << 3;
        // Build the PRDT: at most 8 entries, each below 4 MiB and
        // sector-aligned, into the caller's pinned buffer.
        let mut prdt: [(u64, u32); TBL_PRDT_MAX] = [(0, 0); TBL_PRDT_MAX];
        let mut n_prdt: u32 = 0;
        for &(_, rn, rv) in runs {
            let mut left = rn * mult * 512;
            let mut v = rv;
            while left > 0 {
                if n_prdt as usize == TBL_PRDT_MAX {
                    return false;
                }
                let chunk = left.min(PRDT_MAX_RAW as u64) / 512 * 512;
                let phys = match dma.map(v) {
                    Some(p) => p,
                    None => return false,
                };
                prdt[n_prdt as usize] = (phys, (chunk - 1) as u32);
                n_prdt += 1;
                v += chunk;
                left -= chunk;
            }
        }
        let features = if sectors == 65536 { 0 } else { sectors as u32 };
        let opcode = if write { CMD_FPDMA_WRITE } else { CMD_FPDMA_READ };
        // FPDMA QUEUED always uses the 48-bit command form.
        self.build(regs, dma, i, opcode, true, write, true, lba * mult, features, count, &prdt[..n_prdt as usize]);
        self.slots[i] = Slot {
            req,
            sectors: sectors as u32,
            write,
            ncq: true,
            in_flight: true,
            began: clock_us(),
            // A data request is the caller's to time out: the install engine
            // watches its own slots and says when one stopped answering.
            deadline: 0,
            prdt,
            n_prdt,
        };
        self.in_flight += 1;
        true
    }

    /// Queue a FLUSH CACHE (EXT) with no data into a free slot and come back.
    /// A flush carries no blocks, so it is one of the 16-bit commands: SATA
    /// has no queued flush, and a non-queued command may not be issued while
    /// the device still holds NCQ tags (AHCI 5.5.1). Nothing here waits, and
    /// the answer says what to do next rather than what happened: `Busy` -
    /// tags live, or no slot free - is the sign to ask again on a later pass,
    /// and `Unsupported` is a device with no cache to push out. The answer,
    /// when the disk has written back what it holds, arrives through
    /// [`Port::progress`] like any other request's, and cannot arrive later
    /// than `FLUSH_DEADLINE_US`: a device that stops answering is reported,
    /// not left holding a slot for ever.
    pub fn queue_flush(&mut self, regs: &impl Regs, dma: &impl Dma, req: u64) -> block::Flush {
        if self.ident.is_none() || self.in_flight != 0 || self.r32(regs, P_OFF_SACT) != 0 {
            return block::Flush::Busy;
        }
        let i = match self.slots[..self.n_slots].iter().position(|s| !s.in_flight) {
            Some(i) => i,
            None => return block::Flush::Busy,
        };
        // The same command the boot-path `flush` issues, in a slot of its own.
        let c48 = self.ident.as_ref().is_some_and(|i| i.lba48);
        self.build(regs, dma, i, if c48 { CMD_FLUSH_EXT } else { CMD_FLUSH }, c48, false, false, 0, 0, 0, &[]);
        self.slots[i] = Slot {
            req,
            sectors: 0,
            write: true,
            ncq: false,
            in_flight: true,
            began: clock_us(),
            deadline: FLUSH_DEADLINE_US,
            prdt: [(0, 0); TBL_PRDT_MAX],
            n_prdt: 0,
        };
        self.in_flight += 1;
        block::Flush::Queued(req)
    }

    /// Complete whatever the HBA has finished since the last call.
    /// Never blocks: it is driven by the interrupt (or an explicit
    /// nudge) and reports each finished request exactly once through
    /// `done(req, ok)`.
    pub fn progress(&mut self, regs: &impl Regs, dma: &impl Dma, done: &mut dyn FnMut(u64, bool)) {
        if self.in_flight == 0 {
            return;
        }
        let is = self.r32(regs, P_OFF_IS);
        self.w32(regs, P_OFF_IS, is); // clear (RWC)
        let sact = self.r32(regs, P_OFF_SACT);
        let ci = self.r32(regs, P_OFF_CI);
        let tfd_err = (self.r32(regs, P_OFF_TFD) as u8 & TFD_ERR) != 0;
        let fatal = is & IS_FATAL != 0 || tfd_err;
        // The clock, read once, for the slots that carry a deadline. A late
        // command is completed here as a failure: this is a lap the run loop
        // was making anyway, so the deadline costs a subtraction and no core
        // waits on it, and a disk that has stopped answering gives its slot
        // back instead of holding it for ever.
        let now = clock_us();
        let mut any_failed = false;
        for i in 0..self.n_slots {
            let slot = &mut self.slots[i];
            if !slot.in_flight {
                continue;
            }
            let late = slot.deadline != 0 && now.saturating_sub(slot.began) > slot.deadline;
            let comp = if slot.ncq {
                (sact & (1 << i)) == 0
            } else {
                (ci & (1 << i)) == 0
            } || late;
            let ok = comp && !fatal && !late;
            if comp || fatal {
                if !ok {
                    any_failed = true;
                }
                if comp && !slot.write {
                    for &(phys, dbc) in &slot.prdt[..slot.n_prdt as usize] {
                        dma.invalidate(phys, (dbc + 1) as usize);
                    }
                }
                done(slot.req, ok);
                slot.in_flight = false;
                self.in_flight -= 1;
            }
        }
        if any_failed {
            self.recover(regs);
        }
    }

    /// AHCI 6.2.2 error recovery: stop the command engine, clear
    /// status, re-reset the link if the device is wedged, restart.
    /// Boot-quality path: bounded spins only.
    fn recover(&mut self, regs: &impl Regs) {
        self.w32(regs, P_OFF_CMD, 0); // ST=0 (also clears the register)
        // Engine idle: wait for the CR running bit (bit 15).
        let _ = wait_for(|| (self.r32(regs, P_OFF_CMD) & CMD_CR) == 0, WAIT_SHORT);
        self.w32(regs, P_OFF_SERR, 0xff);
        self.w32(regs, P_OFF_IS, 0xffff_ffff);
        let tfd = (self.r32(regs, P_OFF_TFD) & 0xff) as u8;
        if tfd & (TFD_BSY | TFD_DRQ | TFD_ERR) != 0 {
            // The device still holds a task-file state; only a
            // COMRESET puts it back in idle (software cannot write
            // TFD).
            // AHCI 10.4.2: DET=1 held at least 1 ms, then released with
            // DET=0 (SCTL.DET 2 is reserved, not a release).
            self.w32(regs, P_OFF_SCTL, SSTS_DET_RST);
            hold_us(COMRESET_HOLD_US);
            self.w32(regs, P_OFF_SCTL, 0);
            let _ = wait_us(|| (self.r32(regs, P_OFF_SSTS) & 3) == SSTS_DET_READY, LINK_US);
            let _ = wait_us(
                || (self.r32(regs, P_OFF_TFD) as u8) & (TFD_BSY | TFD_DRQ) == 0,
                READY_US,
            );
        }
        // If the device still holds BSY, the Command List Override
        // bit (bit 3 in every published revision) must ride in the
        // same write as ST; FRE stays set either way (see `start`).
        let cmd = if (self.r32(regs, P_OFF_TFD) as u8) & TFD_BSY != 0 {
            CMD_ST | CMD_CLO | CMD_FRE
        } else {
            CMD_ST | CMD_FRE
        };
        self.w32(regs, P_OFF_CMD, cmd);
    }
}

#[cfg(target_os = "none")]
use alloc::sync::Arc;

/// A shared DMA view: the block layer hands each port device its own clone of
/// the controller's allocator, and the driver only ever needs `&Dma`. `Dma`
/// asks for `Send`; an `Arc` is only `Send` when the payload is also `Sync`, so
/// the shared form asks for both (the kernel's allocator is a function pointer
/// and a few statics, which are).
#[cfg(target_os = "none")]
impl<D: Dma + Sync + ?Sized> Dma for Arc<D> {
    fn alloc_pages(&self, n: usize) -> Option<(u64, u64)> {
        (**self).alloc_pages(n)
    }

    fn map(&self, virt: u64) -> Option<u64> {
        (**self).map(virt)
    }

    fn rmem(&self, virt: u64, out: &mut [u8]) {
        (**self).rmem(virt, out)
    }

    fn wmem(&self, virt: u64, data: &[u8]) {
        (**self).wmem(virt, data)
    }

    fn free(&self, virt: u64, len: usize) {
        (**self).free(virt, len)
    }

    fn clean(&self, phys: u64, len: usize) {
        (**self).clean(phys, len)
    }

    fn invalidate(&self, phys: u64, len: usize) {
        (**self).invalidate(phys, len)
    }
}

#[cfg(target_os = "none")]
use crate::sync::SpinLock;

/// The controller as a whole, shared between its block devices, its interrupt
/// handler and the polling path. The DMA view sits beside the controller in the
/// same lock, so `Ahci::progress` (which needs the register view, the ports and
/// the allocator at once) can be reached without taking the lock twice.
#[cfg(target_os = "none")]
pub struct Shared<R: Regs, D: Dma> {
    pub ctl: SpinLock<Ahci<R>>,
    pub dma: D,
}

/// A block-layer view of one live port. The controller is shared with the
/// interrupt handler behind a spinlock; the block layer's own ownership guard
/// already serialises the per-device calls.
#[cfg(target_os = "none")]
pub struct PortDev<R: Regs, D: Dma + Sync> {
    ctl: Arc<Shared<R, D>>,
    port: usize,
}

#[cfg(target_os = "none")]
impl<R: Regs, D: Dma + Sync> PortDev<R, D> {
    pub fn new(ctl: Arc<Shared<R, D>>, port: usize) -> Self {
        PortDev { ctl, port }
    }
}

#[cfg(target_os = "none")]
fn err(e: Error) -> block::Error {
    match e {
        Error::NoDevice => block::Error::Gone,
        _ => block::Error::Io,
    }
}

#[cfg(target_os = "none")]
impl<R: Regs, D: Dma + Sync> block::Device for PortDev<R, D> {
    fn block_size(&self) -> usize {
        self.ctl.ctl.lock().identify(self.port).map_or(512, |i| i.sector_size as usize)
    }

    fn blocks(&self) -> u64 {
        self.ctl.ctl.lock().identify(self.port).map_or(0, |i| i.sectors)
    }

    fn read_only(&self) -> bool {
        false
    }

    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), block::Error> {
        let mut a = self.ctl.ctl.lock();
        let (regs, port) = a.port_with_regs(self.port).ok_or(block::Error::Gone)?;
        port.read(regs, &self.ctl.dma, lba, buf).map_err(err)
    }

    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), block::Error> {
        let mut a = self.ctl.ctl.lock();
        let (regs, port) = a.port_with_regs(self.port).ok_or(block::Error::Gone)?;
        port.write(regs, &self.ctl.dma, lba, buf).map_err(err)
    }

    fn flush(&mut self) -> Result<(), block::Error> {
        let mut a = self.ctl.ctl.lock();
        let (regs, port) = a.port_with_regs(self.port).ok_or(block::Error::Gone)?;
        port.flush(regs, &self.ctl.dma).map_err(err)
    }

    fn queue_flush(&mut self, req: u64) -> block::Flush {
        let mut a = self.ctl.ctl.lock();
        match a.port_with_regs(self.port) {
            Some((regs, port)) => port.queue_flush(regs, &self.ctl.dma, req),
            // The port is gone, which the layer above reports as a flush that
            // can never be answered - not as one that was never needed.
            None => block::Flush::Busy,
        }
    }

    fn queues(&self) -> bool {
        self.ctl.ctl.lock().port(self.port).is_some_and(|p| p.ncq())
    }

    fn queue(&mut self, req: u64, runs: &[(u64, u64, usize)], write: bool) -> bool {
        let mut a = self.ctl.ctl.lock();
        let n = runs.len().min(16);
        let runs: [(u64, u64, u64); 16] = {
            let mut r = [(0, 0, 0); 16];
            for i in 0..n {
                r[i] = (runs[i].0, runs[i].1, runs[i].2 as u64);
            }
            r
        };
        // Only the real runs go down: the padding zeros are not part of
        // the request, and the port's contiguity check would refuse them.
        a.port_with_regs(self.port)
            .is_some_and(|(regs, port)| port.queue(regs, &self.ctl.dma, req, &runs[..n], write))
    }

    fn room(&self) -> usize {
        self.ctl.ctl.lock().port(self.port).map_or(0, |p| p.room())
    }

    fn depth(&self) -> usize {
        self.ctl.ctl.lock().port(self.port).map_or(0, |p| p.depth())
    }

    fn progress(&mut self, done: &mut dyn FnMut(u64, bool)) {
        let mut a = self.ctl.ctl.lock();
        if let Some((regs, port)) = a.port_with_regs(self.port) {
            port.progress(regs, &self.ctl.dma, done);
        }
    }
}
