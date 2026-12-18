//! `igd try` on the machine: the half `trial.rs` cannot do without a board.
//!
//! The engine is pure, and asks its caller for the two things that do not belong in an
//! interrupt handler: the whole-picture copy, and anything that prints.  This is that
//! caller, and it owns six things and nothing else — the function and its window, one
//! message aimed at the core that ran the command, the memory, the graphics addresses
//! (found by reading entries, never by assuming a map), the caching type, and this
//! core's deadline, armed in its own timer, which is how the picture comes back with the
//! desktop not involved at all.
//!
//! # Locks
//!
//! One [`SpinLock`] holds the live trial, and every path that touches the trial takes it.
//! The pointer's state lock is the only other lock here and there is one rule between
//! them: `cursor` calls its driver with the pointer's lock held, and the driver takes the
//! run lock inside that, so the order is STATE then RUN and never the reverse.  Nothing
//! under the run lock takes a second lock, allocates, prints or waits for another core,
//! which is what [`trial::Held`] records one step at a time and a host check enforces.
//!
//! These locks raise the holder's interrupt mask, so no message and no deadline arrives
//! inside one; holders are bounded by a chunk of copy or a few register writes and none
//! of them sleeps.  The command's wait is *outside* the lock, in the shell's sleep, which
//! is what leaves the deadline free to end a trial whose command cannot be heard.
//!
//! Cost for anyone not running the command: one load per hook.

use super::ggtt::Ggtt;
use super::handover::{self, Regs};
use super::probe::{FbGeom, Gmadr};
use super::regs::Reg;
use super::trial::{self, Cfg, Mem, No, Setup, Space, Trial, Want};
use super::{check_device, glue, regs, DeviceCheck};
use crate::{cache, console, cpu, cursor, gfx, gpu, irq, paging, pci, task, timer, vfs};
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// How far apart to look when searching for a free run, in entries: 32 entries of 4 KiB
/// are 128 KiB of graphics space, the granularity a scan can afford.
const SAMPLE: usize = 32;
/// How many candidates one call will verify before refusing.  Each is checked entry by
/// entry, so this is the bound on the MMIO reads the search costs.
const TRIES: usize = 8;
/// The command's wait step, microseconds: how soon it notices the trial is over, and so
/// how long after the screen is back the report appears.  Not how the trial ends.
const STEP_US: u64 = 50_000;
/// Longer than the trial's own silence rule, by enough that a run which ended on its
/// deadline still gets a few vertical blanks to prove the surface came back.
const GRACE_US: u64 = 4_000_000;
/// The GGTT's entry granularity.
const PAGE_G: u64 = 4096;
/// A cursor surface's alignment (`trial::ALIGN`, 64 KiB) in entries: what the run for
/// the pointer image has to start on.  A picture only needs the 4 KB `PLANE_SURF` asks
/// for (Kaby Vol 2c Pt2 p.607), which is one entry.
const IMAGE_ALIGN: usize = (64 * 1024) as usize / PAGE_G as usize;

/// The live trial.  `None` between trials, which is what makes the hooks cheap.
static RUN: SpinLock<Option<Trial>> = SpinLock::new(None);
/// What a run could not safely give back, so that the next one is not built on memory
/// the display may still be reading.  Held across runs, and a run is refused while it is
/// not empty.
static HOLD: SpinLock<Option<Kept>> = SpinLock::new(None);
/// The function the trial is running on, as bus, device and function in one word.
static BDF: AtomicUsize = AtomicUsize::new(0);
/// Config offset of the MSI Message Control word, zero when there is no MSI capability.
static MSI_CTL: AtomicUsize = AtomicUsize::new(0);
/// BAR0 as a CPU address, so the two handlers need no argument of their own.
static BAR0: AtomicUsize = AtomicUsize::new(0);
/// The device id, for the report's first line.
static DEVICE: AtomicUsize = AtomicUsize::new(0);
/// The message: the core it was aimed at in the high half, its vector in the low.
static MESSAGE: AtomicUsize = AtomicUsize::new(0);
/// The pipe the trial adopted, so the end can read its live address unaided.
static PIPE: AtomicUsize = AtomicUsize::new(0);
/// The address the live surface has to hold before the command stops waiting.
static WANT_LIVE: AtomicU32 = AtomicU32::new(0);
/// The kernel's picture, so the frame hook can tell a flush of it from a flush of
/// something else.
static FB_BUS: AtomicU64 = AtomicU64::new(0);
/// The compositor's own buffer, cached, which is where the first fill reads from while
/// the desktop is running.  Zero when it has not seen a frame of the kernel's picture.
/// The pitch travels with it, written first and published by the address, so a band is
/// never read at a pitch older than the buffer it comes out of.
static SRC_BUS: AtomicU64 = AtomicU64::new(0);
static SRC_PITCH: AtomicU32 = AtomicU32::new(0);
/// The moment the firmware's state went back, for the cursor plane's fallback, and 0
/// before it does: one relaxed store per turn of the loop.
static RESTORED_AT: AtomicU64 = AtomicU64::new(0);

/// Whether a trial is installed.  This load is the whole cost of both hooks.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// The command asked for the trial to end, by ^C.
static ASKED: AtomicBool = AtomicBool::new(false);
/// Messages that arrived with nothing of ours pending, and of those the ones with no
/// request sitting in this core's local vector table either.
static STRAY: AtomicU64 = AtomicU64::new(0);
static LOST: AtomicU64 = AtomicU64::new(0);
/// Whether the pointer plane is ours, which the tail has to know and the frame hook must
/// not have to ask about.
static HANDOVER: AtomicBool = AtomicBool::new(false);
/// What the glue settled, for the report's lines.
static NOTES: SpinLock<Notes> = SpinLock::new(Notes::start());

/// What the glue found out about the machine, which the engine cannot know.
struct Notes {
    /// The caching type the trial's pictures read back as.
    cache: &'static str,
    /// Bytes in a `CLFLUSH` line, zero when there is no such instruction.
    clflush: usize,
    /// Page-table entries the search read before it took them.
    reads: usize,
    /// Candidate runs refused, at the map or at the end.
    refused_runs: usize,
    /// Messages with nothing of ours pending.
    stray: u64,
    /// The first fill: bytes, turns, and the worst single turn in microseconds.
    fill_bytes: u64,
    fill_turns: u64,
    fill_worst_us: u64,
}

impl Notes {
    const fn start() -> Notes {
        Notes {
            cache: "not remapped",
            clflush: 0,
            reads: 0,
            refused_runs: 0,
            stray: 0,
            fill_bytes: 0,
            fill_turns: 0,
            fill_worst_us: 0,
        }
    }
}

/// What the register window, rebuilt per call: one load, and the engine is never left
/// holding a reference across a wait.
fn window() -> regs::Mmio {
    // Safety: `BAR0` is only stored once `pci::map_window` has proved the window mapped
    // and the gate has read a live display through it.
    unsafe { regs::Mmio::new(BAR0.load(Ordering::Relaxed)) }
}

/// The graphics table, as the run search reads it.  One MMIO read, counted.
struct GgttRead;

impl glue::Entries for GgttRead {
    fn entry(&mut self, at: usize) -> u64 {
        window().read64(Ggtt::pte_off(at))
    }
}

// ---------------------------------------------------------------------------
// The engine's two other seams
// ---------------------------------------------------------------------------

