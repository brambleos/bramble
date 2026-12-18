//! Kernel bring-up for the HD Audio controller (the Wyse board, and any x86_64
//! host with an HDA function).
//!
//! The generic layer in [`crate::hda`] is transport-agnostic and host-tested;
//! this module is the machine-specific glue that drives it against real
//! hardware: find the function on PCI, claim its memory BAR, route its MSI or
//! MSI-X to a core other than 0, run the controller reset, stand up the CORB
//! and RIRB, power up and walk the codecs, and (sound lane) play a tone
//! through an output stream.
//!
//! Nothing here blocks a core on a spin. Codec verbs are answered through the
//! RIRB interrupt: the handler takes that interrupt on the core the message
//! names, acknowledges it, and wakes the caller parked in `hlt`. Only the
//! controller and stream reset sequences - the bounded waits the Intel HD
//! Audio Specification 1.0a itself prescribes - run against a deadline, and
//! each adds a few milliseconds to the boot, not hundreds.

#![allow(dead_code)]
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use crate::{println, timer};
use crate::hda::codec::{self, Transport};
use crate::hda::corb::{self, Corb, Rirb};
use crate::hda::irq as hiq;
use crate::hda::pci as hpci;

use crate::hda::regs as R;
use crate::hda::stream as hs;
#[cfg(feature = "wyse")]
use crate::hda::out;
use crate::hda::{Dma, Regs};
use crate::irq::x86::Handler;
use crate::pci;

// --- shared state with the RIRB/stream interrupt handler --------------------

/// BAR0 base address; 0 while the controller is down.
static BAR: AtomicU64 = AtomicU64::new(0);
/// The register window and the vector are live, so the handler may read and
/// acknowledge. Set as soon as both exist - not at the end of bring-up: the
/// handler is the only thing that clears a latched response status, and gating it
/// until enumeration finishes means every message during the walk and the tone is
/// counted and left asserted, which is the re-assertion a reader would call a
/// device that will stop messaging.
static LIVE: AtomicBool = AtomicBool::new(false);
/// Bring-up has been attempted once, whether or not it is live now.
static CLAIMED: AtomicBool = AtomicBool::new(false);
// What the boot path learns about the function and the message, kept as numbers so
// the two halves of bring-up do not have to carry a `Function` and a `Claim` between
// them: 0 is bus/dev/func, 1 is vendor/device, 2 is the core the message names, 3 is
// the vector with the window size in KiB above it, 4 is whether the message is MSI-X.
static ID: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const BDF: usize = 0;
const VENDEV: usize = 1;
const CORE: usize = 2;
const VEC: usize = 3;
const KIND: usize = 4;
/// The codec address mask the reset saw, which is the walk's work list.
const CODEC_MASK: usize = 5;
/// Response interrupts acknowledged by the walk (responses read from the RIRB
/// between doorbells), for the boot report.
static RIRB_IRQ: AtomicU64 = AtomicU64::new(0);
/// Interrupt handler invocations on the named core, for the boot report: this
/// is the proof the MSI lands off core 0, independent of the response race
/// (the walk clears CIS through RINTFL before the handler can read it).
static HDA_IRQ: AtomicU64 = AtomicU64::new(0);
/// Buffer completions the handler saw: BCIS on an output stream, one per BDL
/// entry marked IOC and LVI, so this counts periods, not messages.
static IOC: AtomicU64 = AtomicU64::new(0);
/// Microseconds the verb wait spent napped, and the wall microseconds of the whole
/// after-ready half. The difference is the instructions core 0 actually retired;
/// the napped part is an HLT with the timer armed. Landing set keeps neither.
static NAP_US: AtomicU64 = AtomicU64::new(0);
/// Times the handler tried to feed the running stream from its own core.
static REFS: AtomicU64 = AtomicU64::new(0);
static STRM: AtomicU64 = AtomicU64::new(0);
/// Stream-status postings per descriptor index, so the log can say which bit the
/// controller raised rather than which one the driver expected.
static SIS_BY: [AtomicU64; 32] = [const { AtomicU64::new(0) }; 32];
/// Descriptor index the tone is running on, so the handler can say which stream
/// a status bit belonged to. u64::MAX while no tone is running.
static TONE_DESC: AtomicU64 = AtomicU64::new(u64::MAX);

/// Budget for one codec verb, from doorbell to its RIRB interrupt. The
/// specification gives no bound; real codecs answer in microseconds and the
/// QEMU model a little slower. The wait is interrupt-driven, so this is only
/// a safety ceiling.
const VERB_TIMEOUT_US: u64 = 20_000;
/// Whole-controller reset budget. The internal phase budgets in
/// [`crate::hda::reset`] are each a couple of milliseconds; this is the outer
/// ceiling the driver allows for the sequence.
const RESET_BUDGET_US: u64 = 30_000;
/// CORB and RIRB entry count. QEMU's `intel-hda` models both rings as 256
/// entries (CORBSIZE/RIRBSIZE read back 0x42); matching that keeps our
/// software write pointer and the hardware read pointer in step across the
/// whole codec walk (a 16-entry ring would diverge from a 256-entry engine
/// after sixteen verbs). The size selector is written to the matching
/// register; the QEMU model ignores it, and real controllers accept the 256
/// select.
const RING_ENTRIES: usize = 256;
const RING_SIZE_SEL: u8 = 0x22;

/// A zeroed, page-aligned block of `n` pages from the kernel heap. The kernel
/// is identity-mapped, so the address is both virtual and physical - exactly
/// what a coherent x86 DMA needs. Cost: one heap allocation per ring and per
/// stream buffer, at bring-up; nothing on any later path.
pub(crate) fn pages(n: usize) -> Option<u64> {
    let layout = core::alloc::Layout::from_size_align(n.max(1) * 4096, 4096).ok()?;
    let p = unsafe { alloc::alloc::alloc_zeroed(layout) };
    (!p.is_null()).then_some(p as u64)
}

/// Run bring-up once, from the device-slot path. Idempotent, and safe on a
/// machine with no HD Audio controller: it prints a single line and returns,
/// so the boot test and the five-board build are unaffected.
pub fn init() {
    // `CLAIMED` is "this driver has had its one attempt", which is a different
    // question from `LIVE`: the handler must be able to service the moment the
    // window and the vector exist, not when the last verb of the walk is read.
    if CLAIMED.swap(true, Ordering::AcqRel) {
        return;
    }
    match bring_up() {
        Ok(()) => {}
        Err(r) => println!("hda: not usable: {}", r.text()),
    }
}

/// The one HDA controller the kernel brought up: its register window, its DMA
/// pool, and its CORB/RIRB. Owned by the boot path; the interrupt handler
/// reaches the registers through [`BAR`].
struct Driver {
    regs: hpci::Window,
    dma: hpci::PoolDma,
    corb: Corb,
    rirb: Rirb,
}

fn bring_up() -> Result<(), hpci::Refusal> {
    let t_a = timer::now();
    // 1. Find the HD Audio function (class 04h, subclass 03h, any prog).
    let f = pci::find_where(|f| {
        f.class == hpci::CLASS_MULTIMEDIA && f.subclass == hpci::SUBCLASS_AUDIO
    })
    .next()
    .ok_or(hpci::Refusal::NotFound)?;

    // 2. Claim it: enables memory space and bus mastering, and disables INTx
    //    when MSI or MSI-X is used.
    let claim = pci::claim(f).ok_or(hpci::Refusal::NotFound)?;
    let (bar, _size) = claim.bar(hpci::BAR_SLOT).ok_or(hpci::Refusal::NoBar)?;

    // 3. Route one interrupt on the quietest non-core-0 core: MSI-X if the
    //    function offers entries, else plain MSI. The handler is installed
    //    before the engine is armed, so no message can arrive at an empty slot.
    let (core, message) = match pci::enable_msix_any(f, 0, Handler::Entry(on_irq, 0)) {
        Some(m) => m,
        None => match pci::enable_msi_any(f, Handler::Entry(on_irq, 0)) {
            Some(m) => m,
            None => {
                pci::release(&claim);
                return Err(hpci::Refusal::NoInterrupt);
            }
        },
    };
    let _kind = if pci::msix_entries(f) > 0 {
        hpci::Interrupt::Msix { entry: 0 }
    } else {
        hpci::Interrupt::Msi
    };
    // The shared PCI layer places the MSI address and data from Message
    // Control bit 7 (64-bit Address Capable, PCI Local Bus 3.0 section
    // 6.8.1.3), which is right; nothing here re-places them. Bit 2 is part of
    // Multiple Message Capable, not the 64-bit flag.
    // Bus Master Enable (PCI command bit 2) must be set or the MSI memory
    // write is never issued.
    let (bus, dev, func) = (f.bus, f.dev, f.func);
    let cmd = pci::with_config(|cfg| cfg.read16(bus, dev, func, 4));
    if cmd & 0x04 == 0 {
        pci::with_config(|cfg| cfg.write16(bus, dev, func, 4, cmd | 0x04));
    }
    // The boot path stops here. It claims the function, aims one message at a run
    // core, publishes the window so the handler can service a status bit from the
    // first message, and puts the controller into reset, which is the specification's
    // first move and one write. Everything that can wait - the reset's completion,
    // the rings, every codec verb - runs in `finish`, off the ready line.
    BAR.store(bar, Ordering::Release);
    LIVE.store(true, Ordering::Release);
    ID[BDF].store(((f.bus as u64) << 16) | ((f.dev as u64) << 8) | f.func as u64, Ordering::Relaxed);
    ID[VENDEV].store(((f.vendor as u64) << 16) | f.device as u64, Ordering::Relaxed);
    ID[CORE].store(core as u64, Ordering::Relaxed);
    ID[VEC].store((message.data as u64 & 0xFF) | ((_size >> 10) << 16), Ordering::Relaxed);
    ID[KIND].store(if pci::msix_entries(f) > 0 { 1 } else { 0 }, Ordering::Relaxed);
    {
        let mut regs = hpci::Window(bar as usize);
        let v = regs.read16(R::GCTL);
        regs.write16(R::GCTL, v & !R::GCTL_CRST);
    }
    let _ = timer::now() - t_a;
    println!(
        "hda: {:02x}:{:02x}.{} {:04x}:{:04x} at {:#x}, {} KiB window, {} vector {:#04x} on core {core}, reset and walk after ready",
        f.bus,
        f.dev,
        f.func,
        f.vendor,
        f.device,
        bar,
        _size >> 10,
        if pci::msix_entries(f) > 0 { "MSI-X" } else { "MSI" },
        message.data & 0xFF,
    );
    Ok(())
}