/// The two config words the engine keeps: the command register and the MSI Message
/// Control, both through the one config bracket the rest of the kernel uses.
struct Config;

impl trial::Cfg for Config {
    /// Config 04h, read directly: the keep list is filled before the function is
    /// claimed, so this is the word the firmware left, which is the word the restore
    /// owes back.
    fn command(&mut self) -> u32 {
        let (bus, dev, func) = bdf();
        config(|cfg| u32::from(cfg.read16(bus, dev, func, 4)))
    }

    fn msi(&mut self) -> Option<(Reg, u32)> {
        let ctl = MSI_CTL.load(Ordering::Relaxed);
        if ctl == 0 {
            return None;
        }
        let (bus, dev, func) = bdf();
        Some((ctl as Reg, config(|cfg| u32::from(cfg.read16(bus, dev, func, ctl as u16)))))
    }

    fn write16(&mut self, off: Reg, value: u32) {
        let (bus, dev, func) = bdf();
        config(|cfg| cfg.write16(bus, dev, func, off as u16, value as u16));
    }
}

/// Bus, device and function of the display, as one word split three ways.
fn bdf() -> (u8, u8, u8) {
    let w = BDF.load(Ordering::Relaxed);
    ((w >> 16) as u8, (w >> 8) as u8, w as u8)
}

/// One bracket on the config window, the only one this module uses.
fn config<T>(what: impl FnOnce(&mut dyn pci::Config) -> T) -> T {
    pci::with_config(what)
}

/// The memory, as the engine's copy seam.  The addresses arrive with every call, which
/// is what lets the host test see what is copied where.
struct Ram;

impl Mem for Ram {
    /// Word for word, volatile, the shape of the compositor's own copy: the destination
    /// is write-combining and the volatile stops a compiler merging rows into one block
    /// whose arrival order nobody promised.  The source is always cached memory.
    fn copy(&mut self, dst: u64, src: u64, len: usize) {
        if len == 0 {
            return;
        }
        if len.is_multiple_of(4) {
            let to = core::ptr::with_exposed_provenance_mut::<u32>(dst as usize);
            let from = core::ptr::with_exposed_provenance::<u32>(src as usize);
            for i in 0..len / 4 {
                // Safety: both addresses are this module's own allocation, the kernel's
                // picture, or the compositor's buffer, and `len` is a row the engine
                // clipped to the picture's own size.
                unsafe { core::ptr::write_volatile(to.add(i), core::ptr::read_volatile(from.add(i))) };
            }
        } else {
            let to = core::ptr::with_exposed_provenance_mut::<u8>(dst as usize);
            let from = core::ptr::with_exposed_provenance::<u8>(src as usize);
            for i in 0..len {
                unsafe { core::ptr::write_volatile(to.add(i), core::ptr::read_volatile(from.add(i))) };
            }
        }
    }

    /// Write the lines back, for a reader the documents do not call coherent.
    fn clean(&mut self, addr: u64, len: usize) {
        cache::clflush(addr as usize, len);
    }

    fn zero(&mut self, dst: u64, len: usize) {
        if len.is_multiple_of(4) {
            let to = core::ptr::with_exposed_provenance_mut::<u32>(dst as usize);
            for i in 0..len / 4 {
                // Safety: as in `copy`.
                unsafe { core::ptr::write_volatile(to.add(i), 0) };
            }
        } else {
            let to = core::ptr::with_exposed_provenance_mut::<u8>(dst as usize);
            for i in 0..len {
                unsafe { core::ptr::write_volatile(to.add(i), 0) };
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The gate, and the run
// ---------------------------------------------------------------------------

/// Everything a run needs, or every reason there will not be one.
enum Gate {
    No(Vec<No>),
    Yes(Box<Ready>),
}

/// What the gate found, in the shape the steps want it.
struct Ready {
    want: Want,
    /// What the gate refused that concerns only the pointer, so `all` can drop that half
    /// and run the flips with the reason in the report.
    cursor_no: Vec<No>,
    found: trial::Found,
    fb: FbGeom,
    gmadr: Gmadr,
    device: u16,
}

/// Read the machine and decide.  Writes nothing, and returns every reason at once, so
/// one run of the command tells the whole story.
fn gate(want: Want) -> Gate {
    let Some(f) = pci::find_class(0x03).find(|f| f.bus == 0 && f.dev == 2 && f.func == 0 && f.vendor == 0x8086) else {
        // Nothing at 00:02.0 at all: the header has to say that too, rather than the
        // noughts it is left with until the gate gets that far.
        DEVICE.store(0xFFFF_FFFF, Ordering::Relaxed);
        return Gate::No(vec![No::Device(0xFFFF_FFFF)]);
    };
    let device = match check_device(f.vendor, f.device, f.class) {
        DeviceCheck::Ok(id) => id,
        DeviceCheck::NotGeminiLake(id) => {
            // The header and the reason under it have to name the same device, so the
            // id the gate read is stored before either line is written.
            DEVICE.store(u32::from(id) as usize, Ordering::Relaxed);
            return Gate::No(vec![No::Device(u32::from(id))]);
        }
        DeviceCheck::None => {
            DEVICE.store(0xFFFF_FFFF, Ordering::Relaxed);
            return Gate::No(vec![No::Device(0xFFFF_FFFF)]);
        }
    };
    // BAR0 has to be the 16 MB aperture the notes describe, because the trial reaches
    // the graphics page table through its last 8 MB.
    let bar = &f.bars[0];
    if !bar.memory() || !bar.assigned() || bar.size < 0x100_0000 {
        return Gate::No(vec![No::Dead]);
    }
    if !pci::map_window(bar.addr, bar.size) {
        return Gate::No(vec![No::Dead]);
    }
    let Some(gmadr) = f
        .bars
        .get(2)
        .filter(|b| b.memory() && b.assigned() && b.size != 0)
        .map(|b| Gmadr { base: b.addr, size: b.size })
    else {
        return Gate::No(vec![No::NoGmadr]);
    };
    let Some(fb) = console_fb() else {
        return Gate::No(vec![No::Size("the kernel has no 32-bit picture attached".to_string())]);
    };
    // The one thing the gate cannot express as a register value: a picture the
    // compositor keeps byte-swapped would need the swap in the trial's own copy, and a
    // copy that swaps is not the copy the report claims to have measured.
    let swap = console::framebuffer().swap_rb;
    BAR0.store(bar.addr as usize, Ordering::Relaxed);
    BDF.store((usize::from(f.bus) << 16) | (usize::from(f.dev) << 8) | usize::from(f.func), Ordering::Relaxed);
    MSI_CTL.store(f.caps.msi.map_or(0, |m| usize::from(m.offset) + 2), Ordering::Relaxed);
    DEVICE.store(device as usize, Ordering::Relaxed);
    let (refusals, found) = Trial::gate(&mut window(), device, &fb, &gmadr, want);
    let refusals: Vec<No> = refusals.into_iter().chain(swap.then_some(No::Swap)).collect();
    let (stop, half) = split(want, refusals);
    match (stop.is_empty(), found) {
        (true, Some(found)) => Gate::Yes(Box::new(Ready { want, cursor_no: half, found, fb, gmadr, device })),
        _ => Gate::No(stop),
    }
}

/// The kernel's picture as the gate wants it: under the identity map the physical base
/// is also the address the CPU uses and the one a bus master would be given.
fn console_fb() -> Option<FbGeom> {
    let fb = console::framebuffer();
    // The kernel's picture is 32 bits per pixel by construction (`framebuffer.rs`,
    // `DEPTH`), so the size and the pitch are what say there is one at all.
    (fb.width != 0
        && fb.height != 0
        && fb.pitch >= fb.width * 4
        && fb.size as u64 >= u64::from(fb.pitch) * u64::from(fb.height))
        .then_some(FbGeom {
        addr: fb.base as u64,
        width: fb.width as u16,
        height: fb.height as u16,
        stride: fb.pitch,
    })
}

// ---------------------------------------------------------------------------
// What a run takes, and how it gives it back
// ---------------------------------------------------------------------------

/// What a run borrowed.  Every way out hands this to [`glue::undo`] through
/// [`Real`], which is where the order and the ownership are settled.
struct Taken {
    /// The trial's two pictures.  Two because one cannot be both on the screen and
    /// being written, which is the whole reason flips exist.
    back: [Option<task::Contiguous>; 2],
    image: Option<task::Contiguous>,
    /// Whether each picture's mapping says write-combining now.
    combined: [bool; 2],
    /// The same blocks' bus addresses and runs, which the report prints whether or not
    /// the blocks themselves are still here to be asked.
    back_bus: [u64; 2],
    image_bus: u64,
    back_ggtt: [u32; 2],
    back_pages: usize,
    image_ggtt: u32,
    image_pages: usize,
}

impl Taken {
    fn empty() -> Taken {
        Taken {
            back: [None, None],
            image: None,
            combined: [false; 2],
            back_bus: [0; 2],
            image_bus: 0,
            back_ggtt: [0; 2],
            back_pages: 0,
            image_ggtt: 0,
            image_pages: 0,
        }
    }
}

/// What a run kept because giving it back would have cost the screen.  Nothing here
/// ever frees these blocks: the only proof that the display has stopped reading a page
/// is the live surface saying the firmware's picture is back, and a run that never got
/// that proof cannot have it.
struct Kept {
    back: [Option<task::Contiguous>; 2],
    image: Option<task::Contiguous>,
}

/// The trial between the steps that build it and the step that installs it, so no
/// long-lived lock holds a `Trial` across a step boundary.
static READY: SpinLock<Option<Trial>> = SpinLock::new(None);
/// The same slot, after the tail has given the run lock back: the report and the
/// translations come down from there.
static REPORT: SpinLock<Option<Trial>> = SpinLock::new(None);
/// The function claim and the message, owned by the ledger rather than by a frame, so a
/// refusal three steps later can still give them back.
static CLAIM: SpinLock<Option<pci::Claim>> = SpinLock::new(None);
static MSI: SpinLock<Option<(usize, pci::Message)>> = SpinLock::new(None);

/// The machine as the tail sees it: the blocks it can hand over, and the text it can
/// add to.  Every method is one fact, and the order is `glue::undo`'s, not here.
struct Real<'a> {
    taken: &'a mut Taken,
    text: &'a mut String,
}

impl glue::Machine for Real<'_> {
    /// Out of the run lock first, and only then the writes: the restore is MMIO and
    /// config space, and the config window is behind a lock this one must not nest.
    fn display_back(&mut self) {
        RUNNING.store(false, Ordering::Release);
        if RESTORED_AT.load(Ordering::Relaxed) == 0 {
            RESTORED_AT.store(now(), Ordering::Relaxed);
        }
        SRC_BUS.store(0, Ordering::Relaxed);
        let mut t = RUN.lock().take();
        if let Some(mut t) = t.take() {
            if t.phase != trial::Phase::Restored && t.phase != trial::Phase::Done {
                t.restore(&mut window());
            }
            t.restore_pci(&mut Config);
            *REPORT.lock() = Some(t);
        }
    }

    /// The pointer goes back once the display is the firmware's again, so the repaint
    /// lands on the picture the user was looking at.
    fn cursor_back(&mut self) {
        if HANDOVER.swap(false, Ordering::AcqRel) {
            cursor::give_plane_back();
        }
    }

    fn guard_off(&mut self) {
        timer::guard_off();
    }

    fn msi_off(&mut self) {
        if let (Some(f), Some((core, message))) = (display(), MSI.lock().take()) {
            let _ = pci::disable_msi(f, core, message);
        }
        MESSAGE.store(0, Ordering::Relaxed);
    }

    fn claim_off(&mut self) {
        if let Some(claim) = CLAIM.lock().take() {
            pci::release(&claim);
        }
    }

    /// Down on proof, which is the live address, or on the stronger proof that nothing
    /// was ever flipped to them because the trial was never armed — and then from the
    /// ready slot, not the report's.  Without one of the two the entries stay up.
    fn entries_down(&mut self, how: glue::Descent) -> bool {
        let slot = match how.from {
            glue::Slot::Report => &REPORT,
            glue::Slot::Ready => &READY,
        };
        let Some(mut t) = slot.lock().take() else {
            // Nothing of ours is in there, so nothing of ours is left up.  The one case
            // that is not true is the run `one()` already took out of the slot to print
            // it, and its entries went down before the report.
            return true;
        };
        let ok = if how.direct {
            // Nothing was ever armed, so no plane can be reading these pages and the
            // words go back without a proof.
            t.put_back_maps(&mut window())
        } else {
            // Two proofs that the display is the firmware's again: the live surface,
            // and for a run that used the cursor plane the register that says what it
            // is scanning (Broxton Vol 7 p.68: the base is read-only, so the base
            // going back proves only that we wrote it).
            let cleared = pointer_cleared(&t, now());
            t.finish(&mut window(), live_surface(), cleared)
        };
        // Back into the slot it came out of, so the report can still read it and so a
        // trial that was never armed never turns up in the report's place.
        *slot.lock() = Some(t);
        ok
    }

    /// Cached again before the pages go anywhere near the heap, and the lines the plane
    /// may have left behind are cleaned on the way out.
    fn caching_back(&mut self, n: usize) -> bool {
        if !self.taken.combined[n] {
            return true;
        }
        let Some(block) = self.taken.back[n].as_ref() else { return true };
        clean_range(block.base() as usize, block.len() as usize);
        let ok = remap(block, paging::Prot::RAM).is_ok();
        self.taken.combined[n] = !ok;
        ok
    }

    /// Dropped here and nowhere else: the caching type went back first, and the entries
    /// came down before that.
    fn hand_over(&mut self, owner: glue::Owner) {
        let back = [self.taken.back[0].take(), self.taken.back[1].take()];
        let image = self.taken.image.take();
        match owner {
            glue::Owner::Heap => drop((back, image)),
            glue::Owner::Held => {
                // Out of the lock into here, and whatever was already in here must not
                // be dropped: dropping a `Contiguous` is a free, and these are the pages
                // the display may still be scanning.  The gate refuses a run while
                // anything is held, so normally there is nothing to forget.
                let old = (*HOLD.lock()).replace(Kept { back, image });
                core::mem::forget(old);
            }
        }
    }

    fn say(&mut self, text: &str) {
        self.text.push_str(text);
    }
}

/// Give back everything a run took, in the order the ledger says, and say who owns the
/// pictures afterwards.  Called with no lock held, from every way out.
fn undo(taken: &mut Taken, log: &mut trial::Ledger, text: &mut String) -> glue::Owner {
    // Whether the trial ever reached the device, which decides both where it is and
    // whether its entries need a proof to come down.  Read before the drain.
    let armed = glue::armed(log);
    glue::undo(&mut Real { taken, text }, log, armed)
}

/// Change one block's caching type, remember what it reads back as, and keep what the
/// kernel said when it would not.
fn remap(block: &task::Contiguous, prot: paging::Prot) -> Result<(), No> {
    match paging::set_cache((block.base(), block.base() + block.len()), prot) {
        Ok(c) => {
            NOTES.lock().cache = cache_name(c);
            Ok(())
        }
        Err(e) => {
            NOTES.lock().cache = "the kernel refused to change the type, so the picture stayed as the heap left it";
            Err(No::CacheType(format!("{e:?}")))
        }
    }
}

/// `CLFLUSH` a range in 256 KiB pieces, interrupts on: the lines holding the heap's own
/// writes may be in another core's private cache and only a flush reaches those.
/// `WBINVD` reaches them too and is not used, because it holds interrupts off across the
/// whole processor for the duration (Intel SDM Vol 2B) and this runs on a desktop core.
fn clean_range(base: usize, len: usize) {
    const PIECE: usize = 256 * 1024;
    let mut at = 0;
    while at < len {
        let n = PIECE.min(len - at);
        cache::clflush(base + at, n);
        at += n;
    }
}

/// The first entry a run may consider: above the aperture the firmware gave the
/// kernel's picture, plus a margin.  The entries at the bottom of the GGTT are the
/// aperture's own translation, and the firmware's memory lies behind them.
fn first_entry(gmadr: &Gmadr) -> usize {
    usize::try_from(gmadr.size / PAGE_G).unwrap_or(regs::GGTT_PTE_COUNT / 2).saturating_add(16).min(regs::GGTT_PTE_COUNT - 1)
}

/// A caching type, in the words the report prints.
fn cache_name(c: paging::Cache) -> &'static str {
    use paging::Cache::*;
    match c {
        WriteBack => "write-back",
        WriteThrough => "write-through",
        UncachedMinus => "uncached, the processor's usual order",
        Uncached => "uncached, strongly ordered",
        WriteCombine => "write-combining",
    }
}

/// Microseconds, which is the unit the engine keeps time in.
fn now() -> u64 {
    timer::ticks_to_us(timer::now())
}

// ---------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------

/// What a command lends the trial: a way to print, and the shell's own wait.  One trait
/// rather than two closures, because both need the shell's context and Rust is right
/// that two callers cannot own it at once.
pub trait Pump {
    /// Print this, where the command's output goes.
    fn say(&mut self, text: &str);
    /// Wait until the clock reaches this reading.  The command is not what ends a trial
    /// — the timer interrupt is — so this is only how often the command looks to see
    /// whether it is over, and the only place printing belongs.
    fn sleep_to(&mut self, until: u64);
}

/// Run the trial.  The return is the command's status: 0 for a run that ended on its own
/// terms, 1 for any refusal.  Everything printed is built here, once, after the trial
/// has been given back, because the report's first line is the machine's name.
pub fn run(want: Want, pump: &mut dyn Pump) -> i32 {
    // A previous run's ^C, its counts and its notes must not carry into this one.
    ASKED.store(false, Ordering::Relaxed);
    STRAY.store(0, Ordering::Relaxed);
    LOST.store(0, Ordering::Relaxed);
    HANDOVER.store(false, Ordering::Relaxed);
    SRC_BUS.store(0, Ordering::Relaxed);
    SRC_PITCH.store(0, Ordering::Relaxed);
    WANT_LIVE.store(0, Ordering::Relaxed);
    *REPORT.lock() = None;
    *READY.lock() = None;
    *NOTES.lock() = Notes::start();
    let mut text = String::new();
    let rc = match gate(want) {
        Gate::No(no) => {
            header(&mut text, want, DEVICE.load(Ordering::Relaxed) as u16);
            refuse(&mut text, &no, &[], false);
            1
        }
        // What the gate read is worth printing even when an earlier run's pages are
        // still held, so the refusal is said after the gate and not before it.
        Gate::Yes(ready) => match glue::second_run(HOLD.lock().is_some()) {
            Some(no) => {
                header(&mut text, ready.want, ready.device);
                refuse(&mut text, &[no], &[], false);
                1
            }
            None => one(*ready, &mut text, pump),
        },
    };
    // One file, whether the trial ran or refused: what was refused is the more useful
    // record, and the report has to outlive the terminal it was typed into.
    match vfs::with(|v| v.save("igd-try.log", text.as_bytes())) {
        Some(Ok(())) => text.push_str(&format!("saved as {}/igd-try.log\n", vfs::SYSTEM_DIR)),
        Some(Err(e)) => text.push_str(&format!("igd-try.log was not saved: {}\n", e.text())),
        None => text.push_str("igd-try.log was not saved: no file system\n"),
    }
    pump.say(&text);
    rc
}

/// The report's first line: the device the gate found, as the gate found it.
fn header(text: &mut String, want: Want, device: u16) {
    text.push_str(&format!("=== igd try: 0000:00:02.0 (8086:{device:04x}) {} for {} s ===\n", want.name(), want.seconds));
}

/// Every reason at once, which is what one run of the command should tell you, and next
/// to it the half that was refused while the rest of the run went ahead.
fn refuse(text: &mut String, no: &[No], half: &[No], wrote: bool) {
    if !no.is_empty() {
        text.push_str(glue::refusal_speech(wrote));
        for n in no {
            text.push_str(&format!("  - {}\n", n.text()));
        }
    }
    for n in half {
        text.push_str(&format!("pointer half refused, the rest runs: {}\n", n.text()));
    }
}

/// Every refusal the gate listed, with the whole run refused or only the pointer half.
/// `is_cursor_only` says which, and the split happens here rather than in the gate so
/// the gate keeps saying everything it saw.
fn split(want: Want, no: Vec<No>) -> (Vec<No>, Vec<No>) {
    if !want.cursor || !want.flip {
        return (no, Vec::new());
    }
    let (run, half): (Vec<No>, Vec<No>) = no.into_iter().partition(trial::is_cursor_only);
    (run, half)
}

/// One trial, from a gate that passed to a report that is written.  The steps are the
/// table's, the tail is [`undo`] plus the report, and no path in here holds two locks,
/// allocates, prints or waits for another core inside the run lock.
fn one(ready: Ready, text: &mut String, pump: &mut dyn Pump) -> i32 {
    // The half the gate could not run, if the other half can: a cursor watermark naming
    // no blocks is likely on a machine whose firmware shows no pointer, and the flips
    // are worth trying anyway.  `cursor` on its own stays a refusal.
    let mut want = ready.want;
    let mut half: Vec<No> = Vec::new();
    if want.cursor && want.flip && !ready.cursor_no.is_empty() {
        want.cursor = false;
        half.push(ready.cursor_no[0].clone());
    }
    let ready = Ready { want, ..ready };
    header(text, want, ready.device);
    let mut log = trial::Ledger::default();
    let mut taken = Taken::empty();
    if let Err(no) = bring_up(&ready, &mut log, &mut taken) {
        // The ledger says how far the walk got, and `Map` is the step that writes
        // entries: from there on, something was written and given back.
        refuse(text, &[no], &half, glue::wrote_entries(&log));
        undo(&mut taken, &mut log, text);
        *READY.lock() = None;
        return 1;
    }
    let mut rows = glue::band_rows(ready.found.stride, false);
    // How long to sleep after this turn: a band's own pause while filling, the loop's
    // step at every other moment.
    let mut sleep_us = STEP_US;
    let mut armed = false;
    let mut pci_armed = false;
    let mut gave_up = true;
    loop {
        let at = now();
        // One turn: arm once, notice a ^C, ask for the next band, ask whether a frame is
        // owed, decide about the wait.  Nothing here copies or writes config space.
        let step = with(|t| {
            if !armed {
                t.run_started_at(at);
                t.arm_mmio(&mut window());
                armed = true;
            }
            if ASKED.load(Ordering::Relaxed) {
                t.end_by(trial::Ended::Asked, &mut window());
            }
            let src = SRC_BUS.load(Ordering::Acquire);
            let band = match t.need {
                trial::Need::CopyAll => {
                    let rows = rows.min(glue::band_rows(t.found.stride, src != 0));
                    t.prime_ask(rows, src, SRC_PITCH.load(Ordering::Acquire))
                }
                _ => None,
            };
            let owed = t.phase == trial::Phase::Running && t.flush_owed();
            let deadline = t.deadline_us;
            arm_guard(t, at);
            (t.phase, band, owed, deadline, t.stopped(), t.phase == trial::Phase::Restored)
        });
        if armed && !pci_armed {
            // The two config words, outside the run lock, because the config window is
            // behind a lock the run lock must not nest and a handler may not take it.
            with(|t| t.arm_pci(&mut Config));
            pci_armed = true;
        }
        let Some((phase, band, owed, deadline, stopped, restored)) = step else {
            // The trial is gone, which only the tail can do, so this is the end.
            break;
        };
        // The band, copied with no lock held and with the trial's own grain: a turn that
        // cost more than the limit halves the next one.
        if let Some(band) = band {
            // The copy stays off the line the scanner is on: the pipe-base word
            // (0x70000) holds that line — one read, no wait, because the value
            // moves with the picture — and when the band it names overlaps the
            // band about to be written the scanner would be reading a row the
            // copy is putting down, so this turn copies nothing and asks for
            // the same band again.
            let line = handover::scanline(&mut window(), PIPE.load(Ordering::Relaxed) as u8);
            if glue::band_off_scan(&band, line, glue::SCAN_MARGIN) {
                // The claim is what keeps a second copy from starting in the middle of
                // this one: the copy runs with no lock held, and the compositor's thread
                // can be asked for a whole-desktop picture at any moment inside it.
                let began = timer::now();
                copy_band(&mut Ram, band);
                let us = timer::ticks_to_us(timer::now().wrapping_sub(began));
                rows = glue::next_rows(band.rows, us, glue::BAND_US);
                let mut notes = NOTES.lock();
                notes.fill_bytes += band.rows * u64::from(band.pitch);
                notes.fill_turns += 1;
                notes.fill_worst_us = notes.fill_worst_us.max(us);
                drop(notes);
                with(|t| t.banded(&mut window(), band));
                // The fill then gives the processor back for as long as the band took,
                // which is what keeps a whole-picture read at about half a core.  Without
                // it a 19 MiB read costs the compositor every moment of 127 turns, and at
                // 2.1 ns a byte a band of 68 rows costs more than that.
                sleep_us = us + glue::fill_pause(us);
            }
        }
        if owed {
            flush_owed();
        }
        // The end: the live surface holding the firmware's picture, and the pointer
        // plane off the trial's image, are the proofs.  The grace time is only for a
        // run that never gets them, and it says so in the report.
        if restored && RESTORED_AT.load(Ordering::Relaxed) == 0 {
            RESTORED_AT.store(at, Ordering::Relaxed);
        }
        let back = restored
            && live_surface() == WANT_LIVE.load(Ordering::Relaxed)

            // No trial in the run lock means nothing of ours is up, which is the
            // same answer as a plane that has provably stopped reading it.
            && with(|t| pointer_cleared(t, at)).unwrap_or(true);
        if phase == trial::Phase::Done || (stopped && glue::wait_over(at, deadline, back, GRACE_US)) {
            gave_up = !back;
            break;
        }
        // Always a step's worth into the future: the guard, not this loop, is what
        // ends a run that cannot be heard.
        pump.sleep_to(timer::us_to_ticks(at.saturating_add(sleep_us)));
        sleep_us = STEP_US;
    }
    // The tail: everything the steps borrowed, then the report.  No lock is held across
    // any of it.
    let owner = undo(&mut taken, &mut log, text);
    // The engine's own lines, from whichever slot the tail left the trial in: an armed
    // run's is in the report's, one refused after the map is still in the ready slot.
    let trial = REPORT.lock().take().or_else(|| READY.lock().take());
    if let Some(t) = trial {
        let _ = t.report(text, ready.device, &extras(&taken, ready.found.stride, t.tally.stuck));
    }
    *REPORT.lock() = None;
    *READY.lock() = None;
    if owner == glue::Owner::Held {
        text.push_str("the trial's pages were kept out of the heap rather than risk a screen drawn on them\n");
    }
    if gave_up {
        text.push_str(
            "the wait ended on the grace time, not on the live surface: the picture the screen \
             shows is the firmware's, but this run never saw it arrive\n",
        );
    }
    if owner == glue::Owner::Heap && !gave_up {
        0
    } else {
        1
    }
}

/// The ten steps of a run, one call each.  The order and the ledger are [`glue::take`]'s,
/// so a step has no way to move on without being noted, and no way to be skipped but the
/// one `glue::wanted` gives.  The only device writes before the arm are the graphics
/// entries, and nothing is flipped to them, so no plane can be scanning them.
struct Builder<'a> {
    ready: &'a Ready,
    taken: &'a mut Taken,
}