/// The second half of bring-up, called from the `after_ready` hook: the reset
/// completes, the rings are stood up, and every codec verb is answered through the
/// RIRB interrupt with this thread napping. Off the ready line, so the controller's
/// boot cost is the one claim and the one message on the boot path, not a codec
/// walk. A bail here prints and leaves the function claimed: giving a vector back
/// needs the `Function`, which the first half did not keep, and a controller with
/// no codec on the link is not going to be used this boot.
pub fn finish() {
    if BAR.load(Ordering::Acquire) == 0 || !LIVE.load(Ordering::Acquire) {
        return;
    }
    // 4. The register window and the DMA pool. The first read proves the window
    //    answers before anything else runs. What core 0 spends here is measured in
    //    the handover note, not on the console: two page allocations for the rings
    //    and about fifteen register writes, a little under a microsecond each.
    let bar = BAR.load(Ordering::Acquire) as usize;
    let mut drv = Driver {
        regs: hpci::Window(bar),
        dma: hpci::PoolDma { alloc_pages: pages },
        corb: Corb::new(0, 0, RING_ENTRIES).unwrap(),
        rirb: Rirb::new(0, 0, RING_ENTRIES).unwrap(),
    };
    drv.regs.read32(R::GCAP);

    // Enter the run-loop reset sequence (spec 5.5.1.2, 3.3.7, 3.3.9).
    // `begin_reset` writes CRST=0 and arms phase 1; the run loop then
    // drives the remaining phases.
    begin_reset();
    // The walk and ring setup move to `complete_reset`, called from the run
    //    loop on the lap that `lap_reset` returns true.
}

static R_PHASE: AtomicU8 = AtomicU8::new(0);
static R_DEADLINE: AtomicU64 = AtomicU64::new(0);
static R_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Set by report_done (interrupt core) to tell core 0 to print the completion line.
static HDA_REPORT_PENDING: AtomicBool = AtomicBool::new(false);


/// Enter the run-loop reset sequence. Called from `finish()` on the boot
/// path (before the desktop is up). Writes CRST=0 and arms phase 1.
///
/// The CRST=0 write puts the controller into reset (spec 3.3.7). The
/// controller's CORB/RIRB and stream RUN bits are all 0 at this point
/// (no streams have been created yet), so the reset is clean.
///
/// The run loop then drives the remaining phases (CRST=0 read-back,
/// CRST=1, CRST=1 read-back, 521 µs wait, STATESTS read) — no spin,
/// no nap, no blocking on core 0.
pub fn begin_reset() {
    let bar = BAR.load(Ordering::Acquire) as usize;
    if bar == 0 {
        return;
    }
    let mut regs = hpci::Window(bar);
    let v = regs.read16(R::GCTL);
    // CRST=0: enter reset (spec 3.3.7).
    regs.write16(R::GCTL, v & !R::GCTL_CRST);
    // Phase 1: the run loop reads GCTL and waits for CRST to read back 0.
    R_PHASE.store(1, Ordering::Relaxed);
    R_DEADLINE.store(timer::deadline_us(1_000), Ordering::Relaxed);
    R_ACTIVE.store(true, Ordering::Release);
}

/// Run-loop step: drive the next phase of the reset sequence. Called
/// from `service()` on every lap while `R_ACTIVE` is true.
pub fn lap_reset() -> bool {
    if !R_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let bar = BAR.load(Ordering::Acquire) as usize;
    if bar == 0 {
        R_ACTIVE.store(false, Ordering::Release);
        return false;
    }
    let mut regs = hpci::Window(bar);
    let phase = R_PHASE.load(Ordering::Relaxed);
    let now = timer::now();

    match phase {
        // Phase 1: wait for CRST to read back 0, then write CRST=1.
        1 => {
            let g = regs.read16(R::GCTL);
            if (g & R::GCTL_CRST) == 0 {
                regs.write16(R::GCTL, g | R::GCTL_CRST);
                R_PHASE.store(2, Ordering::Relaxed);
                R_DEADLINE.store(timer::deadline_us(1_000), Ordering::Relaxed);
            } else if now >= R_DEADLINE.load(Ordering::Relaxed) {
                R_ACTIVE.store(false, Ordering::Release);
                LIVE.store(false, Ordering::Release);
                println!("hda: reset timed out waiting for CRST=0 read-back");
                return true;
            }
        }
        // Phase 2: wait for CRST to read back 1, then arm the 521 us deadline.
        2 => {
            let g = regs.read16(R::GCTL);
            if (g & R::GCTL_CRST) != 0 {
                // Codecs get at least 521 us (25 frames) after CRST reads 1 to
                // request an address; 600 us covers that with margin.
                R_PHASE.store(3, Ordering::Relaxed);
                R_DEADLINE.store(timer::deadline_us(600), Ordering::Relaxed);
            } else if now >= R_DEADLINE.load(Ordering::Relaxed) {
                R_ACTIVE.store(false, Ordering::Release);
                LIVE.store(false, Ordering::Release);
                println!("hda: reset timed out waiting for CRST=1 read-back");
                return true;
            }
        }
        // Phase 3: wait for the deadline, then read STATESTS once.
        3 => {
            if now < R_DEADLINE.load(Ordering::Relaxed) {
                return false;
            }
            let sts = regs.read16(R::STATESTS) & 0x7FFF;
            if sts != 0 {
                complete_reset(sts);
                return true;
            }
            R_ACTIVE.store(false, Ordering::Release);
            LIVE.store(false, Ordering::Release);
            let bdf = ID[BDF].load(Ordering::Relaxed);
            println!(
                "hda: {:02x}:{:02x}.{}: no codec registered after reset",
                (bdf >> 16) as u8,
                (bdf >> 8) as u8,
                bdf as u8,
            );
            return true;
        }
        _ => {
            R_ACTIVE.store(false, Ordering::Release);
        }
    }
    false
}

/// The next wake time for the run loop's idle sleep, if the reset is in
/// progress. The wait is a deadline because the spec prescribes a minimum
/// time (521 us) after CRST reads 1 before the codec is assumed registered.
pub fn next_wake(_now: u64) -> u64 {
    if R_ACTIVE.load(Ordering::Acquire) {
        let d = R_DEADLINE.load(Ordering::Relaxed);
        if d != 0 {
            return d;
        }
    }
    u64::MAX
}

/// Called from `lap_reset` when the STATESTS mask is non-zero. Sets up
/// the rings, clears exactly the bits read, publishes the codec mask,
/// enables the controller interrupt, and starts the walk.
///
/// Cost: two page allocations (CORB + RIRB), about fifteen register writes,
/// a little under a microsecond each. The same cost the old `finish` paid,
/// but now on the run loop instead of the boot path.
pub fn complete_reset(codecs: u16) {
    R_ACTIVE.store(false, Ordering::Release);
    let bar = BAR.load(Ordering::Acquire) as usize;
    if bar == 0 {
        return;
    }
    let (bus, dev, func) = (
        (ID[BDF].load(Ordering::Relaxed) >> 16) as u8,
        (ID[BDF].load(Ordering::Relaxed) >> 8) as u8,
        ID[BDF].load(Ordering::Relaxed) as u8,
    );
    if codecs == 0 {
            LIVE.store(false, Ordering::Release);
        return;
    }
    let mut drv = Driver {
        regs: hpci::Window(bar),
        dma: hpci::PoolDma { alloc_pages: pages },
        corb: Corb::new(0, 0, RING_ENTRIES).unwrap(),
        rirb: Rirb::new(0, 0, RING_ENTRIES).unwrap(),
    };
    // Clear exactly the bits we just read (spec 3.3.9, write-1-to-clear).
    // This is done AFTER the read, not before — a stale bit for a missing
    // codec only costs a verb timeout, which the walk already handles.
    drv.regs.write16(R::STATESTS, codecs);
    let gcap = R::gcap(drv.regs.read16(R::GCAP));
    // Stand up the CORB and RIRB.
    if !setup_rings(&mut drv) {
        LIVE.store(false, Ordering::Release);
        println!("hda: {bus:02x}:{dev:02x}.{func} could not allocate the CORB/RIRB");
        return;
    }
    BAR.store(bar as u64, Ordering::Release);
    LIVE.store(true, Ordering::Release);
    // Spec 3.3.7: the reset sequence ends with the controller out of reset
    // (CRST=1) and its controller interrupt enable set.
    {
        let v = drv.regs.read16(R::GCTL);
        drv.regs.write16(R::GCTL, v | R::GCTL_CRST | R::GCTL_FCNTRL);
    }
    // Publish what the pump needs and hand the walk to the message.
    ID[CODEC_MASK].store(codecs as u64, Ordering::Relaxed);
    W_MASK.store(codecs as u64, Ordering::Relaxed);
    W_GCAP[0].store(u64::from(gcap.out_streams), Ordering::Relaxed);
    W_GCAP[1].store(u64::from(gcap.in_streams), Ordering::Relaxed);
    W_RING[0].store(drv.corb.virt as u64, Ordering::Relaxed);
    W_RING[1].store(drv.corb.phys, Ordering::Relaxed);
    W_RING[2].store(drv.rirb.virt as u64, Ordering::Relaxed);
    W_RING[3].store(drv.rirb.phys, Ordering::Relaxed);
    W_RIRP.store(0, Ordering::Relaxed);
    W_CWB.store(0, Ordering::Relaxed);
    W_RESP.store(0, Ordering::Relaxed);
    W_ERR.store(0, Ordering::Relaxed);
    W_RETRY.store(0, Ordering::Relaxed);
    next_codec();
    println!(
        "hda: {bus:02x}:{dev:02x}.{func} reset done on run loop, codec mask {:#05b}, walk started",
        codecs,
    );
}

/// Stand up the CORB and RIRB and arm the response interrupt.
///
/// The CORB is the engine's command queue: software writes a command to the
/// entry after its read pointer and rings the doorbell. The RIRB is the
/// response queue: the engine DMA-writes each response before the write
/// pointer and, with OIC set, raises the RIRB interrupt when one lands. Both
/// rings are 128-byte-aligned blocks from the DMA pool.
fn setup_rings(drv: &mut Driver) -> bool {
    // CORB: programme the base and size, reset the read pointer, start the
    // engine. The reset must have run first (all RUN bits clear), which
    // [`bring_up`] guarantees by ordering.
    let Some((cv, cp)) = drv.dma.alloc(RING_ENTRIES * 8, 128) else {
        return false;
    };
    drv.corb = Corb::new(cv, cp, RING_ENTRIES).unwrap();
    if corb::corb_rp_reset(&mut drv.regs).is_err() {
        return false;
    }
    drv.corb.program(&mut drv.regs, RING_SIZE_SEL);

    // RIRB: base, size, reset the write pointer, then enable the engine with
    // the completion interrupt (OIC) so a landed response raises the RIRB
    // interrupt rather than sitting unread.
    let Some((rv, rp)) = drv.dma.alloc(RING_ENTRIES * 8, 128) else {
        return false;
    };
    drv.rirb = Rirb::new(rv, rp, RING_ENTRIES).unwrap();
    corb::rirb_wp_reset(&mut drv.regs);
    drv.rirb.program(&mut drv.regs, RING_SIZE_SEL);
    drv.regs.write8(R::RIRBCTL, R::RIRBCTL_OIC | R::RIRBCTL_DMAEN | R::RIRBCTL_RINTCTL);

    // RINTCNT must be non-zero or the engine's CORB fetch loop stops before
    // reading a single command: it bails the moment `rirb_count == rirb_cnt`,
    // and both start at zero. One response per doorbell, so the write pointer
    // and interrupt advance per verb and the loop is re-armed when the
    // handler (or the walk) clears RIRBSTS.RINTFL.
    drv.regs.write16(R::RINTCNT, 1);

    // Controller + global interrupt enable. The response bit is what the
    // codec walk waits on; the per-stream bits are armed when a stream is
    // stood up (the sound lane).
    drv.regs.write32(R::INTCTL, hiq::intctl_encode(true, true, 0));
    true
}

// ---------------------------------------------------------------------------
// The walk, driven by the message.
//
// `finish` on core 0 lifts the controller out of reset, stands up the two rings
// and queues the first verb. Everything after that runs where the message lands:
// the handler reads the response out of the RIRB, replays the walk over the
// responses it already holds, and queues the one next verb the walk wants. Core
// 0 is not involved again; the only thing it may still want is the answer, and
// the pump sends it a wake IPI when the table is published.
//
// The replay is what avoids coroutine machinery: `codec::walk` is a pure function
// of the verb log, so running it again from the start after each response
// re-derives the same place, and the transport's only job is to answer from the
// log or to refuse and name the verb it needs. Sixteen verbs replay the walk
// about sixteen times over a log no longer than sixteen entries - a few hundred
// lookups and a node table of thirty-odd rows, all of it on the core the message
// named, and no verb is ever sent twice.
//
// The log, the ring pointers and the published table belong to one core at a
// time. There is at most one verb in flight, the vector is this driver's alone,
// and the handler that reaches here acknowledges the message that woke it, so a
// second one cannot be in the handler at the same time. `finish` writes the
// statics only before the first doorbell. After that they belong to the handler's
// core, which is why they need no lock and why an `unsafe impl Sync` wrapper is
// enough for the table.
/// Verbs the log holds. The bound is the walk's own: a codec filling the node
/// space needs the root and function group queries, two or three parameters per
/// widget, and the responses a long connection list is read in - the host test
/// that walks a full desktop codec measures it and holds itself to this same
/// constant. Past the bound the walk stops and says so, rather than refuse a
/// codec the specification allows.
const JOURNAL: usize = crate::hda::VERB_JOURNAL;

/// How many times a doorbell is rung again before the walk gives up. A command sent
/// while the controller is still settling is dropped without trace, and the message
/// that would have advanced the walk is the one that is not coming - so the retry is
/// what turns a swallowed doorbell into a report instead of silence.
const VERB_RETRIES: u64 = 3;

/// Where the walk is. `Power` is the codec's root power verb, which the walk
/// itself does not issue and which must land before its reads are meaningful.
const W_NONE: u8 = 0;
const W_POWER: u8 = 1;
const W_WALK: u8 = 2;
const W_DONE: u8 = 3;
const W_FAIL: u8 = 4;

static W_STATE: AtomicU8 = AtomicU8::new(W_NONE);
/// Codec address being walked now, and the ones still to come.
static W_CAD: AtomicU8 = AtomicU8::new(0);
static W_MASK: AtomicU64 = AtomicU64::new(0);
/// Verb log: the commands asked for, whether each has its response yet, and the
/// response when it has.
static W_JN: AtomicUsize = AtomicUsize::new(0);
static W_JV: [AtomicU32; JOURNAL] = [const { AtomicU32::new(0) }; JOURNAL];
static W_JA: [AtomicBool; JOURNAL] = [const { AtomicBool::new(false) }; JOURNAL];
static W_JR: [AtomicU32; JOURNAL] = [const { AtomicU32::new(0) }; JOURNAL];
/// The verb the transport last asked for and has not been answered, and the flag
/// that says the refusal was "send this" rather than "the walk is wrong".
static W_PEND: AtomicU32 = AtomicU32::new(0);
static W_MISS: AtomicBool = AtomicBool::new(false);
/// Software read pointer of the RIRB, and the CORB write pointer, which the
/// handler cannot keep in a stack object because it has no stack of its own.
static W_RIRP: AtomicU8 = AtomicU8::new(0);
static W_CWB: AtomicU8 = AtomicU8::new(0);
/// corb virt, corb phys, rirb virt, rirb phys, and the stream counts the report
/// line quotes.
static W_RING: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static W_GCAP: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Responses read, and the verb's deadline: a controller that stops answering has
/// to end the walk rather than leave it armed forever.
static W_RESP: AtomicU64 = AtomicU64::new(0);
static W_UNTIL: AtomicU64 = AtomicU64::new(0);
/// How many times the verb in flight has had its doorbell rung again.
static W_RETRY: AtomicU64 = AtomicU64::new(0);
/// Last walk failure, for the line that reports it.
static W_ERR: AtomicU64 = AtomicU64::new(0);


/// The codec table. The walk fills it in place on every replay - it is the size
/// of a codec filling the node space, several kilobytes, so neither the handler
/// nor the caller of a walk ever puts one on a stack. Written by the handler's
/// core once per codec, and read by anything that wants an output path after the
/// walk is done.
struct Table(UnsafeCell<codec::CodecInfo>);
unsafe impl Sync for Table {}
static W_TABLE: Table = Table(UnsafeCell::new(codec::CodecInfo::new(0)));
/// Where each codec is walked. A controller can carry several codecs - the
/// Wyse has its analogue codec at address 0 and the display's at address 2 -
/// and walking the second into the published table would throw the first one's
/// jacks away. Each finished walk is compared with the kept one and copied over
/// it only when its best output ranks better (`keep_better`): once per codec per
/// boot, a copy of a few kilobytes.
static W_SCRATCH: Table = Table(UnsafeCell::new(codec::CodecInfo::new(0)));
/// The rank ([`codec::Port::rank`]) of the kept table's best output; `u8::MAX`
/// while nothing is kept.
static W_KEPT_RANK: AtomicU64 = AtomicU64::new(u8::MAX as u64);
/// What became of each codec address, for the report: bits 0-7 the best rank,
/// bit 8 kept at the time it was walked, bit 9 walked at all. Fifteen addresses.
static W_CODECS: [AtomicU64; 15] = [const { AtomicU64::new(0) }; 15];

/// The codec the walk describes, once it has one. `None` until the walk has
/// answered, which is why callers that cannot wait for it must be able to fail.
/// The table is static, so this is a pointer into it and not a copy of it.
pub fn codec_info() -> Option<&'static codec::CodecInfo> {
    if W_STATE.load(Ordering::Acquire) < W_DONE {
        return None;
    }
    // One writer - the pump, before it publishes - and the state test above is
    // what orders every reader after that write.
    unsafe { Some(&*W_TABLE.0.get()) }
}

/// The DMA pool, for a buffer this driver owns outside the codec rings. The
/// output's ring and its descriptor list come from here, and the kernel is
/// identity-mapped, so the address returned is both of the two the specification
/// asks for.
pub(crate) fn pool() -> hpci::PoolDma {
    hpci::PoolDma { alloc_pages: pages }
}

/// A page-aligned block of `n` pages, for a caller outside this module.
pub(crate) fn alloc(n: usize) -> Option<u64> {
    pages(n)
}

/// Whether the walk gave up, so that a caller which could have used the codec knows
/// there is nothing coming. `codec_info` cannot say this: a `None` from it means
/// either `not yet` or `never`, and the difference decides whether to ask again.
pub(crate) fn walk_failed() -> bool {
    W_STATE.load(Ordering::Acquire) == W_FAIL
}

/// The register window, for the output stream that shares this controller with
/// the codec rings. `None` when the controller is down.
pub(crate) fn window() -> Option<hpci::Window> {
    let bar = BAR.load(Ordering::Acquire);
    (bar != 0).then_some(hpci::Window(bar as usize))
}

/// The core the controller's message is aimed at, for the line that names where
/// the refill runs.
/// Every message the controller has raised since the walk, including the stream
/// completions. Two reads a few seconds apart that come back equal are the evidence
/// that an idle output costs the core nothing.
pub(crate) fn irq_count() -> u64 {
    HDA_IRQ.load(Ordering::Relaxed)
}

pub(crate) fn irq_core() -> usize {
    ID[CORE].load(Ordering::Relaxed) as usize
}

/// The codec the walk published, with the stream counts that place its output
/// descriptors in the register block. `None` until the walk has answered.
pub(crate) fn walked() -> Option<(&'static codec::CodecInfo, u32, u32)> {
    let info = codec_info()?;
    Some((
        info,
        (W_GCAP[1].load(Ordering::Relaxed) & 0xFF) as u32,
        (W_GCAP[0].load(Ordering::Relaxed) & 0xFF) as u32,
    ))
}