impl glue::Steps for Builder<'_> {
    fn at(&mut self, step: trial::Step) -> Result<(), No> {
        let ready = self.ready;
        let taken = &mut self.taken;
        let want = ready.want;
        let bytes = u64::from(ready.found.stride) * u64::from(ready.found.height);
        let image_bytes = u64::from(trial::BOX) * u64::from(trial::BOX) * 4;
        let pages = bytes.div_ceil(PAGE_G) as usize;
        let image_pages = (image_bytes / PAGE_G) as usize;
        match step {
            // Three contiguous blocks: two pictures and the pointer's image, so the
            // number a GGTT entry wants and the number a copy reads are the same.
            trial::Step::Pages => {
                taken.back_pages = pages;
                taken.image_pages = image_pages;
                if want.flip {
                    for slot in 0..2 {
                        let b = task::Contiguous::new(bytes).ok_or(No::NoMemory(bytes))?;
                        taken.back_bus[slot] = b.base();
                        taken.back[slot] = Some(b);
                    }
                }
                let image = task::Contiguous::new(image_bytes).ok_or(No::NoMemory(image_bytes))?;
                taken.image_bus = image.base();
                taken.image = Some(image);
                taken.combined = [false; 2];
                let line = cache::clflush_line();
                NOTES.lock().clflush = line;
                if want.cursor && line == 0 {
                    return Err(No::NoClflush);
                }
            }
            // Write-combining before the pictures are anything else, and the heap's
            // dirty lines gone before the plane can read a byte through the new type.
            // A refusal ends the run: cached pixels in front of a reader that does not
            // look in the cache are a screen of stale lines.  What this step already
            // remapped is put back by the tail, which asks about caching whoever it was
            // the run died at.
            trial::Step::Cache => {
                // `glue::wanted` keeps a run that maps no picture out of this step
                // altogether; nothing here may skip it and leave the ledger where it is.
                for slot in 0..2 {
                    let block = taken.back[slot].as_ref().ok_or(No::NoMemory(0))?;
                    taken.combined[slot] = remap(block, paging::Prot::FRAMEBUFFER).is_ok();
                    if !taken.combined[slot] {
                        return Err(No::CacheType("the remap refused".to_string()));
                    }
                    clean_range(block.base() as usize, block.len() as usize);
                }
            }
            // One search, three runs.  The second and third look below the first,
            // because a table with nothing mapped in it reads free from end to end and
            // would otherwise hand the same entries to all three.  The cursor image goes
            // first: it is the one that wants a wide boundary.
            trial::Step::Entries => {
                let mut table = GgttRead;
                let mut search = glue::Search::new(&mut table, first_entry(&ready.gmadr), regs::GGTT_PTE_COUNT, SAMPLE, TRIES);
                let image = search.run(image_pages, IMAGE_ALIGN);
                // Zero for a run a pointer-only trial never asked for.
                let runs = if want.flip { [search.run(pages, 1), search.run(pages, 1)] } else { [Some(0), Some(0)] };
                let (reads, refused_runs) = (search.reads, search.refused);
                let (Some(image), Some(first), Some(second)) = (image, runs[0], runs[1]) else {
                    let mut notes = NOTES.lock();
                    (notes.reads, notes.refused_runs) = (reads, refused_runs);
                    return Err(No::NoGgttHole(if want.flip { pages } else { image_pages }));
                };
                taken.image_ggtt = image;
                taken.back_ggtt = [first, second];
                let mut notes = NOTES.lock();
                (notes.reads, notes.refused_runs) = (reads, refused_runs);
            }
            // The schedule names every register the trial may write, and the keeps are
            // read before the first write: the rule the whole module is built on.  The
            // entries go on the list here, because they are the one write a restore
            // cannot be made safe while the plane might still be scanning.
            trial::Step::Keeps => {
                let msi_ctl = Config.msi().map(|(off, _)| off);
                let (keeps, plan) = Trial::schedule(&ready.found, want, msi_ctl);
                let setup = Setup {
                    fb_bus: ready.fb.addr,
                    back_bus: [taken.back_bus[0], taken.back_bus[1]],
                    image_bus: taken.image_bus,
                    back_ggtt: taken.back_ggtt,
                    back_pages: taken.back_pages,
                    image_ggtt: taken.image_ggtt,
                    image_pages: taken.image_pages,
                };
                let mut t = Trial::new(want, ready.found, setup, keeps, plan, now());
                if want.flip {
                    for slot in 0..2 {
                        for i in 0..taken.back_pages {
                            t.add_keep(Space::Map, Ggtt::pte_off(Ggtt::entry_of(taken.back_ggtt[slot]) + i), trial::RANK_MAP);
                        }
                    }
                }
                for i in 0..taken.image_pages {
                    t.add_keep(Space::Map, Ggtt::pte_off(Ggtt::entry_of(taken.image_ggtt) + i), trial::RANK_MAP);
                }
                t.read_keeps(&mut window(), &mut Config);
                *READY.lock() = Some(t);
            }
            trial::Step::Map => {
                let t = READY.lock().take().ok_or(No::Interrupted)?;
                let mut gtt = Ggtt::new();
                let mut plan: [(u32, u64, usize); 3] = [(taken.image_ggtt, taken.image_bus, taken.image_pages), (0, 0, 0), (0, 0, 0)];
                if want.flip {
                    for slot in 0..2 {
                        plan[slot + 1] = (taken.back_ggtt[slot], taken.back_bus[slot], taken.back_pages);
                    }
                }
                let bad = plan
                    .iter()
                    .filter(|p| p.2 != 0)
                    .fold(false, |bad, (ggtt, base, count)| bad | gtt.map(&mut window(), *ggtt, *base, *count).is_err());
                if bad {
                    // Back in the ready slot and out: the entries that took a write go
                    // down in the tail, which is the one place that decides what proves
                    // they may come down and what the pages are worth afterwards.
                    *READY.lock() = Some(t);
                    return Err(No::NoGgttHole(0));
                }
                *READY.lock() = Some(t);
            }
            trial::Step::Claim => {
                // Memory decode and mastering on, INTx silenced.  The command register
                // was kept before this, so the word `restore_pci` gives back is the one
                // the firmware left.
                let f = display().ok_or(No::Dead)?;
                *CLAIM.lock() = Some(pci::claim(f).ok_or(No::Interrupted)?);
            }
            trial::Step::Msi => {
                let f = display().ok_or(No::Dead)?;
                let core = cpu::core_id();
                // One message, aimed at this core: the trial's clock, its deadline and
                // its lock all live here, so no message is answered by an inter-processor
                // interrupt and no other core ever spins on the lock.
                let m = pci::enable_msi(f, core, irq::x86::Handler::Entry(on_message, 0)).ok_or(No::NoInterrupt)?;
                MESSAGE.store((core << 8) | usize::from(m.vector()), Ordering::Release);
                *MSI.lock() = Some((core, m));
            }
            trial::Step::Guard => {
                // The hard deadline, armed before anything is written and taken down
                // after the last restore.  A core whose guard another driver holds is a
                // core this trial cannot be trusted on.
                if !timer::guard_arm(timer::us_to_ticks(now() + 1_000_000), on_guard) {
                    return Err(No::NoGuard);
                }
            }
            trial::Step::Plane => {
                // The pointer, if the cursor half is still on: taking it is what stops
                // the CPU drawing the box the plane is about to draw.  This is the one
                // step that holds the pointer's lock, and the driver calls below it take
                // the run lock inside that — STATE then RUN, never the reverse.
                let mut img = None;
                if trial_wants_cursor() {
                    if cursor::take_plane(&DRIVER) {
                        HANDOVER.store(true, Ordering::Release);
                        img = image_of(cursor::plane());
                    } else {
                        // Refuse the half and not the run: the flips do not need the
                        // pointer, and the reason belongs in the report either way.
                        if let Some(mut t) = READY.lock().take() {
                            t.cursor_refused = Some(No::PlaneBusy);
                            t.want.cursor = false;
                            *READY.lock() = Some(t);
                        }
                    }
                }
                if let (Some(img), Some(mut t)) = (img, READY.lock().take()) {
                    // The image goes in before the plane is enabled: a cursor enabled
                    // over the heap's zeroes is an invisible pointer until somebody
                    // changes its shape.
                    t.prime_cursor(&mut Ram, img);
                    *READY.lock() = Some(t);
                }
            }
            trial::Step::Arm => {
                let mut t = READY.lock().take().ok_or(No::Interrupted)?;
                PIPE.store(usize::from(t.found.pipe), Ordering::Relaxed);
                WANT_LIVE.store(t.found.kernel_ggtt, Ordering::Relaxed);
                FB_BUS.store(ready.fb.addr, Ordering::Relaxed);
                // The run's clock begins here, and nowhere earlier: the bound on
                // getting the first frame up counts from the plan being put on the
                // machine, not from the pages being allocated.
                t.run_started_at(now());
                RESTORED_AT.store(0, Ordering::Relaxed);
                RUNNING.store(true, Ordering::Release);
                *RUN.lock() = Some(t);
            }
        }
        Ok(())
    }
}