/// Send a batch of verbs and ring the doorbell once. Nothing waits for the
/// responses here: the message that follows reads them on the core it names, and
/// a Set verb asked for nothing back that the driver needs. `RINTCNT` moves
/// first, because the engine stops fetching when it has collected as many
/// responses as the register names and the walk left it at one (spec 3.3.28,
/// 4.4.1.4).
pub(crate) fn verbs_batch(cad: u8, cmds: &[u32]) -> bool {
    let Some(mut regs) = window() else { return false };
    let mut dma = pool();
    let Some(mut corb) = Corb::new(
        W_RING[0].load(Ordering::Relaxed) as usize,
        W_RING[1].load(Ordering::Relaxed),
        RING_ENTRIES,
    ) else {
        return false;
    };
    corb.wp = W_CWB.load(Ordering::Relaxed);
    let rp = corb::corb_rp(&mut regs);
    if corb.free(rp) < cmds.len() {
        return false;
    }
    // The whole count, not the batch size: the engine stops fetching when it has
    // collected as many responses as this, and the count it has collected includes
    // the dozen or so the codec walk read on the way past. A batch-sized ceiling
    // therefore means a second batch is never fetched, which is what this once did.
    regs.write16(R::RINTCNT, 127);
    for c in cmds {
        if corb.push(&mut dma, rp, *c).is_err() {
            return false;
        }
    }
    W_CWB.store(corb.wp, Ordering::Relaxed);
    W_CAD.store(cad, Ordering::Relaxed);
    corb.doorbell(&mut regs);
    true
}

/// Take every response the engine has written since the handler last looked, and
/// throw the values away. The walk has finished, so the only verbs in flight are
/// the output path's own, and the ring has to be emptied or it overruns and the
/// response interrupt latches.
/// Take every response the engine has written since the last look, and hand back
/// the first four. After the walk the only verbs in flight are the output path's
/// own, and the ring has to be emptied or it overruns and the response message
/// latches.
///
/// One owner at a time: the message on the interrupt core and the run loop's output
/// step machine both drain, and a lap that finds the ring being drained tries again
/// on the next lap rather than waiting. Without the guard the two can read the same
/// entry and advance the read pointer twice, which loses a response.
pub(crate) fn rirb_take() -> (u64, [u32; 8]) {
    if RIRB_BUSY.swap(true, Ordering::AcqRel) {
        return (0, [0; 8]);
    }
    let out = rirb_drain();
    RIRB_BUSY.store(false, Ordering::Release);
    out
}

static RIRB_BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Unsolicited responses read since the last look, oldest first, and how many.
/// Kept apart from the ordinary answers because the two mean different things: an
/// ordinary answer belongs to the verb before it in the ring, and an unsolicited
/// one is a codec speaking up on its own - a jack being plugged or pulled (spec
/// 7.3.3.14, 7.4.2). Reading them into the same array would mis-pair every batch
/// the output has outstanding, so the drain keeps them here and the output's own
/// step machine takes them on its next lap. Four is more than a codec can raise
/// between two laps of a machine that is not being handled like a drum kit; the
/// overflow is counted, not dropped in silence.
const UNSOL_ROOM: usize = 4;
static UNSOL_Q: [AtomicU32; UNSOL_ROOM] = [const { AtomicU32::new(0) }; UNSOL_ROOM];
static UNSOL_N: AtomicU8 = AtomicU8::new(0);
static UNSOL_LOST: AtomicU64 = AtomicU64::new(0);

/// Take the unsolicited responses the drain has held. Cheap: one load, and the
/// common case on a running machine is that there are none.
pub(crate) fn unsol_take() -> ([u32; UNSOL_ROOM], usize) {
    let n = UNSOL_N.swap(0, Ordering::AcqRel) as usize;
    let mut out = [0u32; UNSOL_ROOM];
    for i in 0..n {
        out[i] = UNSOL_Q[i].load(Ordering::Relaxed);
    }
    (out, n)
}

/// How many events were thrown away for want of room, for the report line.
pub(crate) fn unsol_lost() -> u64 {
    UNSOL_LOST.load(Ordering::Relaxed)
}

fn rirb_drain() -> (u64, [u32; 8]) {
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return (0, [0; 8]);
    }
    let mut regs = hpci::Window(bar as usize);
    let mut dma = pool();
    let wp = Rirb::read_wp(&mut regs);
    let Some(mut rirb) = Rirb::new(
        W_RING[2].load(Ordering::Relaxed) as usize,
        W_RING[3].load(Ordering::Relaxed),
        RING_ENTRIES,
    ) else {
        return (0, [0; 8]);
    };
    rirb.rp = W_RIRP.load(Ordering::Relaxed);
    let mut got = 0;
    let mut some = [0u32; 8];
    while let Some(r) = rirb.read(&mut dma, wp) {
        if r.unsolicited {
            // Stashed for the output's lap, which is where a route may change.
            // Counting here is what keeps a codec that will not stop talking
            // visible instead of merely loud.
            let n = UNSOL_N.load(Ordering::Relaxed) as usize;
            if n < UNSOL_ROOM {
                UNSOL_Q[n].store(r.resp, Ordering::Relaxed);
                UNSOL_N.store((n + 1) as u8, Ordering::Release);
            } else {
                UNSOL_LOST.fetch_add(1, Ordering::Relaxed);
            }
            continue;
        }
        if (got as usize) < some.len() {
            some[got as usize] = r.resp;
        }
        got += 1;
    }
    W_RIRP.store(rirb.rp, Ordering::Relaxed);
    W_RESP.fetch_add(got, Ordering::Relaxed);
    (got, some)
}

fn journal_reset() {
    W_JN.store(0, Ordering::Relaxed);
}

/// The verb's position in the log, if it is in it. The walk repeats a verb only
/// when it wants the same answer twice, and a repeated verb is the same read of
/// the same register, so the logged response is the right answer the second time
/// too.
fn journal_find(cmd: u32) -> Option<usize> {
    let n = W_JN.load(Ordering::Relaxed);
    (0..n).find(|i| W_JV[*i].load(Ordering::Relaxed) == cmd)
}

fn journal_add(cmd: u32) -> bool {
    let n = W_JN.load(Ordering::Relaxed);
    if n >= JOURNAL {
        // Out of log. The walk cannot be replayed from a truncated history, so
        // this is the end of the enumeration and the reason is a name, not a
        // silence: `fail(5)` prints "verb log full".
        return false;
    }
    W_JV[n].store(cmd, Ordering::Relaxed);
    W_JA[n].store(false, Ordering::Relaxed);
    W_JR[n].store(0, Ordering::Relaxed);
    W_JN.store(n + 1, Ordering::Relaxed);
    true
}

fn journal_answer(resp: u32) {
    let n = W_JN.load(Ordering::Relaxed);
    if n == 0 {
        return;
    }
    for i in (0..n).rev() {
        if !W_JA[i].load(Ordering::Relaxed) {
            W_JA[i].store(true, Ordering::Relaxed);
            W_JR[i].store(resp, Ordering::Relaxed);
            return;
        }
    }
}

/// The transport the pump gives the walk. It never touches a register: a verb in
/// the log with an answer is returned, anything else is refused with the verb
/// named for the pump to queue.
struct Pump {
    cad: u8,
}

impl Transport for Pump {
    fn verb(&mut self, _cad: u8, _nid: u8, cmd: u32) -> Result<u32, codec::WalkError> {
        match journal_find(cmd) {
            Some(i) if W_JA[i].load(Ordering::Relaxed) => Ok(W_JR[i].load(Ordering::Relaxed)),
            // In flight, or never asked for. Both mean "no answer yet", and the
            // difference does not matter: only one verb is outstanding, so an
            // in-flight verb is the one the pump is waiting on, and a new one
            // becomes that verb.
            _ => {
                if journal_find(cmd).is_none() {
                    if !journal_add(cmd) {
                        return Err(codec::WalkError::TooMany);
                    }
                    W_PEND.store(cmd, Ordering::Relaxed);
                    W_MISS.store(true, Ordering::Relaxed);
                }
                Err(codec::WalkError::Verb)
            }
        }
    }
}

/// Queue one verb on the core the message named. The ring's write pointer comes
/// back from the register rather than from a stack object, because the handler has
/// no stack to keep it on, and reading it back is also what resynchronises after a
/// firmware that left the engine pointing somewhere else.
fn queue_verb(cmd: u32) {
    let bar = BAR.load(Ordering::Acquire) as usize;
    if bar == 0 {
        return;
    }
    let mut regs = hpci::Window(bar);
    let mut dma = pool();
    let mut corb = match Corb::new(W_RING[0].load(Ordering::Relaxed) as usize,
                                   W_RING[1].load(Ordering::Relaxed),
                                   RING_ENTRIES) {
        Some(c) => c,
            None => return,
    };
    corb.wp = W_CWB.load(Ordering::Relaxed);
    let rp = corb::corb_rp(&mut regs);
    if corb.push(&mut dma, rp, cmd).is_err() {
        // Ring full with one verb outstanding: should not happen with a 256-entry
        // ring and one in flight. End the walk rather than spin on it.
        fail(1);
        return;
    }
    W_CWB.store(corb.wp, Ordering::Relaxed);
    corb.doorbell(&mut regs);
    W_UNTIL.store(timer::deadline_us(VERB_TIMEOUT_US), Ordering::Relaxed);
}

/// One step of the walk, from the handler. Takes every response the ring holds,
/// answers the verb that was outstanding, and either queues the next verb, moves
/// to the next codec, or finishes and publishes.
fn pump() {
    match W_STATE.load(Ordering::Acquire) {
        W_POWER | W_WALK => {}
        // The walk is over. The output path's power-up batch may still be
        // leaving answers in the ring, and the only thing that keeps the ring
        // from overflowing is reading it, so the message drains it and stops.
        _ => {
            // The walk is over, so the only verbs that can be in flight are the
            // output path's own. Hand the answer to that driver and let it get on
            // with its own step machine; a response nobody reads is a ring that
            // overruns and a message that latches.
            let (taken, resp) = rirb_take();
            if taken != 0 {
                W_RESP.fetch_add(taken, Ordering::Relaxed);
                out::answered(taken, &resp);
            }
            return;
        }
    }
    let bar = BAR.load(Ordering::Acquire) as usize;
    if bar == 0 {
        return;
    }
    let mut regs = hpci::Window(bar);
    let mut dma = pool();
    let wp = Rirb::read_wp(&mut regs);
    let mut rirb = match Rirb::new(W_RING[2].load(Ordering::Relaxed) as usize,
                                   W_RING[3].load(Ordering::Relaxed),
                                   RING_ENTRIES) {
        Some(r) => r,
        None => return,
    };
    rirb.rp = W_RIRP.load(Ordering::Relaxed);
    let mut last: Option<u32> = None;
    let mut got: u64 = 0;
    while let Some(r) = rirb.read(&mut dma, wp) {
        if r.unsolicited {
            // A jack event during the walk is still a jack event: stashed for the
            // output to act on once it has a route to act on.
            let n = UNSOL_N.load(Ordering::Relaxed) as usize;
            if n < UNSOL_ROOM {
                UNSOL_Q[n].store(r.resp, Ordering::Relaxed);
                UNSOL_N.store((n + 1) as u8, Ordering::Release);
            } else {
                UNSOL_LOST.fetch_add(1, Ordering::Relaxed);
            }
            continue;
        }
        got += 1;
        last = Some(r.resp);
    }
    W_RIRP.store(rirb.rp, Ordering::Relaxed);
    W_RESP.fetch_add(got, Ordering::Relaxed);

    if W_STATE.load(Ordering::Relaxed) == W_POWER {
        if last.is_none() {
            // Nothing in the ring yet: the power verb is still out there, and its
            // deadline is the pump's own.
            if timer::now() >= W_UNTIL.load(Ordering::Relaxed) {
                fail(2);
            }
            return;
        }
        W_STATE.store(W_WALK, Ordering::Relaxed);
        journal_reset();
    } else if let Some(resp) = last {
        journal_answer(resp);
    } else if timer::now() >= W_UNTIL.load(Ordering::Relaxed) {
        fail(3);
        return;
    } else {
        return;
    }

    // Replay the walk over the log. The refusal that names a verb is the normal
    // path: it means the walk wants a response this controller has not sent yet.
    let cad = W_CAD.load(Ordering::Relaxed);
    W_MISS.store(false, Ordering::Relaxed);
    let mut transport = Pump { cad };
    // The walk writes the published table in place. `W_STATE` is still W_WALK
    // here, so `codec_info` refuses to hand out a half table while this runs.
    let table = unsafe { &mut *W_SCRATCH.0.get() };
    match codec::walk_into(&mut transport, cad, table) {
        Ok(()) => {
            // A walk that met a table limit and carried on is not a failure, but
            // it is not a complete picture either, and the difference has to be
            // on the console and not in the reader's head.
            print_notes(cad, table);
            keep_better(cad, table);
            next_codec();
        }
        Err(_) if W_MISS.load(Ordering::Relaxed) => queue_verb(W_PEND.load(Ordering::Relaxed)),
        Err(e) => {
            println!("hda: codec {cad:#04x}: walk failed: {e:?}");
            print_notes(cad, table);
            keep_better(cad, table);
            next_codec();
        }
    }
}

/// Publish a walked codec if its best output beats the one kept so far: a jack,
/// speaker or line out before a display pin, and on a tie the lower address,
/// which was walked first. Runs on the walk's core with `W_STATE` still short of
/// done, so no reader can be holding the published table.
fn keep_better(cad: u8, walked: &codec::CodecInfo) {
    let best = codec::best_rank(walked);
    let kept = codec::keeps(best, W_KEPT_RANK.load(Ordering::Relaxed) as u8);
    if kept {
        unsafe { *W_TABLE.0.get() = *walked };
        W_KEPT_RANK.store(u64::from(best), Ordering::Relaxed);
    }
    if let Some(slot) = W_CODECS.get(cad as usize) {
        slot.store(u64::from(best) | u64::from(kept) << 8 | 1 << 9, Ordering::Relaxed);
    }
}

/// One line per codec walked, from the report: which one the output uses and why
/// the others are not.
fn print_codecs() {
    let kept_cad = unsafe { (*W_TABLE.0.get()).cad };
    let any = W_KEPT_RANK.load(Ordering::Relaxed) != u8::MAX as u64;
    for (cad, slot) in W_CODECS.iter().enumerate() {
        let v = slot.load(Ordering::Relaxed);
        if v & 1 << 9 == 0 {
            continue;
        }
        let rank = (v & 0xFF) as u8;
        let best = [
            codec::Port::Headphone,
            codec::Port::Speaker,
            codec::Port::LineOut,
            codec::Port::SpdifOut,
            codec::Port::DigitalDisplay,
            codec::Port::OtherOut,
        ]
        .into_iter()
        .find(|p| p.rank() == rank);
        let what = match best {
            Some(p) => alloc::format!("best output {p}"),
            None => alloc::string::String::from("no output"),
        };
        let used = if any && cad as u8 == kept_cad { "the output uses this one" } else { "not used" };
        crate::println!("hda: codec {cad:#04x}: {what}; {used}");
    }
}

/// The run loop's look at this driver: one comparison, and a rung doorbell if a
/// verb has gone unanswered for too long. Called every lap, on the core the loop is
/// on, and it never waits: the walk itself is driven by the response message, and
/// this exists only so that a controller which stops answering says so on the
/// console instead of leaving the driver armed in silence.
pub fn service(now: u64) {
    // The report: print the completion line from core 0 (not from the interrupt core).
    if W_STATE.load(Ordering::Acquire) == W_DONE && HDA_REPORT_PENDING.swap(false, Ordering::AcqRel) {
        print_report();
        #[cfg(feature = "hda-proof")]
        proof_run();
    }
    // The output the mixer feeds: when the stream is stopped this is two atomic
    // loads and a compare, and it is what starts the stream again when a program
    // opens /dev/dsp. With no output at all it costs one load.
    out::attach();
    out::lap();
    if R_ACTIVE.load(Ordering::Acquire) {
        let _ = lap_reset();
        return;
    }
    match W_STATE.load(Ordering::Acquire) {
        W_POWER | W_WALK => {}
        _ => return,
    }

    if now < W_UNTIL.load(Ordering::Relaxed) {
        return;
    }
    if W_RETRY.fetch_add(1, Ordering::Relaxed) >= VERB_RETRIES {
        fail(4);
        return;
    }
    let cad = W_CAD.load(Ordering::Relaxed);
    let cmd = if W_STATE.load(Ordering::Relaxed) == W_POWER {
        corb::cmd(cad, 0, corb::PWR_SET, 0)
    } else {
        W_PEND.load(Ordering::Relaxed)
    };
    queue_verb(cmd);
}

/// The walk stopped short: name why, in the one line the walk always prints, and
/// leave the state where nothing more is armed. A controller that never answers is
/// a failure to report, not a wait.
fn fail(code: u64) {
    W_ERR.store(code, Ordering::Relaxed);
    W_STATE.store(W_FAIL, Ordering::Relaxed);
    report_done()
}

/// The same verb, rung again. The journal already holds it, so the replay answers
/// from the log and asks for nothing new; only the doorbell moves.
/// The walk finished for this codec: on to the next address, or done.
fn next_codec() {
    let mut mask = W_MASK.load(Ordering::Relaxed) as u16;
    if mask == 0 {
        W_STATE.store(W_DONE, Ordering::Relaxed);
        report_done();
        return;
    }
    let bit = mask.trailing_zeros() as u8;
    mask &= !(1 << bit);
    W_MASK.store(mask as u64, Ordering::Relaxed);
    W_CAD.store(bit, Ordering::Relaxed);
    W_STATE.store(W_POWER, Ordering::Relaxed);
    journal_reset();
    queue_verb(corb::cmd(bit, 0, corb::PWR_SET, 0));
}

/// The one line the after-ready half produces, printed by the core the message
/// names, once the walk is over. Nothing is read from the controller here: every
/// field is one the walk already saw, and the line is printed whether the walk
/// finished or gave up, so a silent controller still says so on the console. Same fields the synchronous walk used to print,
/// so the boot check reads either build the same way.
fn report_done() {
    // No println from interrupt context: the serial port is a shared resource
    // and core 0 owns it during the run loop. Set the flag and wake core 0.
    HDA_REPORT_PENDING.store(true, Ordering::Release);
    crate::irq::wake_main();
}

fn print_report() {
    let core = ID[CORE].load(Ordering::Relaxed) as usize;
    let venv = ID[VENDEV].load(Ordering::Relaxed);
    let bdf = ID[BDF].load(Ordering::Relaxed);
    let vec = ID[VEC].load(Ordering::Relaxed);
    let kind_str = if ID[KIND].load(Ordering::Relaxed) != 0 { "MSI-X" } else { "MSI" };
    let err_str = match W_ERR.load(Ordering::Relaxed) {
        0 => "",
        1 => " (CORB full)",
        2 => " (power verb unanswered)",
        4 => " (doorbell ignored)",
        _ => " (verb unanswered)",
    };
    crate::println!(
        "hda: {:04x}:{:04x} at {:02x}:{:02x}.{}: reset ok, codec mask {:#05b}, {} ({} KiB window), vector {:#04x} on core {core}, {} out / {} in streams, {} response(s) read, {} interrupt(s) handled{}",
        (venv >> 16) as u16,
        (venv & 0xFFFF) as u16,
        (bdf >> 16) as u8,
        (bdf >> 8) as u8,
        bdf as u8,
        ID[CODEC_MASK].load(Ordering::Relaxed) as u16,
        kind_str,
        (vec >> 16) as u16,
        (vec & 0xFF) as u8,
        W_GCAP[0].load(Ordering::Relaxed) as u16,
        W_GCAP[1].load(Ordering::Relaxed) as u16,
        W_RESP.load(Ordering::Relaxed),
        HDA_IRQ.load(Ordering::Relaxed),
        err_str,
    );
    print_codecs();
    #[cfg(feature = "hda-proof")]
    if let Some(info) = codec_info() {
        print_codec(info);
    }
}
/// One line per table limit the walk met at this codec, naming the widget and
/// what was lost. The walk degrades rather than refusing the codec, so this is
/// the only place a part-sized table shows up: a driver that says nothing here
/// has quietly stopped looking at the codec.
fn print_notes(cad: u8, info: &codec::CodecInfo) {
    for n in info.notes[..info.n_notes].iter() {
        println!(
            "hda: codec {cad:#04x}: node {nid:#04x}: {what}, {want} asked for, {got} kept",
            nid = n.nid,
            what = n.what,
            want = n.want,
            got = n.got,
        );
    }
    if info.notes_lost != 0 {
        println!(
            "hda: codec {cad:#04x}: {} further widgets truncated",
            info.notes_lost
        );
    }
    // A single absent node is already a line above; a run of them is a count.
    if info.holes > 1 {
        println!(
            "hda: codec {cad:#04x}: {} node(s) in the range answered nothing",
            info.holes
        );
    }
}