/// Walk the ten steps for one run.
fn bring_up(ready: &Ready, log: &mut trial::Ledger, taken: &mut Taken) -> Result<(), No> {
    glue::take(&mut Builder { ready, taken }, log, ready.want)
}

/// Move one band of the first fill, with no lock held and no register touched.  The two
/// pitches differ when the read is from the compositor's buffer, whose width is its own.
fn copy_band(m: &mut impl trial::Mem, band: trial::Band) {
    for row in band.first..band.first + band.rows {
        m.copy(band.dst + row * u64::from(band.pitch), band.src + row * u64::from(band.src_pitch), band.pitch as usize);
    }
}

/// The function the steps claim and release: the same lookup the gate made, on the table
/// boot filled and never rewrites.
fn display() -> Option<&'static pci::Function> {
    pci::find_class(0x03).find(|f| f.bus == 0 && f.dev == 2 && f.func == 0 && f.vendor == 0x8086)
}

/// Say `stop`: the trial ends on the next vertical blank, through the same path a time
/// limit takes.  The command's thread does the rest, so the handler that watches for ^C
/// has only to set this.
pub fn stop() {
    ASKED.store(true, Ordering::Relaxed);
}

/// Whether the trial in the ready slot still wants the cursor, for the plane step.
fn trial_wants_cursor() -> bool {
    READY.lock().as_ref().is_some_and(|t| t.want.cursor)
}

/// What the pointer plane is scanning (Broxton Vol 7 p.68: `CURSURFLIVE` is read-only,
/// so it says what the scanner took rather than what was asked for).  Read from the pipe
/// the trial was armed on, which is the firmware's own pipe again by the time it is asked.
fn cursurlive() -> u32 {
    let pipe = PIPE.load(Ordering::Relaxed) as u32;
    window().read(regs::pipe_base(pipe as u8) + regs::CURSURFLIVE)
}

/// Whether the trial's pages have stopped being the pointer plane's picture: the register
/// says elsewhere, or two frame times have gone by since the firmware's state went back.
/// The time is the fallback the brief asks for, because the register's name comes from
/// the Kaby table and a reading that never moves may be the wrong register; what stops
/// the plane is the disable the restore wrote, and that takes on the next vblank.  The
/// rule is `glue::pointer_back`, so a host check can put a plane that answers nothing
/// at all in its place and get the refusal it should.  The frame time is the trial's
/// own measured vblank, so two frames are two frames (about 40 ms at 50 Hz), not two
/// seconds of a start bound.
fn pointer_cleared(t: &Trial, at: u64) -> bool {
    glue::pointer_back(glue::Pointer {
        wanted: t.ever_showing,
        live: Some(cursurlive()),
        ours: t.setup.image_ggtt,
        since_restore_us: at.saturating_sub(RESTORED_AT.load(Ordering::Relaxed)),
        frame_us: t.frame_us(),
    })
}