/// The codec report: identity and the widget census the sound lane will need
/// to choose an output path. Proof output only - the boot path's one line names
/// the controller and the interrupt counts, not every widget.
#[cfg(feature = "hda-proof")]
fn print_codec(info: &codec::CodecInfo) {
    let mut pins = 0;
    let mut dacs = 0;
    let mut adcs = 0;
    for node in info.iter() {
        match node.caps.wtype {
            codec::WidgetType::Pin => pins += 1,
            codec::WidgetType::Output => dacs += 1,
            codec::WidgetType::Input => adcs += 1,
            _ => {}
        }
    }
    #[cfg(feature = "hda-proof")]
    println!(
        "hda: codec {:#04x}: vendor {:#06x} device {:#06x} rev {:#06x} impl {:#010x}, AFG {:#04x}, {} nodes ({} pins, {} DACs, {} ADCs)",
        info.cad,
        info.vendor,
        info.device,
        info.revision,
        info.impl_id,
        info.afg,
        info.n,
        pins,
        dacs,
        adcs,
    );
}

/// Play a short non-silent tone (a 480 Hz triangle wave, stereo, 16-bit,
/// 48 kHz) through output stream 0 for one second.
///
/// This is the QEMU proof of the sound lane: the captured WAV must come out
/// non-silent. The stream is stood up with the spec's bounded reset (3.3.35),
/// programmed (3.3.35-43), and run; two 1000-sample BDL entries carry a
/// seamless 2000-sample period so the DMA wraps without a click. Real
/// hardware feeds the stream from its BCIS interrupt; in QEMU the MSI is not
/// observed landing, so the fill is driven here on the calling core against a
/// one-second deadline (the only bounded wait this lane performs).
fn play_tone(drv: &mut Driver, in_streams: u16) {
    const RATE: u32 = 48_000;
    const CHANS: u8 = 2;
    const BITS: u8 = 16;
    // Single 8000-byte cyclic buffer (4000 stereo 16-bit samples = ~83 ms).
    // One BDL entry with IOC=1 and LVI=0 so the controller wraps in place.
    // Two periods of 1024 bytes. The buffer is small on purpose: QEMU's model
    // advances LPIB at a fraction of the audio rate, so with the 4000-byte periods
    // the stream often stops having crossed nothing and no completion is owed. At
    // 1024 bytes one period is 5.3 ms of audio, which the little DMA QEMU does give
    // crosses more than once, so an IOC is something the tone has to answer.
    const BUF_BYTES: usize = 2048;
    const BUF_SAMPLES: usize = BUF_BYTES / 4; // 16-bit stereo = 4 bytes/sample
    const FREQ: u32 = 480;
    const PLAY_MS: u64 = 3000;
    // 48 kHz, x1, /1, 16-bit, 2ch (spec 3.7.1; matches QEMU's AC_FMT layout).
    const FMT: u16 = 0x0011;
    // The stream number the DAC's binding and the stream descriptor agree on:
    // 0 would mean "unbound", so the tone uses 1 (spec 3.3.35 STRM, 7.3.3.11).
    const STREAM: u8 = 1;
    const CHAN: u8 = 0;

    // Output stream 0's register-set index: input streams come first in the
    // descriptor block (spec 3.3.14), so it sits at the input-stream count.
    let out_idx = R::sd_index_out(0, in_streams as u32);

    // The walk's codec table and its preferred output path give the real DAC
    // and output pin NIDs, not hardcoded numbers: the codec the sim puts on the
    // link decides where they sit, and a wrong NID configures nothing and the
    // stream never runs (LPIB stays 0). The census below prints every node so
    // the chosen path is checkable against the spec on the console.
    let Some(info) = codec_info() else {
        println!("hda: tone: no codec table from the walk; cannot play");
        return;
    };
    // One census line per node from the walk's table (the pump is the only
    // reliable read here - the blocking `Verbs` GET transport reads back 0 in
    // this QEMU build). Shows the bits that drive path selection so the chosen
    // path is checkable against the spec on the console.
    for node in &info.nodes[..info.n] {
        let t = match node.caps.wtype {
            codec::WidgetType::Output => "DAC",
            codec::WidgetType::Input => "ADC",
            codec::WidgetType::Mixer => "mixer",
            codec::WidgetType::Selector => "sel",
            codec::WidgetType::Pin => "pin",
            _ => "other",
        };
        let oc = node.pin.map(|p| p.out_cap).unwrap_or(false);
        let mut packed: u32 = 0;
        for c in info.conn(node) {
            packed = (packed << 4) | (*c as u32 & 0xF);
        }
        println!(
            "hda: tone: node {:#04x} {:<5} connbit={} outamp={} inamp={} out_cap={} conns={:#x}",
            node.nid,
            t,
            node.caps.conn_list as u8,
            node.caps.out_amp as u8,
            node.caps.in_amp as u8,
            oc,
            packed
        );
    }
    let paths = codec::select_paths(info);
    if paths.n == 0 {
        println!("hda: tone: no output path in the codec ({} pins); cannot play", paths.n);
        return;
    }
    let path = &paths.paths[0];
    println!(
        "hda: tone: output path cad={:#04x} pin={:#04x} dac={:#04x} chain=[{}]",
        path.cad,
        path.pin,
        path.dac,
        path.chain[..path.chain_len as usize]
            .iter()
            .map(|n| alloc::format!("{n:#04x}"))
            .collect::<alloc::vec::Vec<_>>()
            .join(" ")
    );

    // 1. Reset the stream descriptor (bounded, spec 3.3.35). Done manually
    //    (not via the resumable SdReset) so the QEMU readback can be watched
    //    per iteration: assert SRST with RUN clear, wait for the 1 readback,
    //    clear SRST, wait for the 0 readback.
    let base = R::sd_ctl(out_idx);
    let v = drv.regs.read32(base);
    drv.regs.write32(base, (v & !R::SD_CTL_RUN) | R::SD_CTL_SRST);
    let t0 = timer::now();
    let mut reads = 0;
    let mut got1 = false;
    loop {
        let v = drv.regs.read32(base);
        reads += 1;
        if v & R::SD_CTL_SRST != 0 {
            got1 = true;
            break;
        }
        if reads == 1 || reads == 10 || reads == 100 || reads == 500 {
            println!("hda: tone: SRST wait1 read#{reads} SDCTL={:#010x}", v);
        }
        if timer::now() - t0 > 2000 {
            break;
        }
        timer::delay_us(5);
    }
    if !got1 {
        println!("hda: tone: SRST wait1 timed out after {reads} reads");
        return;
    }
    // Clear SRST, wait for the 0 readback.
    drv.regs.write32(base, 0);
    let t1 = timer::now();
    let mut reads2 = 0;
    let mut got0 = false;
    loop {
        let v = drv.regs.read32(base);
        reads2 += 1;
        if v & R::SD_CTL_SRST == 0 {
            got0 = true;
            break;
        }
        if reads2 == 1 || reads2 == 10 || reads2 == 100 {
            println!("hda: tone: SRST wait0 read#{reads2} SDCTL={:#010x}", v);
        }
        if timer::now() - t1 > 2000 {
            break;
        }
        timer::delay_us(5);
    }
    if !got0 {
        println!("hda: tone: SRST wait0 timed out after {reads2} reads");
        return;
    }
    println!("hda: tone: stream {out_idx} out of reset (wait1 {reads} reads, wait0 {reads2} reads)");

    // 2. Allocate the BDL and two 4000-byte tone buffers (128-byte aligned).
    //    Two entries (LVI=1) is the minimum the spec allows. The controller
    //    wraps back to entry 0 after entry 1 (QEMU cyclic behaviour).
    let half = BUF_BYTES / 2; // 1024 bytes each
    let Some((bdl_virt, bdl_phys)) = drv.dma.alloc(128, 128) else {
        println!("hda: tone: BDL alloc failed");
        return;
    };
    let Some((buf0_virt, buf0_phys)) = drv.dma.alloc(half, 128) else {
        println!("hda: tone: buf0 alloc failed");
        return;
    };
    let Some((buf1_virt, buf1_phys)) = drv.dma.alloc(half, 128) else {
        println!("hda: tone: buf1 alloc failed");
        return;
    };

    // 3. Fill the two buffers with a seamless tone. One period is
    //    rate/freq = 100 samples; 2000 samples per buffer = 20 periods,
    //    so the BDL wraps without a click.
    let half_samples = half / 4; // 16-bit stereo = 4 bytes/sample
    fill_tone(&mut drv.dma, buf0_virt, 0, FREQ, RATE, half_samples, CHANS);
    fill_tone(&mut drv.dma, buf1_virt, half_samples, FREQ, RATE, half_samples, CHANS);

    // 4. Build the BDL: two entries of 4000 bytes, both IOC=1, LVI=1.
    hs::bdle_write(
        &mut drv.dma,
        bdl_virt,
        0,
        &hs::Bdle { addr: buf0_phys, len: half as u32, ioc: true },
    );
    hs::bdle_write(
        &mut drv.dma,
        bdl_virt,
        1,
        &hs::Bdle { addr: buf1_phys, len: half as u32, ioc: true },
    );
    let bdl = hs::Bdl::new(bdl_virt, bdl_phys, 2).unwrap();

    // 5. Configure the codec for the chosen output path: the function group and
    //    every widget along the chain to D0, the DAC's format and stream binding,
    //    the amplifier unmute, and the pin's output enable. The power-up verb
    //    list does all of that from the walked table, so the NIDs come from the
    //    codec instead of a hardcoded guess - a wrong NID configures nothing and
    //    the stream never runs (LPIB stays 0).
    {
        let mut v = Verbs { drv, cad: info.cad };
        let mut oks = 0usize;
        let mut fails = 0usize;
        match codec::power_upverbs(info, path, FMT, STREAM, CHAN) {
            Ok(up) => {
                for pv in &up.verbs[..up.n] {
                    if v.send(pv.cmd).is_ok() {
                        oks += 1;
                    } else {
                        fails += 1;
                    }
                }
                println!(
                    "hda: tone: {} power-up verb(s) on the path ({} ok, {} no-response)",
                    up.n, oks, fails
                );
            }
            Err(e) => {
                println!("hda: tone: power_upverbs: {e:?}");
            }
        }
        // Read the converter and pin control back: the stream/channel bits prove
        // the binding took and the pin's OUT bit proves the output is enabled. A
        // zero here is the row that says the codec did not accept the verb.
        let conv = v
            .send(corb::cmd(info.cad, path.dac, corb::CONV_CTRL_GET, 0))
            .unwrap_or(0);
        let pin = v
            .send(corb::cmd(info.cad, path.pin, corb::PIN_CTRL_GET, 0))
            .unwrap_or(0);
        println!(
            "hda: tone: read back dac {:#04x} conv={:#06x} (stream {} ch {}), pin {:#04x} ctrl={:#06x} (out {})",
            path.dac,
            conv & 0xFFFF,
            (conv >> 4) & 0xF,
            conv & 0xF,
            path.pin,
            pin & 0xFFFF,
            (pin & (1 << 6)) != 0
        );
    }

    // 6. Program and run the stream (stream number 0, matching the DAC's
    //    SET_CHANNEL_STREAMID binding).
    // Stream number must be non-zero (HDA spec: 0 = unbound). Use 1.
    let setup = hs::SdSetup {
        tag: 1,
        cbl: BUF_BYTES as u32, // 2048-byte cyclic buffer (2 × 1024)
        lvi: bdl.lvi(),
        fmt: FMT,
        bdl_phys,
        ioce: true,
    };
    hs::apply_setup(&mut drv.regs, out_idx, &setup);

    // Enable the stream interrupt (SIE bit) in INTCTL. The SIE bit position
    // for output stream 0 is ISS + 0 (spec 3.3.14). We must set this BEFORE
    // running the stream so the first IOC is not lost.
    let sie_bit = hiq::stream_bit_pos(hiq::StreamKind::Out, 0, in_streams as u32, 4);
    if let Some(pos) = sie_bit {
        let mut ctl = drv.regs.read32(R::INTCTL);
        ctl |= 1u32 << pos; // spec 3.3.14: SIE is bits 29:0, one per stream
        drv.regs.write32(R::INTCTL, ctl);
        println!("hda: tone: INTCTL SIE[{}] set (INTCTL={:#010x})", pos, ctl);
    }

    let tone_irq0 = HDA_IRQ.load(Ordering::Relaxed);
    TONE_DESC.store(out_idx as u64, Ordering::Relaxed);
    hs::run(&mut drv.regs, out_idx);
    println!(
        "hda: tone: stream {out_idx} running ({RATE} Hz, {BITS}-bit, {CHANS} ch), {PLAY_MS} ms, FMT={:#06x} LVI={}",
        FMT,
        bdl.lvi(),
    );
    // The one-shot diagnostic: every value the spec needs for a running output
    // path, read back the instant after RUN. When LPIB does not move, this is
    // the row set that names which of them the sim did not honour.
    dump_running(drv, out_idx);

    // 6. Let the DMA consume the buffer for 3 s (bounded wait: on real
    //    hardware the IOC/BCIS interrupt feeds the stream off core 0; in QEMU
    //    the MSI is not observed, so this is the one bounded wait the lane
    //    does). Sample LPIB every 500 ms to track wrapping.
    let t0 = timer::now();
    let mut wraps = 0;
    let mut last_lpib: u32 = drv.regs.read32(R::sd_lpib(out_idx));
    loop {
        let elapsed = timer::now() - t0;
        if elapsed >= PLAY_MS * 1000 {
            break;
        }
        timer::delay_us(500_000); // 500 ms
        let lpib = drv.regs.read32(R::sd_lpib(out_idx));
        if lpib < last_lpib {
            wraps += 1;
        }
        last_lpib = lpib;
        let run_bit = (drv.regs.read32(R::sd_ctl(out_idx)) & R::SD_CTL_RUN) != 0;
        let sts = drv.regs.read8(R::sd_sts(out_idx));
        let intsts = drv.regs.read32(R::INTSTS);
        println!(
            "hda: tone: t={}ms LPIB={:#x} wraps={} RUN={} SDSTS={:#04x} INTSTS={:#010x} ioc={} strm={}",
            elapsed / 1000,
            lpib,
            wraps,
            run_bit,
            sts,
            intsts,
            IOC.load(Ordering::Relaxed),
            STRM.load(Ordering::Relaxed),
        );
    }

    // 7. One-shot diagnostic at the 1 s mark (while the stream is still
    //    running): read back every value the HDA spec requires for a working
    //    output path. The row that is wrong is the bug.

    // 8. Stop the stream and report the DMA position (LPIB) and the buffer
    //    completions. The LPIB-based wrap count (a decrease in the pointer) is a
    //    model artifact here: QEMU's reference model advances the LPIB slowly
    //    inside one buffer and does not wrap it, so it reads 0. The real completion
    //    signal the spec names is the IOC interrupt, one per BDL entry, so that is
    //    the number that proves the stream ran.
    let lpib = drv.regs.read32(R::sd_lpib(out_idx));
    hs::stop(&mut drv.regs, out_idx);
    let ioc = IOC.load(Ordering::Relaxed);
    let half_samples = (BUF_BYTES / 2 / 4) as u64; // 256 samples per BDL entry
    let audio_ms = (ioc as f64 * half_samples as f64 / RATE as f64) * 1000.0;
    println!(
        "hda: tone: stream {out_idx} stopped after {PLAY_MS} ms, LPIB {last_lpib:#x}->{lpib:#x}, IOC entries={ioc} (~{:.0} ms audio, wraps={wraps} LPIB-based)",
        audio_ms,
    );
    println!(
        "hda: tone: stream-status bits seen {}, {} of them on descriptor {out_idx}, {} with BCIS set, {} interrupt(s) since the stream started, {} left since the walk",
        SIS_BY
            .iter()
            .enumerate()
            .filter(|(_, c)| c.load(Ordering::Relaxed) != 0)
            .map(|(i, c)| alloc::format!("{i}:{}", c.load(Ordering::Relaxed)))
            .collect::<alloc::vec::Vec<_>>()
            .join(" "),
        STRM.load(Ordering::Relaxed),
        IOC.load(Ordering::Relaxed),
        HDA_IRQ.load(Ordering::Relaxed) - tone_irq0,
        HDA_IRQ.load(Ordering::Relaxed),
    );
}