/// `PLANE_SURFLIVE` for the adopted pipe: the address the display is reading now, which
/// is the only evidence that the flip back landed (Kaby Vol 2c Pt2 p.611).  Read once a
/// turn of the command's wait, and never on a running path.
fn live_surface() -> u32 {
    let pipe = PIPE.load(Ordering::Relaxed) as u8;
    (u64::from(window().read(regs::plane_base(pipe, 1) + regs::PLANE_SURFLIVE_REG)) & regs::GGTT_PTE_ADDR_MASK) as u32
}

/// Point this core's timer at the next moment the engine has to be looked at.  The
/// engine's own deadline is the trial's end; what the hardware gets is the earlier of
/// that and one step, and the guard is the reason a run cannot be lost.
fn arm_guard(t: &Trial, at_us: u64) {
    let next = t.next_alarm_us(at_us);
    timer::guard_arm(timer::us_to_ticks(next), on_guard);
}

/// The timer interrupt's entry, and the only thing that ends a trial whose desktop has
/// stopped answering.  It takes the run lock, which nothing holds for more than a
/// handful of register writes, and gives the state back from there.
fn on_guard() {
    let at = now();
    with(|t| {
        t.on_alarm(&mut window(), at);
        if !t.stopped() {
            arm_guard(t, at);
        }
    });
}