/// Read back the running stream's state once (SDnCTL/SFnLPIB/SFnSTS and the
/// interrupt gate) so the console shows the exact values a working output path
/// needs: STRM 23:20, RUN, IOCE, LVI, FMT, the BDL pointer, and the INTCTL bit
/// that arms the stream's interrupt.
fn dump_running(drv: &mut Driver, idx: u32) {
    let ctl = drv.regs.read32(R::sd_ctl(idx));
    let sts = drv.regs.read8(R::sd_sts(idx));
    let lpib = drv.regs.read32(R::sd_lpib(idx));
    let lvi = drv.regs.read16(R::sd_lvi(idx));
    let fmt = drv.regs.read16(R::sd_fmt(idx));
    let intctl = drv.regs.read32(R::INTCTL);
    let s = hiq::sd_sts_decode(sts);
    println!(
        "hda: tone: running SD{idx} strm={} run={} ioce={} LVI={} FMT={:#06x} LPIB={lpib:#x} bcis={}",
        (ctl >> 20) & 0xF,
        (ctl & R::SD_CTL_RUN) != 0,
        (ctl & R::SD_CTL_IOCE) != 0,
        lvi,
        fmt,
        s.bcis
    );
    println!(
        "hda: tone: interrupt gate INTCTL={intctl:#010x} (SIE[{idx}] {})",
        (intctl & (1 << idx)) != 0
    );
}

/// Fill `samples` stereo 16-bit samples (starting at absolute sample index
/// `start`) with a triangle wave at `freq` Hz, sample rate `rate`. The
/// triangle wave is a valid non-silent tone with the requested frequency and
/// is cheap to generate in integer arithmetic (the kernel has no `sin`): the
/// period is `rate / freq` samples, and within a period the value ramps linearly
/// up then down over the 16-bit range.
fn fill_tone(
    dma: &mut impl Dma,
    virt: usize,
    start: usize,
    freq: u32,
    rate: u32,
    samples: usize,
    chans: u8,
) {
    let period = rate / freq;
    let half = period / 2;
    let mut i = 0usize;
    while i < samples {
        let n = (start + i) as u64;
        let p = n % period as u64;
        let v: i32 = if p < half as u64 {
            (2 * p * 8192 / half as u64) as i32 - 8192
        } else {
            8192 - (2 * (p - half as u64) * 8192 / half as u64) as i32
        };
        let sample = v as i16;
        let off = i * 2 * chans as usize;
        dma.write16(virt, off, sample as u16);
        dma.write16(virt, off + 2, sample as u16);
        i += 1;
    }
}

/// The verb transport for one codec: it sends each command through the CORB,
/// rings the doorbell, and waits for the response through the RIRB interrupt.
/// One command per doorbell keeps the RIRB unambiguous, so the next
/// non-unsolicited response is the one that was just sent.
struct Verbs<'a> {
    drv: &'a mut Driver,
    cad: u8,
}

impl<'a> Transport for Verbs<'a> {
    fn verb(&mut self, _cad: u8, _nid: u8, cmd: u32) -> Result<u32, codec::WalkError> {
        self.send(cmd)
    }
}

impl Verbs<'_> {
    /// Power the codec root to D0 (spec 7.3.3.10) before walking.
    fn power_root(&mut self) -> Result<u32, codec::WalkError> {
        self.send(corb::cmd(self.cad, 0, corb::PWR_SET, 0))
    }

    /// Send one command, wait for its response through the RIRB interrupt, and
    /// return the response word.
    fn send(&mut self, cmd: u32) -> Result<u32, codec::WalkError> {
        // The pump owns the ring pointers while a walk is in flight, and it keeps
        // them in the statics because a handler has no stack to hold them on. A
        // caller from a thread has a struct, and the struct may be older than the
        // pump, so take the pointers back from the statics before writing and hand
        // them back after. Without this, a verb sent after the walk - which is
        // every verb the sound lane sends - is queued at slot 1 while the engine
        // sits at slot 16, the write pointer moves backwards, and the stream comes
        // up programmed with whatever the fetch loop tripped over.
        self.drv.corb.wp = W_CWB.load(Ordering::Relaxed);
        self.drv.rirb.rp = W_RIRP.load(Ordering::Relaxed);
        // Push to the CORB (one command per doorbell). If the ring is full,
        // drain the RIRB first and retry once; a full ring with no pending
        // response is a caller bug, so failing is correct.
        let rp = corb::corb_rp(&mut self.drv.regs);
        if self.drv.corb.push(&mut self.drv.dma, rp, cmd).is_err() {
            self.drain();
            if self
                .drv
                .corb
                .push(&mut self.drv.dma, corb::corb_rp(&mut self.drv.regs), cmd)
                .is_err()
            {
                return Err(codec::WalkError::Verb);
            }
        }
        // The RIRB write pointer is where the engine will DMA the response; the
        // interrupt it fires lands on the named core the instant the pointer
        // moves (proven by the interrupt count below), so this pointer is the
        // completion signal we can wait on here.
        // Re-arm the engine's fetch loop BEFORE ringing: with RINTCNT=1 the
        // controller bails the instant one response is latched, so a bailed
        // engine ignores the next doorbell until RINTFL is acknowledged again.
        // The RIRB interrupt handler does this from the named core, but a tight
        // send loop can ring the next doorbell before that handler runs, so do it
        // here too, on this core, immediately before the write that triggers the
        // fetch.
        let rsts_pre = self.drv.regs.read8(R::RIRBSTS);
        if rsts_pre & R::RIRBSTS_RINTFL != 0 {
            corb::rint_ack(&mut self.drv.regs, rsts_pre);
        }
        let base_wp = Rirb::read_wp(&mut self.drv.regs);
        self.drv.corb.doorbell(&mut self.drv.regs);

        // Block until the response lands: the message runs on the core the MSI
        // names, its handler sends the wake, and this thread naps with the timer
        // armed at the deadline, so a verb costs one HLT and one wake and core 0
        // reads the pointer twice. The deadline is the caller's bound, not a poll
        // interval - a controller that never answers is a failure, not a wait.
        wait_for_wp(&mut self.drv.regs, base_wp, timer::deadline_us(VERB_TIMEOUT_US));

        // Drain the RIRB and return the most recent non-unsolicited response.
        // Do NOT re-read the ring pointers here. The write pointer was advanced by
        // the push above and the read pointer was taken from the statics at the
        // start of this call; the pump that legitimately updates those statics is
        // finished by the time this transport is used (it is only driven after the
        // walk), so re-reading W_CWB would clobber the write pointer the push just
        // advanced and park every verb on the same slot - which is exactly the
        // "first verb answers, the rest see a full ring" symptom.
        let mut last: Option<u32> = None;
        self.drain_into(&mut last);
        W_RIRP.store(self.drv.rirb.rp, Ordering::Relaxed);
        W_CWB.store(self.drv.corb.wp, Ordering::Relaxed);

        // Re-arm the engine's CORB fetch loop: clearing RINTFL resets the
        // response count, so the next doorbell is fetched instead of bailing
        // on `rirb_count == rirb_cnt`. The RIRB interrupt handler does the
        // same from the named core; doing it here as well is idempotent.
        let rsts = self.drv.regs.read8(R::RIRBSTS);
        if rsts & R::RIRBSTS_RINTFL != 0 {
            corb::rint_ack(&mut self.drv.regs, rsts);
        }

        last.ok_or(codec::WalkError::Verb)
    }

    /// Read every pending response, updating `last` with the most recent
    /// non-unsolicited one.
    fn drain_into(&mut self, last: &mut Option<u32>) {
        let wp = Rirb::read_wp(&mut self.drv.regs);
        while let Some(resp) = self.drv.rirb.read(&mut self.drv.dma, wp) {
            RIRB_IRQ.fetch_add(1, Ordering::Relaxed);
            if !resp.unsolicited {
                *last = Some(resp.resp);
            }
        }
    }

    /// Discard any pending responses (used before a retry on a full ring).
    fn drain(&mut self) {
        let mut last = None;
        self.drain_into(&mut last);
    }
}

/// Bounded wait for the RIRB write pointer to advance from `base_wp`: the
/// engine has DMA'd a response for the command we just rang. The RIRB
/// interrupt fires on the named core the instant the pointer moves (that is
/// what the interrupt count proves); this is the one-time boot-time walk's
/// wait, bounded to the verb timeout and paced with a spin so core 0 does not
/// hammer the register.
fn wait_for_wp(regs: &mut hpci::Window, base_wp: u8, deadline: u64) {
    while Rirb::read_wp(regs) == base_wp && timer::now() < deadline {
        nap_until(deadline);
    }
}

/// Nap until `deadline`, and no longer. The timer is armed at the earlier of the
/// deadline and whatever the caller already had pending, and the nap is the x86
/// one that opens the interrupt window around HLT, so the interrupt that arms it
/// is the one that ends it. A verb costs one HLT and one wake, not a poll: the
/// response message lands on the core the MSI names, and that handler sends the
/// wake that ends this nap (`irq::x86::wake(0)` in `on_irq`).
fn nap_until(deadline: u64) {
    let began = timer::now();
    let (ctl, cval) = timer::suspend_state();
    let wake = if ctl & 3 == 1 { cval.min(deadline) } else { deadline };
    timer::arm_deadline(wake);
    crate::cpu::isb();
    crate::cpu::wait_event_irqs();
    timer::resume_state((ctl, cval));
    crate::cpu::isb();
    NAP_US.fetch_add(timer::ticks_to_us(timer::now() - began), Ordering::Relaxed);
}

/// Nap for `ms` milliseconds in deadline-sized pieces, for a measurement that
/// must not be a spin.
fn nap_ms(ms: u64) {
    let until = timer::deadline_us(ms * 1000);
    while timer::now() < until {
        nap_until(until);
    }
}

/// The RIRB and stream interrupt, taken on the core the MSI/MSI-X message
/// names. Acknowledges the response and stream statuses (write-1-to-clear) and
/// wakes the boot path parked in the codec walk. Stream completion is serviced
/// here once the sound lane stands up a stream; until then any set stream bit
/// is acknowledged and cleared so it cannot latch.
fn on_irq(_cookie: usize) {
    // Count the delivery before anything can drop it. Whether this driver was
    // ready to act on the message is a different question from whether the
    // message arrived, and the walk reports deliveries as its own evidence -
    // the walk runs before LIVE is set, so a guard first thing made the counter
    // read zero however many messages landed, which is what "MSI is not
    // delivered in QEMU" was actually measuring.
    HDA_IRQ.fetch_add(1, Ordering::Relaxed);
    if !LIVE.load(Ordering::Acquire) {
        return;
    }
    let bar = BAR.load(Ordering::Acquire);
    if bar == 0 {
        return;
    }
    let mut regs = hpci::Window(bar as usize);
    let sts = hiq::intsts_decode(regs.read32(R::INTSTS));


    // Response: a command's response (or a response overrun) landed in the
    // RIRB. Acknowledge it and wake the caller.
    if sts.cis {
        let rsts = regs.read8(R::RIRBSTS);
        corb::rint_ack(&mut regs, rsts);
        regs.write32(R::INTSTS, R::INTSTS_CIS | R::INTSTS_GIS);
        // The walk, if one is armed, continues from here, on this core: read the
        // response, replay the walk over the log, queue the next verb. This is the
        // only place it advances, and it is the reason core 0 does not wait for a
        // codec verb anywhere in the boot path or the after-ready half.
        pump();
        crate::irq::x86::wake(0);
    }

    // Streams: acknowledge each stream that answered, so a stale or unserviced
    // bit cannot leave GIS set. A SIS bit is read-only and follows the stream's
    // own status, so the write that clears it is the one to SDnSTS (spec 3.3.36,
    // write-1-to-clear on BCIS, DESE, FIFOE). SIS is bits 29:0 - the descriptor
    // index is the bit - so the set bits are walked, not a fixed range: a
    // controller with more than 16 streams still has to be answered.
    let mut sis = sts.sis;
    while sis != 0 {
        let idx = sis.trailing_zeros();
        sis &= !(1 << idx);
        let s = hiq::sd_sts_decode(regs.read8(R::sd_sts(idx)));
        let ack = hiq::sd_sts_ack(s);
        if ack != 0 {
            regs.write8(R::sd_sts(idx), ack);
        }
        if s.bcis {
            IOC.fetch_add(1, Ordering::Relaxed);
            // The buffer the controller has just finished playing is this
            // driver's to refill, and it happens here, on the core the message
            // named, before the next period is fetched. A descriptor that is not
            // the output stream's is ignored: the tone in the proof build owns
            // its own buffers.
            out::refill(idx);
        }
        if s.dese || s.fifoe {
            out::faulted(idx);
        }
        // A stream-status posting for the tone's descriptor is a buffer
        // completion whether or not the model also raised BCIS in SDnSTS: the
        // SIS bit is what the controller posts for a wrapped buffer (spec
        // 3.3.15), BCIS is the stream's own copy of it (3.3.36), and a model
        // that posts one without the other still told us the truth once.
        if (idx as usize) < SIS_BY.len() {
            SIS_BY[idx as usize].fetch_add(1, Ordering::Relaxed);
        }
        if idx as u64 == TONE_DESC.load(Ordering::Relaxed) {
            STRM.fetch_add(1, Ordering::Relaxed);
        }
        regs.write32(R::INTSTS, 1u32 << idx);
    }
    if sts.sis != 0 {
        regs.write32(R::INTSTS, R::INTSTS_GIS);
    }
}

/// The proof build's tone: play a 3 s tone through the output stream after
/// the reset completes. Called once from `service()` on core 0.
#[cfg(feature = "hda-proof")]
fn proof_run() {
    let bar = BAR.load(Ordering::Acquire) as usize;
    if bar == 0 {
        return;
    }
    // The rings the walk ran on, at the positions it left them.
    let (Some(mut corb), Some(mut rirb)) = (
        Corb::new(W_RING[0].load(Ordering::Relaxed) as usize, W_RING[1].load(Ordering::Relaxed), RING_ENTRIES),
        Rirb::new(W_RING[2].load(Ordering::Relaxed) as usize, W_RING[3].load(Ordering::Relaxed), RING_ENTRIES),
    ) else {
        return;
    };
    corb.wp = W_CWB.load(Ordering::Relaxed);
    rirb.rp = W_RIRP.load(Ordering::Relaxed);
    let mut drv = Driver { regs: hpci::Window(bar), dma: hpci::PoolDma { alloc_pages: pages }, corb, rirb };
    out::release();
    let in_streams = W_GCAP[1].load(Ordering::Relaxed) as u16 & 0x00FF;
    play_tone(&mut drv, in_streams);
    W_CWB.store(drv.corb.wp, Ordering::Relaxed);
    W_RIRP.store(drv.rirb.rp, Ordering::Relaxed);
}