/// The display's message.  Reading and acknowledging the device is the engine's job;
/// what is left here is the check that the message was worth answering at all, and the
/// deadline the run just moved.
fn on_message(_cookie: usize) {
    let at = now();
    let answer = with(|t| {
        let before = t.tally.vblanks + t.tally.underruns + t.tally.flips;
        let need = t.on_message(&mut window(), at);
        if !t.stopped() {
            arm_guard(t, at);
        }
        (need, t.tally.vblanks + t.tally.underruns + t.tally.flips == before)
    });
    let Some((_need, quiet)) = answer else {
        STRAY.fetch_add(1, Ordering::Relaxed);
        let mut notes = NOTES.lock();
        notes.stray += 1;
        drop(notes);
        return;
    };
    if quiet {
        // Nothing of ours was pending.  A request that is not in this core's local
        // vector table and an event that was not set is a message that went missing on
        // the bus, which is the trial's second reason to distrust a silent run.  The
        // silence rule is what acts on it; counting is all a handler can do, and it
        // counts from a relaxed word rather than the notes' lock.
        STRAY.fetch_add(1, Ordering::Relaxed);
        if !requested() {
            LOST.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Whether this core's local APIC is holding the trial's vector right now.
fn requested() -> bool {
    let word = MESSAGE.load(Ordering::Relaxed);
    if word == 0 {
        return false;
    }
    let vector = word & 0xFF;
    let mut lines = [0u32; irq::x86::LINES / 32];
    irq::x86::pending(&mut lines);
    lines[vector / 32] >> (vector % 32) & 1 != 0
}

// ---------------------------------------------------------------------------
// The two hooks the rest of the kernel uses
// ---------------------------------------------------------------------------

/// Whether a flush of this picture is the trial's business, which is the compositor's
/// cheap question: two loads of this core's own lines, and the answer is no for anyone
/// who did not type the command.  The address is checked as well as the flag so a flush
/// aimed at some other surface cannot be mistaken for the desktop's.
pub fn watching(target: usize) -> bool {
    RUNNING.load(Ordering::Acquire) && target as u64 == FB_BUS.load(Ordering::Acquire)
}

/// A frame the compositor flushed at the kernel's picture, with the time its own copy
/// took and the cached buffer the boxes came out of: ask under the run lock, copy outside
/// it, write the one register under the lock again — which the engine refuses if the trial
/// ended during the copy.  Nothing is copied inside the lock, which is what lets a frame
/// carry a trial without the trial's cost becoming an interrupt-off region.
///
/// The buffer is remembered because it is the only cached copy of the whole desktop there
/// is, and the first fill reads it rather than the write-combining picture.  Cost on a
/// machine not running a trial: one atomic load.
pub fn frame(target: usize, src: usize, src_stride: usize, rects: &[(i32, i32, i32, i32)], plain_us: u64) {
    if !watching(target) {
        return;
    }
    SRC_PITCH.store(src_stride as u32, Ordering::Relaxed);
    SRC_BUS.store(src as u64, Ordering::Release);
    let began = timer::now();
    let list: Vec<trial::Rect4> = rects
        .iter()
        .filter_map(|r| (r.2 > 0 && r.3 > 0).then_some((r.0.max(0) as u32, r.1.max(0) as u32, r.2 as u32, r.3 as u32)))
        .collect();
    if list.is_empty() {
        return;
    }
    let Some(job) = with(|t| t.frame_ask(src as u64, src_stride as u32, &list, plain_us)).flatten() else {
        add_trial_us(began);
        return;
    };
    pay(&job);
    with(|t| t.frame_flushed(&mut window(), &job));
    add_trial_us(began);
}

/// The trial's own cost for this frame, in microseconds.  `timer::now` is the reading
/// the engine's clocks are kept in: `timer::ticks` counts this core's timer interrupts,
/// so a difference of those is not a duration.
fn add_trial_us(began: u64) {
    let us = timer::ticks_to_us(timer::now().wrapping_sub(began));
    with(|t| t.add_trial_us(us));
}

/// The trial's half of the hardware pointer, in the shape [`cursor::Driver`] asks for.
/// Both are called with the pointer's state lock held, which is why they may take the run
/// lock and nothing here may take the pointer's while holding the run lock.
pub static DRIVER: cursor::Driver = cursor::Driver { move_to: on_pointer, redraw: on_image };

/// The pointer moved.  Two register writes on the core that handled the mouse, and no
/// redraw anywhere: that is the whole point of the exercise, and the report counts them.
fn on_pointer(plane: Option<gpu::Plane>, from: Option<gfx::Rect>) {
    if !RUNNING.load(Ordering::Acquire) {
        return;
    }
    // The old box is not needed here: the plane's new position is the only thing the
    // cursor registers care about, and the picture under the old one belongs to the
    // compositor, which stopped painting it when the trial took the pointer over.
    let _ = from;
    if let Some(img) = image_of(plane) {
        with(|t| t.on_pointer(&mut window(), &mut Ram, img, false));
    }
}

/// The pointer's shape or theme changed, so the image the plane reads is stale.  The
/// copy and the write-back are the engine's, and cost one `CLFLUSH` pass over a 64 KiB
/// box, once per image and never per move.
fn on_image(plane: Option<gpu::Plane>) {
    if !RUNNING.load(Ordering::Acquire) {
        return;
    }
    if let Some(img) = image_of(plane) {
        with(|t| t.on_pointer(&mut window(), &mut Ram, img, true));
    }
}

/// The pointer as `src/cursor.rs` holds it, in the words the engine can use.  A hidden
/// pointer arrives as the 1x1 box `cursor::plane()` gives for it, which is the sign the
/// engine takes for off.  The buffer is premultiplied ARGB (`cursor.rs` blends with
/// `img + src * (1 - a)`), so the plane is told ARGB and the zero padding is transparent.
fn image_of(p: Option<gpu::Plane>) -> Option<trial::Image> {
    let p = p?;
    let (w, h) = (p.w.max(0) as u32, p.h.max(0) as u32);
    Some(trial::Image { addr: p.addr as u64, stride: p.stride as u32, w, h, x: p.x as i16, y: p.y as i16, visible: w > 1 || h > 1 })
}

/// Run `what` on the live trial, if there is one.  The lock is taken and given back
/// here, so nothing a caller does can be inside it: no copy, no printing, no other lock,
/// no wait for another core.
fn with<T>(what: impl FnOnce(&mut Trial) -> T) -> Option<T> {
    let mut run = RUN.lock();
    run.as_mut().map(what)
}

/// The damaged boxes again, out of the picture they came from.  The job carries every
/// fact a copy needs — source, destination, pitch, size — which is what makes this need
/// no lock at all, and the reason it can be a megabyte long without holding anything up.
/// Pay for a job with the engine's own copy: the boxes the list holds, out of the
/// buffer they were flushed from, into the picture that is not on screen.  Not a
/// method of the trial, because the whole point is that no lock is held across it.
fn pay(job: &trial::Job) -> u64 {
    trial::Trial::copy_job(job, &mut Ram)
}

/// Copy what the engine asked for and account for it, from the command's thread.  The
/// same two halves as the compositor's hook: ask under the lock, copy outside it, write
/// the one register under the lock again.
fn flush_owed() {
    // The compositor's buffer if the desktop has flushed one at us, the firmware's
    // picture otherwise.
    let (src, stride) = (SRC_BUS.load(Ordering::Acquire), SRC_PITCH.load(Ordering::Acquire));
    let Some(job) = with(|t| t.owed_job(src, stride)).flatten() else { return };
    pay(&job);
    with(|t| t.frame_flushed(&mut window(), &job));
}

/// What the glue settled, next to what the engine counted: the numbers the engine cannot
/// know, and the two costs that say whether the flip path is worth having.
fn extras(taken: &Taken, stride: u32, stuck: u64) -> Vec<(&'static str, String)> {
    let (reads, refused_runs, cache, clflush, fill) = {
        let notes = NOTES.lock();
        (
            notes.reads,
            notes.refused_runs,
            notes.cache.to_string(),
            notes.clflush,
            (notes.fill_bytes, notes.fill_turns, notes.fill_worst_us),
        )
    };
    let mut out = vec![
        (
            "trial picture",
            match taken.back_bus[0] {
                0 => "none: this run is the pointer half alone".to_string(),
                _ => format!(
                    "{:#x} bus, {} pages, GGTT {:#010x}, mapped {}",
                    taken.back_bus[0],
                    taken.back_pages,
                    taken.back_ggtt[0],
                    if taken.combined[0] { "write-combining" } else { "cached, because the kernel would not change the type" }
                ),
            },
        ),
        (
            "pointer image",
            match taken.image_bus {
                0 => "none".to_string(),
                _ => format!(
                    "{:#x} bus, GGTT {:#010x}, cleaned as {} lines of {} B, with the plane off",
                    taken.image_bus,
                    taken.image_ggtt,
                    (taken.image_pages * 4096) / clflush.max(1),
                    clflush
                ),
            },
        ),
    ];
    if taken.back_ggtt[1] != 0 {
        out.push((
            "trial picture, second",
            format!(
                "{} bus, GGTT {:#010x}, mapped {}",
                taken.back_bus[1],
                taken.back_ggtt[1],
                if taken.combined[1] { "write-combining" } else { "cached" }
            ),
        ));
    }
    out.push((
        "first fill",
        format!(
            "{} turns, {} KiB copied, worst turn {} µs; a band is {} rows of this pitch, \
             and never more than {} KiB read from the firmware's picture, which is write-combining",
            fill.1,
            fill.0 / 1024,
            fill.2,
            glue::band_rows(stride, true),
            glue::BAND_BYTES / 1024
        ),
    ));
    // The damage and the blanks come from the trial's own tally, in the engine's
    // report: by the time these lines are printed the trial is out of the run lock and
    // a counter read from the lock here would be reading nothing.
    out.extend(glue::address_lines(reads, refused_runs, stuck as usize));
    out.push((
        "messages",
        format!(
            "{} answered with nothing of ours pending, {} of those not held in this core's request register either",
            STRAY.load(Ordering::Relaxed),
            LOST.load(Ordering::Relaxed)
        ),
    ));
    out.push(("caching detail", cache));
    out
}
