//! `igd try`: the live display trial.  Adopt the pipe the firmware runs, put
//! the pointer on its cursor plane, flip pictures under the desktop, and give
//! the machine back exactly what it found.
//!
//! Three rules shape everything below.
//!
//! 1. **Refuse first.** [`Trial::gate`] reads the state and says no, with the
//!    reason, before a single write.  What cannot be put back whole is refused
//!    here rather than patched later.
//! 2. **Keep the old value of every register before the first write.** The
//!    write list is settled first ([`Trial::schedule`]), every register in it
//!    is read and kept next ([`read_keeps`]), and only then is the list applied
//!    ([`Trial::arm`]).  [`Trial::restore`] is the one function that gives the
//!    state back, and the normal end, an error and the time limit all come
//!    through it.  It writes back in the order the manual wants; see the
//!    `RANK_*` constants.
//! 3. **Never wait.** Nothing here polls a register for a state change.  Every
//!    step is taken by the display's own interrupt handler or by the timer
//!    interrupt, so a main loop that stands still cannot hold the screen.
//!
//! The engine is pure over a `Regs` window, a [`Cfg`] window and a [`Mem`]
//! seam, so the host tests drive a simulated display: a plane whose registers
//! latch at the vertical blank, cursor registers that latch when `CUR_BASE` is
//! written, write-1-to-clear interrupt bits, an underrun that appears when a
//! plane is starved, and a clock the test owns.
//!
//! # Citations
//!
//! Offsets and encodings come from this module's own `regs`, which cites
//! `docs/intel-gpu.md` throughout: Broxton Vol 2b p.159-163 for the interrupt
//! blocks, Vol 2b p.1069-1088 and Kaby Lake Vol 2c Pt2 p.560-612 for the
//! universal planes, Kaby Vol 2c Pt1 p.384-396 for the cursor, Kaby Vol 12
//! p.141-143 for the service order, Broxton Vol 4 p.1-2 and Vol 2b p.457 for
//! the GGTT aperture.
//!
//! The write-back order follows the arming rules.  The notes' section 3 is
//! explicit for a plane: "write STRIDE/POS/SIZE/OFFSET/CTL/KEYMSK …, then
//! write SURF last; all latch together at the next vblank" (Broxton Vol 2b
//! p.1074-1082).  For the cursor it is Vol 7 p.69: CUR_CTL and CUR_POS are
//! "updated on the vertical blank … after the CUR_BASE register is written",
//! so the base goes last there too.  Interrupts go first and last — masking on
//! the way out, the firmware's own words afterwards — which is the order Kaby
//! Vol 12 p.142 gives for a service pass ("disable the master enable", then
//! read what is pending, then clear it).
//!
//! # What the documents do not say, and what the trial does about it
//!
//! * **The cursor register layout.** Broxton Vol 2b prints no `CUR_*` table at
//!   all and docs section 10 flags it, so the Kaby encoding is an assumption
//!   for Gemini Lake.  The trial writes `CUR_CTL` *without* the enable bit,
//!   lets one vertical blank latch it, reads it back, and refuses the cursor
//!   half if the read does not say what was written.  A mode field in the wrong
//!   place cannot starve a pipe that way.
//! * **Whether the display reads surfaces through the processor's cache.** No
//!   public sentence in either volume set says it either way.  Vol 2b p.457
//!   documents write snooping of the GGTT aperture, and that snoop is for
//!   translations ("in order to invalidate any cached translations"), not for
//!   surface data; Vol 5 p.75 says a client GGTT entry carries no cache-control
//!   field at all.  Nothing promises that a dirty line reaches the scanout, so
//!   the pointer image is written back with `CLFLUSH` before the plane is
//!   pointed at it.  Cost, named: one `CLFLUSH` per 64-byte line of a 128x128
//!   box, 1024 of them, and the image changes on a shape or theme change, not
//!   on a move.  A move is two register writes.
//! * **Write-combining.** The same Vol 5 p.75 gap means the attribute cannot
//!   live in the GGTT entry, so the second picture is mapped write-combining in
//!   the *processor's* page tables, which is where a CPU writer's caching type
//!   actually is.  The trial prints the attribute it got, read back from its
//!   own mapping.
//! * **Which `DE_PIPE_*` bits enable a plane's flip-done.** The bit map in docs
//!   section 5, from Vol 2b p.160-162, names 3/4/5/6 as the per-plane Flip_Done
//!   events, and the same section's example line says `0b1011`, which adds bit
//!   1 — and bit 1 of that same table is Vsync.  The trial follows the table
//!   (bit 0 vblank, bit 3 plane 1 flip done, bit 31 underrun) and prints what
//!   actually pulsed, so the machine settles it.

use super::handover::Regs;
use super::interrupts;
use super::probe::{FbGeom, Gmadr, gmadr_offset, read_scanout};
use super::regs;
use super::regs::Reg;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

/// The pointer box the trial programs, pixels on a side.  `src/cursor.rs`
/// holds a `SIDE`x`SIDE` ARGB image (its `SIDE` is 128) and this generation has
/// no cursor stride register, so the box has to be the buffer's own width:
/// 128x128, ARGB, mode `100010b` (Kaby Vol 2c Pt1 p.389).
pub const BOX: u32 = 128;
/// `CUR_CTL` mode for a 128x128 32 bpp ARGB box.
pub const CURSOR_MODE_ARGB128: u32 = 0b100010;
/// The command's default run, seconds.
pub const DEFAULT_SECONDS: u64 = 20;
/// The longest run the command accepts.
pub const MAX_SECONDS: u64 = 600;
/// The events the trial enables and can act on: the vertical blank, which is
/// its clock and the latch everything else waits for; plane 1's flip-done, the
/// only thing that releases a picture; and an underrun, which is the display
/// saying it is starving.
pub const EVENTS: u32 = regs::DE_VBLANK | regs::DE_FLIP1 | regs::DE_UNDERRUN;
/// A linear surface's base alignment the trial asks for, bytes.  `PLANE_SURF`
/// and `CUR_BASE` need 4 KB (Kaby Vol 2c Pt2 p.607, Pt1 p.384); 64 KB is what
/// the older volumes ask of a linear surface and costs nothing to require.
pub const ALIGN: u32 = 64 * 1024;
/// Two seconds with the interrupts armed and not one vertical blank of our
/// pipe, which means the message path is not there and the trial has no clock.
pub const SILENT_US: u64 = 2_000_000;
/// The most a run may take to get the first thing on screen, microseconds, and so the
/// widest bound [`Trial::start_bound_us`] will accept.
pub const START_US: u64 = 2_000_000;
/// The least it may take, microseconds: the budget for the first fill of a 1920x1080
/// picture at the rates the glue's bands were measured at, with their pauses.  Two
/// frame times at 60 Hz is 40 µs of that, so the floor is what a *filling* run is
/// allowed, not what a stalled scanner is.
pub const START_MIN_US: u64 = 500_000;
/// The null range's first and last GGTT page (Broxton Vol 4 p.2).
const NULL_FIRST: u32 = regs::GGTT_NULL_BASE >> 12;
const NULL_LAST: u32 = regs::GGTT_NULL_END >> 12;
/// How many damaged boxes each picture keeps before it asks for the whole
/// picture to be re-read.  The pool is the trial's memory of what that picture
/// missed; a compositor that damages a screen in 400 strips should cost one
/// whole-screen copy, not 400 row loops.  The array is inline, twice over, so the
/// bound is also what a job costs on the caller's stack.
/// Boxes one picture's damage list holds.  Sixteen is a frame's worth of windows on a
/// desktop this kernel draws, and a list that overflows becomes a re-read of the
/// picture rather than a third shape of copy.
pub const DIRTY_MAX: usize = 16;

// The write-back ranks: lower goes back first.  See the module header for the
// rule each one comes from.
/// Mask the pipe's events and the master's category, so no service pass can
/// race the restore.
const RANK_MASK: u8 = 10;
/// The master's global enable down, after the sources are masked.
const RANK_MASTER: u8 = 11;
/// The cursor's mode and position, which latch when the base is written.
const RANK_CURSOR: u8 = 20;
/// The plane's non-arming registers.
const RANK_PLANE: u8 = 22;
/// `CUR_BASE`: the write that arms the cursor's double-buffered set.
const RANK_CURSOR_ARM: u8 = 25;
/// `PLANE_SURF`: the write that arms the plane's whole set.
const RANK_PLANE_ARM: u8 = 26;
/// The enable and mask registers, back to what the firmware left.
const RANK_ENABLE: u8 = 40;
/// `MASTER_INT_CTL` last of the interrupt block.
const RANK_MASTER_CTL: u8 = 41;
/// The PCI command register, which nothing on the display side cares about.
const RANK_PCI: u8 = 50;
/// The function's MSI Message Control, given back after the command register.
const RANK_MSI: u8 = 51;
/// The GGTT entries.  Neither `restore` nor the end path writes these while
/// the plane may still be scanning them; only [`Trial::finish`] does, once the
/// live address proves the plane is back on the kernel's picture.  Pulling a
/// translation out from under a live fetch is an underrun, and an underrun on a
/// pipe is not a flicker but a dead output — the one mistake this file must not
/// make.
pub const RANK_MAP: u8 = 100;

/// Which window a write goes to.  The trial touches three, and giving the state
/// back means all three.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Space {
    /// A 32-bit register in the 2 MB MMIO half of BAR0.
    Mmio,
    /// A 64-bit GGTT page-table entry in the aperture alias at BAR0 + 8 MB
    /// (Broxton Vol 2b p.457: "GTTADR will begin at (GTTMMADR + 8 MB)").
    Map,
    /// A 16-bit word of the PCI function's config space.
    Pci,
}

impl Space {
    pub fn name(self) -> &'static str {
        match self {
            Space::Mmio => "mmio",
            Space::Map => "ggtt",
            Space::Pci => "pci",
        }
    }
}

/// One write the trial makes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Write0 {
    pub space: Space,
    pub off: Reg,
    pub value: u64,
    /// The write-back rank its kept value carries.
    pub rank: u8,
}

/// A register read and kept before the first write.  [`read_keeps`] fills in
/// `old`, which is what turns "read it before you write it" into a fact.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Keep {
    pub space: Space,
    pub off: Reg,
    pub old: u64,
    pub rank: u8,
}

/// What the command asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Want {
    /// Put the pointer on the cursor plane.
    pub cursor: bool,
    /// Flip pictures under the desktop.
    pub flip: bool,
    /// How long, seconds.
    pub seconds: u64,
}

impl Want {
    pub fn name(self) -> &'static str {
        match (self.cursor, self.flip) {
            (true, true) => "all",
            (true, false) => "cursor",
            (false, true) => "flip",
            (false, false) => "nothing",
        }
    }
}

/// Why the trial will not start, or why it stopped.  One variant per thing the
/// command refuses on, plus the few the trial has to add because they cannot be
/// given back whole.  The report prints every one that applies.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum No {
    /// 0000:00:02.0 is not a Gemini Lake display.  The value is the id read.
    Device(u32),
    /// No transcoder reports a running pipe, so there is no picture to adopt.
    NoPipe,
    /// More than one pipe runs: the display buffer and the watermarks are
    /// shared, so one pipe is not a state that can be adopted and given back.
    /// The value is the mask of running pipes.
    TwoPipes(u32),
    /// Every display register reads all ones.
    Dead,
    /// Plane 1 of the running pipe is off: the desktop is not where the driver
    /// was told it would be.
    Plane1Off,
    /// Plane 1 is not linear.  The value is the tiling field.
    NotLinear(u32),
    /// Plane 1 is not 32 bits per pixel.  The text names what it is.
    Not32(String),
    /// Plane 1 does not scan the kernel's picture.  The pair is (what it scans,
    /// what the kernel's picture needs), worked out the way `igd plan` works it
    /// out: the framebuffer's offset from the GMADR base.
    Surface(u32, u32),
    /// Plane 1's written and live addresses differ, so somebody else's flip is
    /// in flight and the trial's write could land on top of it.
    FlipInFlight(u32, u32),
    /// Plane 1 and the kernel's picture disagree about size or stride.
    Size(String),
    /// Another plane is on as well, so the trial's picture is not the whole
    /// output.  The value names the plane.
    OtherPlane(u8),
    /// The cursor plane is already on, and its image belongs to somebody else.
    CursorOn,
    /// The cursor plane's level-0 watermark names no blocks, so turning the
    /// cursor on would need `PLANE_WM` and buffer writes.  The manual's
    /// minimum-configuration path is explicitly "no cursor" (Broxton Vol 7
    /// p.68) and the buffer cannot be redistributed by a write that gives it
    /// back whole (Vol 7 p.67: shrink, wait a vertical blank, grow).  The value
    /// is what the watermark word read.
    CursorWatermark(u32),
    /// No run of GGTT entries that read free.  Every entry considered was read;
    /// nothing was assumed.  The value is the page count the trial wanted.
    NoGgttHole(usize),
    /// The second picture did not fit in memory.  The value is the bytes.
    NoMemory(u64),
    /// The function offers no MSI vector, so the trial would have to poll for a
    /// vertical blank — and a trial that polls on core 0 is not a trial.
    NoInterrupt,
    /// The kernel's picture is not inside the GMADR (BAR2) window, so its
    /// graphics address cannot be worked out the way `igd plan` works it out.
    NoGmadr,
    /// The cursor read back a mode that is not what was written, so the cursor
    /// half was refused while running.  The pair is (written, read).
    CursorMode(u32, u32),
    /// The command was interrupted.
    Interrupted,
    /// The kernel's own picture is kept byte-swapped, so the trial's copy of a
    /// frame would have to swap as it goes and would no longer be the copy the
    /// report compares against.
    Swap,
    /// The pointer belongs to another driver, so the cursor half cannot be had.
    PlaneBusy,
    /// This processor has no `CLFLUSH`, so there is no honest way to hand a
    /// cached buffer to a reader that does not look in the cache.
    NoClflush,
    /// Another driver holds this core's timer guard, so the trial would have no hard
    /// deadline and would not be allowed to run without one.
    NoGuard,
    /// The kernel refused to change the second picture's caching type, so its pixels
    /// would reach the display through a cache the display does not read.  The value is
    /// the kernel's own reason.
    CacheType(String),
    /// An earlier run had to keep its pictures out of the heap, so this one would be
    /// built on memory the display may still be reading.  Only a boot clears it.
    Held,
}

impl No {
    /// The line the refusal and the report print.
    pub fn text(&self) -> String {
        match self {
            No::Device(d) => format!("device 8086:{d:04x} at 0000:00:02.0 is not 0x3184 or 0x3185"),
            No::NoPipe => "no pipe running: there is no picture to adopt".to_string(),
            No::TwoPipes(m) => {
                let mut names = String::new();
                for p in 0..3u8 {
                    if m >> p & 1 != 0 {
                        names.push(['A', 'B', 'C'][p as usize]);
                        names.push(' ');
                    }
                }
                format!("pipes {names}run: the display buffer and the watermarks are shared, so one pipe cannot be adopted alone")
            }
            No::Dead => "every display register reads 0xFFFFFFFF".to_string(),
            No::Plane1Off => "plane 1 of the running pipe is off".to_string(),
            No::NotLinear(t) => format!("plane 1 is not linear (tiling field {t:03b})"),
            No::Not32(f) => format!("plane 1 is not 32 bits per pixel ({f})"),
            No::Surface(got, want) => format!("plane 1 scans {got:08X}, the kernel's picture needs {want:08X}"),
            No::FlipInFlight(surf, live) => format!("plane 1 already has a flip in flight (written {surf:08X}, live {live:08X})"),
            No::Size(s) => format!("sizes differ: {s}"),
            No::OtherPlane(p) => format!("plane {p} of the running pipe is on as well"),
            No::CursorOn => "the cursor plane is already on".to_string(),
            No::CursorWatermark(w) => format!(
                "the cursor plane's level-0 watermark reads {w:08X}, which names no blocks; giving it some needs the buffer redistribution the trial cannot give back"
            ),
            No::NoGgttHole(n) => format!("no GGTT range of {n} pages that reads free, checked entry by entry"),
            No::NoMemory(b) => format!("{} KiB of ordinary memory for the second picture is not available", b / 1024),
            No::NoInterrupt => "the function offers no MSI vector, so nothing would report the vertical blank".to_string(),
            No::NoGmadr => "the GMADR (BAR2) window is not assigned, so the picture's graphics address cannot be worked out".to_string(),
            No::CursorMode(wrote, read) => format!(
                "CUR_CTL was written {wrote:08X} and reads {read:08X}: the cursor layout is not the one assumed, so the cursor half is refused"
            ),
            No::Interrupted => "the command was interrupted".to_string(),
            No::Swap => "the kernel's picture is kept byte-swapped, so a second picture would need a swapping copy and not the plain one this trial is".to_string(),
            No::PlaneBusy => "the pointer belongs to another driver, so the cursor half is refused".to_string(),
            No::NoClflush => "this processor has no CLFLUSH, so a cached pointer buffer cannot be given to the display".to_string(),
            No::NoGuard => "this core's timer guard belongs to another driver, so the trial would have no hard deadline".to_string(),
            No::CacheType(s) => format!("the kernel would not make the second picture write-combining ({s}), so its pixels would reach the display through a cache it does not read"),
            No::Held => "an earlier trial left its pictures out of the heap because the display might still have been reading them, so this one cannot own them".to_string(),
        }
    }
}

/// What the gate read, so nothing later can disagree with it.
#[derive(Clone, Copy, Debug)]
pub struct Found {
    /// The one running pipe.
    pub pipe: u8,
    /// Plane 1's `PLANE_CTL` as read.
    pub ctl: u32,
    /// Plane 1's stride in bytes, which is the picture's stride too.
    pub stride: u32,
    pub width: u16,
    pub height: u16,
    /// The graphics address of the kernel's picture: what plane 1 holds, and
    /// what the trial flips back to.
    pub kernel_ggtt: u32,
    /// Plane 1's level-0 watermark and buffer slice, for the report.
    pub wm0: u32,
    pub buf_cfg: u32,
    /// The cursor's level-0 watermark, for the report.
    pub cur_wm: u32,
    /// The transcoder's vertical total.  The refresh is not known: the dot
    /// clock needs the DDI PLL chain, which `handover` refuses to guess.
    pub vtotal: u16,
}

/// The memory the engine touches, behind a seam so the host test can see what
/// is copied where and the kernel can name real addresses.
pub trait Mem {
    /// Copy `len` bytes.
    fn copy(&mut self, dst: u64, src: u64, len: usize);
    /// Write back every dirty cache line the processor holds over
    /// `[addr, addr + len)`, so a reader that is not the CPU sees the bytes.
    fn clean(&mut self, addr: u64, len: usize);
    /// Zero `len` bytes.
    fn zero(&mut self, dst: u64, len: usize);
}

/// The PCI config space the trial writes, behind the same kind of seam.  The
/// two words are the command register and the MSI Message Control, and the
/// trial gives both back.
pub trait Cfg {
    /// The command register (config 04h) as it stands.
    fn command(&mut self) -> u32;
    /// Where this function's MSI Message Control word lives and what it reads,
    /// or `None` when there is no capability at all.
    fn msi(&mut self) -> Option<(Reg, u32)>;
    /// A 16-bit config word.
    fn write16(&mut self, off: Reg, value: u32);
}

/// Where the trial is.  The order is the order of a run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// Refused, or nothing read yet: no register of the display has changed.
    Idle,
    /// The interrupt block is armed and the first vertical blank of this pipe
    /// has not been seen.  Nothing the screen shows has changed.
    Arming,
    /// The second picture is mapped and must be filled.  Copying the whole
    /// picture is the one piece of work too long for an interrupt handler, so
    /// the phase says who has to do it.
    Filling,
    /// The cursor's mode and position are written with the enable bit clear and
    /// have to latch before they can be read back.
    ProbingCursor,
    /// The cursor read back as written, so the pointer may go on.
    CursorReady,
    /// Running.
    Running,
    /// The display state has been given back; the plane's live address has not
    /// been read since, so the trial's translations are still up.
    Restored,
    /// Everything is back, the translations included.
    Done,
}

/// A damaged box of the picture: x, y, w, h in pixels.
pub type Rect4 = (u32, u32, u32, u32);

/// One damaged box, and the cached picture it came out of.  The copy reads the
/// compositor's own buffer and not the framebuffer, because the framebuffer is
/// mapped write-combining and a read of it is uncached: about 100 ns each, so a
/// picture's worth of reads is a large part of a second and a chunk of it lands
/// inside the interrupt mask.  The source travels with the box because the box
/// was valid in that buffer at that moment, and two frames from two clients
/// cannot be merged into one rectangle and read from one place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Dirty {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub src: u64,
    pub stride: u32,
}

impl Dirty {
    /// The union, if the pair has an honest merge at all: one source, or the copy could
    /// not be made from one buffer.
    fn merged(&self, q: &Dirty) -> Option<Dirty> {
        if self.src != q.src || self.stride != q.stride {
            return None;
        }
        Some(union_dirty(*self, *q))
    }

    /// Edge-adjacency: the only merge that cannot copy a pixel nobody dirtied.
    fn touches(&self, q: &Dirty) -> bool {
        let (a, b) = (self, q);
        (a.x == b.x && a.w == b.w && (a.y + a.h == b.y || b.y + b.h == a.y))
            || (a.y == b.y && a.h == b.h && (a.x + a.w == b.x || b.x + b.w == a.x))
    }
}

/// A band of the first fill: rows, source, destination.  Numbers only, so the copy can
/// be made with no lock held.
#[derive(Clone, Copy, Debug)]
pub struct Band {
    /// The first row of the band.
    pub first: u64,
    /// How many rows, already clipped to the picture.
    pub rows: u64,
    /// The trial's picture.
    pub dst: u64,
    /// The picture the rows come out of: the compositor's buffer when the desktop is
    /// running, the firmware's when it is not, which is the caller's to know.
    pub src: u64,
    /// The destination's bytes per row.
    pub pitch: u32,
    /// The source's bytes per row, which is the destination's whenever the read is
    /// from the firmware's picture.
    pub src_pitch: u32,
}

/// What the caller has to copy before the engine may arm a picture.  Fixed size,
/// because the engine hands it out from behind a lock with the interrupt mask
/// raised and nothing in this file allocates on a running path: the list is the
/// same bound as the damage pool, and a pool that overflows says `whole` instead
/// of growing.
#[derive(Clone, Copy, Debug)]
pub struct Job {
    /// Where the bytes go: the picture the engine chose.
    pub dst: u64,
    /// Everything a copy needs, so the copier never has to come back to this engine
    /// for a fact: the kernel's picture for a re-read, and the picture's own size.
    pub src_bus: u64,
    /// The bytes per row *there*, which is the mode's own whenever the read is from the
    /// firmware's picture and the compositor's whenever it is not.
    pub src_stride: u32,
    pub width: u32,
    pub height: u32,
    /// The graphics address to arm when the copy has been made.
    pub ggtt: u32,
    /// Which of the trial's two pictures this is, and the picture's own stride.
    pub slot: usize,
    pub stride: u32,
    /// Read the whole picture, from the kernel's own address, because the damage
    /// list ran over with boxes from more than one source.
    pub whole: bool,
    /// Set when this job came out of a pool that had overflowed: the count the
    /// report prints, kept where it is created.
    pub rereads: u64,
    pub boxes: [Dirty; DIRTY_MAX],
    pub n: usize,
}

impl Job {
    /// An empty job, so the array can be built up in place.
    fn empty() -> Job {
        Job {
            dst: 0,
            src_bus: 0,
            src_stride: 0,
            width: 0,
            height: 0,
            ggtt: 0,
            slot: 0,
            stride: 0,
            whole: false,
            rereads: 0,
            boxes: [Dirty { x: 0, y: 0, w: 0, h: 0, src: 0, stride: 0 }; DIRTY_MAX],
            n: 0,
        }
    }

    /// The rows this job covers: the picture, or one row per box row.
    pub fn rows(&self, width: u32, height: u32) -> u64 {
        if self.whole {
            return u64::from(height);
        }
        let mut rows = 0u64;
        for b in self.boxes.iter().take(self.n) {
            if b.x >= width || b.y >= height {
                continue;
            }
            rows += u64::from(b.h.min(height - b.y));
        }
        rows
    }
}

/// One picture's damage: the boxes it has not seen, from where.
#[derive(Clone, Copy)]
struct Pool {
    list: [Dirty; DIRTY_MAX],
    n: usize,
    /// The list ran over, so the whole picture has to be re-read.
    whole: bool,
}

impl Pool {
    const EMPTY: Pool = Pool { list: [Dirty { x: 0, y: 0, w: 0, h: 0, src: 0, stride: 0 }; DIRTY_MAX], n: 0, whole: false };
    /// A pool that owes its picture a whole re-read rather than a list of boxes: the
    /// honest state of a picture whose box list was thrown away, because the kernel's
    /// picture is where the compositor's copies land and is never behind.
    const WHOLE: Pool = Pool { list: [Dirty { x: 0, y: 0, w: 0, h: 0, src: 0, stride: 0 }; DIRTY_MAX], n: 0, whole: true };

    /// Add a box.  Three honest outcomes, in this order: it joins a box already on the
    /// list, it takes an empty slot, or the picture owes a whole re-read.
    ///
    /// Merging is only honest inside one source — a job reads one buffer — and only
    /// along an edge, because the union of two boxes that do not touch would copy
    /// clean pixels the compositor never touched.  A scrolled window therefore costs
    /// one box, and a desktop full of independent damage costs a re-read, which is the
    /// only other shape there is and is bounded by the picture.
    fn push(&mut self, q: Dirty) {
        if self.whole {
            return;
        }
        if self.n != 0 && self.list[0].src != q.src {
            self.whole = true;
            self.n = 0;
            return;
        }
        if self.n >= DIRTY_MAX {
            // The list is full: one bounding box, if that still describes only
            // damaged rows and columns of one buffer, and a re-read if not.  Only the
            // first `n` entries mean anything, which is what `bound` is for.
            let boxs: [Rect4; DIRTY_MAX] = core::array::from_fn(|i| {
                let d = self.list[i];
                (d.x, d.y, d.w, d.h)
            });
            let a = super::glue::bound(&boxs, self.n);
            let a = union_dirty(Dirty { x: a.0, y: a.1, w: a.2, h: a.3, src: self.list[0].src, stride: self.list[0].stride }, q);
            self.list[0] = a;
            self.n = 1;
            return;
        }
        for i in 0..self.n {
            if self.list[i].merged(&q).is_some() && self.list[i].touches(&q) {
                self.list[i] = union_dirty(self.list[i], q);
                return;
            }
        }
        self.list[self.n] = q;
        self.n += 1;
    }

    fn take_into(&mut self, job: &mut Job) {
        if self.whole {
            job.whole = true;
            job.n = 0;
            job.rereads += 1;
        } else {
            for i in 0..self.n {
                job.boxes[i] = self.list[i];
            }
            job.n = self.n;
        }
        self.n = 0;
        self.whole = false;
    }

    fn empty(&self) -> bool {
        self.n == 0 && !self.whole
    }
}

/// What the caller has to do in a normal place after a call into the engine.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Need {
    /// Nothing.  The engine is waiting for an event it cannot make itself.
    Nothing,
    /// Copy the whole picture into the second picture, then call
    /// [`Trial::copied`].  Asked once per trial, never from a handler.
    CopyAll,
    /// The trial is over: print the report, give the memory back.
    Over,
}

/// The counters the report is made of.
#[derive(Clone, Copy, Debug)]
pub struct Tally {
    /// Flip-done interrupts answered: the flips that reached the screen.
    pub flips: u64,
    /// `PLANE_SURF` writes the trial made, including any still waiting.
    pub arms: u64,
    pub vblanks: u64,
    /// Vertical blanks that passed with a flip owed and the live surface naming
    /// something else: a blank without our flip in it.  Split by whose picture
    /// was there instead, because the two mean different things -- the
    /// compositor's is the race between its write and ours, ours is a flip that
    /// was armed and never latched.
    pub blanks: u64,
    pub blanks_firmware: u64,
    pub blanks_ours: u64,
    /// Vertical blanks with our own picture on the screen and nothing owed: the run put
    /// an image up and the desktop sent no more.  That is a result, and it needs a count
    /// of its own -- the four above only notice blanks that owed a flip.
    pub blanks_live: u64,
    /// Trial pictures that went write-combining, told by the caller: the caching
    /// happens outside the trial, which is only told afterwards.
    pub caching: u64,
    /// Entries that did not read back as they were found.  Counted here, in the one
    /// function that writes them back, so an entry cannot be counted twice or not at
    /// all depending on which way the run came out.
    pub stuck: u64,
    pub underruns: u64,
    pub moves: u64,
    pub images: u64,
    pub frames: u64,
    /// Frames that arrived while a flip was still waiting and were joined to the
    /// next one, so their damage went out with a later copy.
    pub joins: u64,
    /// Jobs that had to re-read the whole picture because a pool filled with boxes
    /// from more than one source.
    pub whole: u64,
    /// Shortest and longest gap between two vertical blanks, microseconds; 0
    /// until two blanks have been seen.
    pub min_gap_us: u64,
    pub max_gap_us: u64,
    /// Microseconds of processor time the compositor's own copy of the damage
    /// took, summed over the frames the trial saw.
    pub plain_us: u64,
    /// The same frames with the trial's copy and flip on top.
    pub trial_us: u64,
    /// Bytes the trial copied, in the frames and in the two one-off loads.
    pub copy_bytes: u64,
    /// Writes the trial made, and writes its restore made.
    pub writes: u64,
    pub restores: u64,
}

impl Tally {
    const ZERO: Tally = Tally {
        flips: 0,
        arms: 0,
        vblanks: 0,
        blanks: 0,
        blanks_firmware: 0,
        blanks_ours: 0,
        blanks_live: 0,
        caching: 0,
        stuck: 0,
        underruns: 0,
        moves: 0,
        images: 0,
        frames: 0,
        joins: 0,
        whole: 0,
        min_gap_us: 0,
        max_gap_us: 0,
        plain_us: 0,
        trial_us: 0,
        copy_bytes: 0,
        writes: 0,
        restores: 0,
    };
}

/// Why the trial ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ended {
    Running,
    /// The time limit, taken in the timer interrupt.
    Time,
    /// No vertical blank at all with the interrupts armed: either the pipe
    /// stopped or the messages did, and either way the picture has to come
    /// back.
    Silent,
    /// Nothing of ours was ever shown, so the run's own time limit never began
    /// and it was stopped instead of waited through.
    Unshown,
    /// The plane underran, so the trial is starving the display.
    Underrun,
    /// A refusal that stopped the only half the trial had left.
    Refused,
    /// The command ended it.
    Asked,
}

impl Ended {
    pub fn text(self) -> &'static str {
        match self {
            Ended::Running => "still running",
            Ended::Time => "the time limit, taken in the timer interrupt",
            Ended::Silent => "no vertical blank at all with the interrupts armed",
            Ended::Unshown => "nothing of ours was ever shown, so the run was stopped before its own time limit began",
            Ended::Underrun => "the plane underran, which costs a flicker and stops the trial",
            Ended::Refused => "a refusal that stopped the only half that was left",
            Ended::Asked => "the command ended it",
        }
    }
}

/// The pointer as its owner describes it — `src/cursor.rs`'s `cursor::plane()`
/// in the words this file can use: where the image is, how much of it is drawn,
/// and where the box goes.
#[derive(Clone, Copy, Debug)]
pub struct Image {
    /// The CPU address of the image's first pixel.
    pub addr: u64,
    /// Bytes per row of the image buffer.
    pub stride: u32,
    /// The drawn size, pixels, at the buffer's top-left.
    pub w: u32,
    pub h: u32,
    /// Where the box's top-left goes, pixels from the pipe's origin.  Negative
    /// is allowed: `CUR_POS` carries a sign bit per axis.
    pub x: i16,
    pub y: i16,
    /// False when the pointer is not on the screen.
    pub visible: bool,
}

/// What the kernel glue settled before a trial could be built: where its own
/// memory and its own graphics addresses are.
#[derive(Clone, Copy, Debug)]
pub struct Setup {
    /// The kernel picture's address, as the CPU sees it.
    pub fb_bus: u64,
    /// The trial's own two pictures, each `stride * height` bytes, page aligned,
    /// the CPU's address.  Two of them because one is not enough to stop tearing:
    /// the picture on the screen is never the picture being written, and the
    /// display alternates between them (`Found.kernel_ggtt` stays the third
    /// picture, the one the kernel owns and the one that goes back).
    pub back_bus: [u64; 2],
    /// The trial's copy of the pointer image, `BOX * BOX * 4` bytes.
    pub image_bus: u64,
    /// The graphics addresses those two ranges were given in the GGTT, and how
    /// many 4 KB pages each run covers.
    pub back_ggtt: [u32; 2],
    pub back_pages: usize,
    pub image_ggtt: u32,
    pub image_pages: usize,
}

/// The live trial.  One at a time, on the one pipe the firmware runs.
pub struct Trial {
    pub want: Want,
    pub found: Found,
    pub setup: Setup,
    /// Every register the trial may write, read and kept before the first write.
    keeps: Vec<Keep>,
    /// The arming writes, in the order they must be made.
    plan: Vec<Write0>,
    pub phase: Phase,
    pub need: Need,
    pub why: Ended,
    /// What the gate said, when the gate said no.
    pub refusals: Vec<No>,
    /// What the trial refused while running, which stopped only that half.
    pub cursor_refused: Option<No>,
    pub tally: Tally,
    /// Microseconds.  The engine never reads a clock: the caller brings one, so
    /// the host test owns time.
    pub started_us: u64,
    /// When the trial must stop.  0 until something of ours has been shown: the
    /// limit covers the showing, not the getting ready, which is bounded apart.
    pub deadline_us: u64,
    last_blank_us: u64,
    /// When the plan went on the machine, which is where the bound on getting the
    /// first thing on screen is measured from.
    pub armed_us: u64,
    /// Whether the run's clock is running at all: false until the caller says the plan
    /// is on the machine, and the reason a trial being built takes no part in the
    /// running down of a run.
    pub clock_armed: bool,
    /// The first thing the trial showed, and how long getting there took; 0 for a
    /// run that never showed anything.
    pub first_shown_us: u64,
    pub shown_from_us: u64,
    /// Whether the cursor plane was ever aimed at the trial's own image, with the
    /// enable set.  The reason the tail asks `CURSURFLIVE` (Broxton Vol 7 p.68)
    /// rather than the base register: the base is read-only, so the base going
    /// back says what we wrote, not what the scanner is reading.
    pub ever_showing: bool,
    /// What each of the trial's two pictures has not seen, and which one the last
    /// `PLANE_SURF` write named (`2` for the kernel's picture).
    pools: [Pool; 2],
    shown: usize,
    /// The picture to fill next.
    slot: usize,

    /// A `PLANE_SURF` write no flip-done has answered.
    pending: bool,
    /// A copy handed to a caller and not yet paid for.  The copy is made outside every
    /// lock this engine holds, so without this a second caller could be given the
    /// *other* picture -- which after a flip is the one on the screen -- and paint into
    /// it while the first copy was still writing it.
    pub job_out: bool,
    /// The pointer, as the trial last told the hardware, and the image it was
    /// given.
    cur: Option<Image>,
    cur_x: i16,
    cur_y: i16,
    cur_on: bool,
    /// The `CUR_CTL` word written without the enable bit, for the read-back.
    cur_probe: u32,
    /// The end has been taken: `restore` has run.
    stop: bool,
    /// Rows of the first fill already copied.  The engine keeps the place, so a run
    /// cannot be primed twice by two callers and a refusal cannot lose the place.
    primed_rows: u64,
    /// The whole-picture copy has been asked for, so `Need::CopyAll` is not
    /// offered twice.
    copy_asked: bool,
}

impl Trial {
    /// Read the state and list every reason the trial would not start, without
    /// writing.  An empty list is the go-ahead, and the `Found` is what the
    /// trial is built from.
    pub fn gate<R: Regs>(r: &mut R, device: u16, fb: &FbGeom, gmadr: &Gmadr, want: Want) -> (Vec<No>, Option<Found>) {
        let mut no = Vec::new();
        if device != 0x3184 && device != 0x3185 {
            no.push(No::Device(device as u32));
            return (no, None);
        }
        if r.read(regs::DFSM) == 0xFFFF_FFFF {
            no.push(No::Dead);
            return (no, None);
        }
        // Exactly one running pipe: TRANS_CONF bit 30, the RO state.  The
        // word at the pipe base (0x70000) is the scan line counter on this
        // silicon, not a configuration (Dell dump, card 0.158.0), and is not
        // consulted.  `handover::read` takes the first running pipe, which is
        // right for an adoption and wrong for a gate.
        let mut running = 0u32;
        let mut pipe = 0u8;
        for p in 0..3u8 {
            let conf = r.read(regs::pipe_base(p) + regs::TRANS_CONF);
            if conf & regs::TRANS_CONF_STATE != 0 {
                running |= 1 << p;
                pipe = p;
            }
        }
        if running == 0 {
            no.push(No::NoPipe);
            return (no, None);
        }
        if running & (running - 1) != 0 {
            no.push(No::TwoPipes(running));
            return (no, None);
        }
        if read_scanout(r).is_none() {
            no.push(No::Plane1Off);
        }
        let b = regs::plane_base(pipe, 1);
        let ctl = r.read(b);
        if ctl & regs::PLANE_CTL_ENABLE == 0 {
            no.push(No::Plane1Off);
        }
        let fmt = (ctl & regs::PLANE_CTL_FORMAT_MASK) >> regs::PLANE_CTL_FORMAT_SHIFT;
        if fmt != regs::PLANE_FMT_RGBX8888 {
            no.push(No::Not32(format!("format field {fmt:04b}, {} bits per pixel", bpp_of(fmt))));
        }
        let tiling = (ctl >> 10) & 0b111;
        if tiling != 0 {
            no.push(No::NotLinear(tiling));
        }
        let stride = regs::plane_stride_bytes(r.read(b + regs::PLANE_STRIDE_REG));
        let size = r.read(b + regs::PLANE_SIZE_REG);
        let (w, h) = (regs::plane_w(size), regs::plane_h(size));
        if stride != fb.stride || w != fb.width || h != fb.height {
            no.push(No::Size(format!(
                "plane {}x{} stride {} B, picture {}x{} stride {} B",
                w, h, stride, fb.width, fb.height, fb.stride
            )));
        }
        let Some(want_surf) = gmadr_offset(fb, gmadr) else {
            no.push(No::NoGmadr);
            return (no, None);
        };
        let surf = r.read(b + regs::PLANE_SURF_REG) & 0xFFFF_F000;
        let live = r.read(b + regs::PLANE_SURFLIVE_REG) & 0xFFFF_F000;
        if surf != live {
            no.push(No::FlipInFlight(surf, live));
        }
        if live != want_surf {
            no.push(No::Surface(live, want_surf));
        }
        // The sprite planes above the one the kernel owns.  Slot 0 is not a base this
        // tree can name — the offset table is built around plane 1, and asking for
        // plane 0 underflows in a debug build — so the cursor's own state is gated
        // where it is actually held, in `CUR_CTL` below, and the two sprites are read
        // as the registers that say whether anything else is being composited.
        for p in 2..5u8 {
            if r.read(regs::plane_base(pipe, p)) & regs::PLANE_CTL_ENABLE != 0 {
                no.push(No::OtherPlane(p));
            }
        }
        let cur_ctl = r.read(regs::pipe_base(pipe) + regs::CUR_CTL);
        if cur_ctl & regs::CURSOR_ENABLE != 0 {
            no.push(No::CursorOn);
        }
        let cur_wm = r.read(regs::pipe_base(pipe) + regs::CUR_WM);
        if want.cursor && (!regs::wm_enabled(cur_wm) || regs::wm_blocks(cur_wm) == 0) {
            no.push(No::CursorWatermark(cur_wm));
        }
        let vtotal = regs::timing_hi(r.read(regs::trans_base(pipe) + regs::TRANS_VTOTAL));
        let found = Found {
            pipe,
            ctl,
            stride,
            width: w,
            height: h,
            kernel_ggtt: want_surf,
            wm0: r.read(b + regs::PLANE_WM0),
            buf_cfg: r.read(b + regs::PLANE_BUF_CFG),
            cur_wm,
            vtotal,
        };
        (no, Some(found))
    }

    /// The registers to keep and the writes to make at arming, settled in full
    /// before anything is touched.  Pure, so the host test can read the plan and
    /// so the command can print what it means to do before doing it.
    ///
    /// The trial's own GGTT entries are deliberately absent: they are not
    /// adopted state, and they go back through [`Trial::finish`] rather than
    /// [`Trial::restore`] (see `RANK_MAP`).
    pub fn schedule(found: &Found, want: Want, msi_ctl: Option<Reg>) -> (Vec<Keep>, Vec<Write0>) {
        let pipe = found.pipe;
        let pb = regs::pipe_base(pipe);
        let plane = regs::plane_base(pipe, 1);
        let block = regs::de_pipe_int(pipe);
        let pending = regs::pending_bit(pipe);
        let mut plan: Vec<Write0> = Vec::new();
        // The interrupt block, in the order the notes give it: clear what is
        // stale, unmask and enable the pipe, then the master's category, then
        // the master enable itself.
        let irq = [
            (block + regs::DE_INT_IIR, 0xFFFF_FFFFu64, RANK_MASK),
            (block + regs::DE_INT_IMR, !EVENTS as u64, RANK_MASK),
            (block + regs::DE_INT_IER, EVENTS as u64, RANK_ENABLE),
            (regs::MASTER_INT_IIR, pending as u64, RANK_MASK),
            (regs::MASTER_INT_IMR, !pending as u64, RANK_MASK),
            (regs::MASTER_INT_IER, pending as u64, RANK_ENABLE),
            (regs::MASTER_INT_CTL, regs::MASTER_ENABLE as u64, RANK_MASTER_CTL),
        ];
        for (off, value, rank) in irq {
            plan.push(Write0 { space: Space::Mmio, off, value, rank });
        }
        let _ = want;
        // Everything the trial may write later is kept now: the cursor's three
        // registers whether or not the cursor half was asked for, and the one
        // plane register a flip writes.  A restore has to be ready for any step
        // the run reached, and being ready means having read it first.
        let mut keep: Vec<Keep> = plan.iter().map(|w| Keep { space: w.space, off: w.off, old: 0, rank: w.rank }).collect();
        for (space, off, rank) in [
            (Space::Mmio, pb + regs::CUR_CTL, RANK_CURSOR),
            (Space::Mmio, pb + regs::CUR_POS, RANK_CURSOR),
            (Space::Mmio, pb + regs::CUR_BASE, RANK_CURSOR_ARM),
            (Space::Mmio, plane + regs::PLANE_SURF_REG, RANK_PLANE_ARM),
            (Space::Pci, PCI_COMMAND, RANK_PCI),
        ] {
            push_keep(&mut keep, space, off, rank);
        }
        if let Some(off) = msi_ctl {
            push_keep(&mut keep, Space::Pci, off, RANK_MSI);
        }
        (keep, plan)
    }

    /// Read every kept register, now, before the first write.
    pub fn read_keeps<R: Regs + ?Sized, C: Cfg + ?Sized>(&mut self, r: &mut R, cfg: &mut C) {
        read_keeps(&mut self.keeps, r, cfg);
    }

    pub fn keeps(&self) -> &[Keep] {
        &self.keeps
    }

    pub fn plan(&self) -> &[Write0] {
        &self.plan
    }

    /// The engine for a gate that passed, a schedule that was read, and memory
    /// that is in place.
    pub fn new(want: Want, found: Found, setup: Setup, keeps: Vec<Keep>, plan: Vec<Write0>, now_us: u64) -> Self {
        Trial {
            want,
            found,
            setup,
            keeps,
            plan,
            primed_rows: 0,
            phase: Phase::Idle,
            need: Need::Nothing,
            why: Ended::Running,
            refusals: Vec::new(),
            cursor_refused: None,
            tally: Tally::ZERO,
            started_us: now_us,
            // Not begun: the limit runs from the first flip done, or from the
            // cursor going up, which is the first thing the run shows.
            deadline_us: 0,
            last_blank_us: 0,
            // The clock is armed from the moment the trial exists, and the command
            // moves it to the moment the plan goes on the machine.
            armed_us: now_us,
            clock_armed: true,
            first_shown_us: 0,
            shown_from_us: 0,
            ever_showing: false,
            pools: [Pool::EMPTY; 2],
            shown: KERNEL,
            slot: 0,
            pending: false,
            job_out: false,
            cur: None,
            cur_x: 0,
            cur_y: 0,
            cur_on: false,
            cur_probe: 0,
            stop: false,
            copy_asked: false,
        }
    }

    /// Make the arming writes.  After this the trial owns nothing the screen
    /// shows, and waits for a vertical blank to say the message path works.
    /// The plan's device-window half, and the priming that goes with it.  The
    /// config-space half is [`Trial::arm_pci`], which the caller runs outside this
    /// lock: the config window is behind a lock of its own that the run lock must not
    /// nest, and the notes put those words last in any case.
    pub fn arm_mmio<R: Regs + ?Sized>(&mut self, r: &mut R) {
        apply_mmio(r, &self.plan, &mut self.tally);
        // Only the picture that is about to be shown is primed. The other is left owing
        // a whole re-read, which is cheaper than a second fill and just as correct:
        // the kernel's picture is where the compositor's own copies land every frame,
        // so it is never behind by anything the trial has been told about, and a
        // picture that goes back to it is right by construction.
        self.pools = [Pool::EMPTY; 2];
        self.pools[1 - self.slot] = Pool::WHOLE;
        self.phase = Phase::Arming;
    }

    /// The plan's config-space half: the command register and the MSI message control,
    /// in that order, which is the order the notes give them.  This is the end of the
    /// arming plan, and the plan is dropped here, once.
    pub fn arm_pci<C: Cfg + ?Sized>(&mut self, cfg: &mut C) {
        apply_pci(cfg, &self.plan, &mut self.tally);
        self.plan.clear();
    }

    /// A message from the display: read it, acknowledge it, count it, take the
    /// step it unlocks, and end the trial when its time is up.  Called from the
    /// interrupt handler of the display and from nothing else.  It never touches
    /// config space, because the config window is behind a lock a handler must
    /// not take.
    pub fn on_message<R: Regs + ?Sized>(&mut self, r: &mut R, now_us: u64) -> Need {
        if self.phase == Phase::Idle || self.phase == Phase::Done {
            return self.need;
        }
        let mut port = None;
        match interrupts::service(r, &mut port) {
            None => {
                // Nothing of ours was pending: a shared line, or a message that
                // was already on the bus when the trial masked itself.  The
                // clock is still honest here, and this is the trial's second
                // clock — the first is the core's timer interrupt.
                self.expired(now_us);
            }
            Some(ev) => {
                if ev.underrun {
                    self.tally.underruns += 1;
                    self.why = Ended::Underrun;
                    self.restore(r);
                    return self.need;
                }
                if ev.pipe == self.found.pipe || ev.pipe == 0xFF {
                    if ev.vblank {
                        self.count_blank(now_us);
                        // A blank with a flip owed is a blank without our flip in
                        // it, and the live register says whose picture was scanned
                        // instead.  Nothing is owed before the first arming, so
                        // nothing is missed either.
                        let live = regs::plane_surf(r.read(regs::plane_base(self.found.pipe, 1) + regs::PLANE_SURF_REG)) & !1u32;
                        let ours = live == self.wanted_surface();
                        if ours && !self.pending {
                            self.tally.blanks_live += 1;
                        }
                        if self.pending && self.tally.arms > 0 {
                            self.tally.blanks += 1;
                            if ours {
                                self.tally.blanks_ours += 1;
                            } else {
                                self.tally.blanks_firmware += 1;
                            }
                        }
                        self.step(r, now_us);
                    }
                    if ev.flip_done & 1 != 0 {
                        self.flip_done(now_us);
                    }
                }
                self.expired(now_us);
                if self.stop && self.phase != Phase::Restored {
                    self.restore(r);
                }
            }
        }
        self.need
    }

    /// The timer interrupt's own entry, which is how the time limit works with
    /// the desktop not involved at all.  With the limit gone the state goes back
    /// *here*, in the handler, and the caller is only told afterwards; the PCI
    /// words go back when the command next runs, because they need a lock a
    /// handler cannot take.
    /// Start the run's own clock.  The limit begins when the plan goes on the machine,
    /// so it never counts the page allocation, the caching change or the entry search.
    pub fn run_started_at(&mut self, now_us: u64) {
        self.armed_us = now_us;
        self.clock_armed = true;
        self.deadline_us = 0;
        // Putting the pointer on the screen is a thing shown, as soon as the plan is
        // applied; the flips have to wait for a blank.
        if !self.want.flip {
            self.shown_from(now_us);
        }
    }

    /// The bound on getting the first thing on screen, microseconds: twice the
    /// slowest vertical blank seen so far, never under one frame, never over two
    /// seconds.  A 400-line pipe at 48 Hz may take a frame and a half to arm; a
    /// scanner that has not moved in twice the slowest blank yet is not going to.
    pub fn start_bound_us(&self) -> u64 {
        self.frame_us().saturating_mul(2).clamp(START_MIN_US, START_US)
    }

    /// The frame time the engine is running at, microseconds: the slowest vertical
    /// blank gap it has measured, never below the 60 Hz default until a gap has been
    /// seen.  The pointer's two-frame rule is measured against this, which is what
    /// makes it two frames and not two seconds.
    pub fn frame_us(&self) -> u64 {
        match (self.tally.min_gap_us, self.tally.max_gap_us) {
            (0, 0) => 16_700,
            (0, mx) => mx,
            (mn, mx) => mn.max(mx),
        }
    }

    pub fn on_alarm<R: Regs + ?Sized>(&mut self, r: &mut R, now_us: u64) -> Need {
        if self.phase == Phase::Idle || self.phase == Phase::Done || self.phase == Phase::Restored {
            return self.need;
        }
        self.expired(now_us);
        if self.tally.vblanks == 0 && now_us >= self.started_us.saturating_add(SILENT_US) {
            self.why = Ended::Silent;
            self.stop = true;
        }
        if self.stop {
            self.restore(r);
        }
        self.need
    }

    /// Acknowledge plane 1's flip done, which is the only thing that releases a
    /// picture for the next frame to be copied into.
    fn flip_done(&mut self, now_us: u64) {
        if !self.pending {
            return;
        }
        self.pending = false;
        self.tally.flips += 1;
        self.shown_from(now_us);
    }

    /// The run's time limit begins at the first thing it showed.
    fn shown_from(&mut self, now_us: u64) {
        if self.first_shown_us != 0 {
            return;
        }
        self.first_shown_us = now_us;
        self.shown_from_us = now_us.saturating_sub(self.armed_us);
        self.deadline_us = now_us.saturating_add(self.want.seconds.saturating_mul(1_000_000));
    }

    /// One vertical blank.  A blank is not a thing this run showed, so it does not
    /// start the run's own clock: that waits for a flip done or the cursor going up,
    /// and a pipe that blanks while our copies never land is answered by
    /// [`Trial::start_bound_us`], not by the time limit.
    fn count_blank(&mut self, now_us: u64) {
        self.tally.vblanks += 1;
        if self.last_blank_us != 0 {
            let gap = now_us.saturating_sub(self.last_blank_us);
            if self.tally.min_gap_us == 0 || gap < self.tally.min_gap_us {
                self.tally.min_gap_us = gap;
            }
            if gap > self.tally.max_gap_us {
                self.tally.max_gap_us = gap;
            }
        }
        self.last_blank_us = now_us;
    }

    fn expired(&mut self, now_us: u64) {
        if self.why != Ended::Running {
            return;
        }
        if self.deadline_us == 0 {
            // The limit has not begun.  Before the plan is on the machine there is no
            // clock at all -- getting the pages, changing their type and filling a
            // picture are the caller's business, and none of them are the screen's
            // fault.  After it, the bound on showing something answers.
            if self.clock_armed && now_us >= self.armed_us.saturating_add(self.start_bound_us()) {
                self.why = Ended::Unshown;
                self.stop = true;
            }
            return;
        }
        if self.why == Ended::Running && now_us >= self.deadline_us {
            self.why = Ended::Time;
            self.stop = true;
        }
    }

    /// The step one vertical blank unlocked.  Only register writes happen here;
    /// the long copy is asked for and done in a normal place.
    fn step<R: Regs + ?Sized>(&mut self, r: &mut R, now_us: u64) {
        match self.phase {
            Phase::Arming => {
                // The first vertical blank of this pipe with the interrupts on
                // is the proof the message path works.  Until it, the trial has
                // changed nothing the screen shows.
                if self.want.flip {
                    self.phase = Phase::Filling;
                    if !self.copy_asked {
                        self.copy_asked = true;
                        self.need = Need::CopyAll;
                    }
                } else {
                    self.probe_cursor(r);
                }
            }
            Phase::Filling => {
                // Waiting for the copy, which somebody else is doing.
            }
            Phase::ProbingCursor => {
                // The mode and position latched on this blank with the enable
                // bit clear, so the screen has not changed and the read-back is
                // safe to take.
                self.check_cursor(r);
                if self.phase == Phase::CursorReady {
                    self.start_running(r, now_us);
                }
            }
            Phase::CursorReady => {
                self.start_running(r, now_us);
            }
            _ => {}
        }
    }

    /// Write the cursor's mode and position with the enable bit clear, and wait
    /// one blank for them to latch.  The pointer is not on the screen and cannot
    /// be made worse by this.
    fn probe_cursor<R: Regs + ?Sized>(&mut self, r: &mut R) {
        self.cur_probe = CURSOR_MODE_ARGB128;
        self.cur_x = self.cur.map_or(0, |i| i.x);
        self.cur_y = self.cur.map_or(0, |i| i.y);
        self.write_cursor(r, self.cur_probe);
        self.phase = Phase::ProbingCursor;
    }

    /// `CUR_POS`, `CUR_CTL`, `CUR_BASE`, in that order: the base is last because
    /// that is the write that arms the double-buffered pair (Broxton Vol 7 p.69).
    fn write_cursor<R: Regs + ?Sized>(&mut self, r: &mut R, ctl: u32) {
        let b = regs::pipe_base(self.found.pipe);
        r.write(b + regs::CUR_POS, regs::cur_pos(self.cur_x, self.cur_y));
        r.write(b + regs::CUR_CTL, ctl);
        r.write(b + regs::CUR_BASE, regs::cur_base(self.setup.image_ggtt));
        self.tally.writes += 3;
        // Anything that aims an enabled plane at our image is a read the scanner may
        // take later, whatever the base register says by the end.
        self.ever_showing |= ctl & regs::CURSOR_ENABLE != 0;
    }

    /// The read-back that decides whether the cursor half runs at all.  Vol 2b
    /// prints no cursor table (docs section 10), so the field's position is an
    /// assumption, and an assumption about a register that can starve a pipe is
    /// checked before it is trusted.  The enable bit is still clear here, so a
    /// refusal costs nothing the eye can see.
    fn check_cursor<R: Regs + ?Sized>(&mut self, r: &mut R) {
        let got = r.read(regs::pipe_base(self.found.pipe) + regs::CUR_CTL);
        let want = self.cur_probe;
        if got & 0x3F != want & 0x3F {
            self.cursor_refused = Some(No::CursorMode(want, got));
            if !self.want.flip {
                self.why = Ended::Refused;
                self.stop = true;
            }
            self.phase = Phase::CursorReady;
            return;
        }
        self.phase = Phase::CursorReady;
    }

    /// The pointer goes on, the first flip goes out, and the trial is running.
    ///
    /// The image is already in the buffer the cursor plane reads, because
    /// [`Trial::prime_cursor`] put it there before the first write: enabling a
    /// cursor whose buffer is still the allocator's zeroes makes the pointer
    /// invisible until its shape changes, which is not a trial of a pointer.
    /// The cursor plane, enabled and aimed at the trial's image: the first thing a
    /// run without flips shows.
    fn start_running<R: Regs + ?Sized>(&mut self, r: &mut R, now_us: u64) {
        // For a run that puts the pointer on the screen, this is the first thing it
        // showed, and its clock starts here; a run that flips has shown nothing until a
        // blank says the arming write reached the screen.
        if self.want.cursor {
            self.shown_from(now_us);
        }
        if self.want.cursor && self.cursor_refused.is_none() && !self.cur_on {
            self.cur_x = self.cur.map_or(0, |i| i.x);
            self.cur_y = self.cur.map_or(0, |i| i.y);
            self.write_cursor(r, regs::CURSOR_ENABLE | self.cur_probe);
            self.cur_on = true;
        }
        if self.want.flip {
            self.flip_to(r, self.setup.back_ggtt[0]);
            self.slot = 1;
        }
        self.phase = Phase::Running;
    }

    /// The pointer's image, copied into the aligned buffer and written back, before
    /// the plane is enabled.  Called once, by the thread that put the trial
    /// together, with the pointer descriptor the pointer's owner gave it.
    pub fn prime_cursor<M: Mem + ?Sized>(&mut self, m: &mut M, img: Image) {
        self.cur = Some(img);
        self.cur_x = img.x;
        self.cur_y = img.y;
        if self.want.cursor && self.cursor_refused.is_none() {
            self.load_image(m, &img);
        }
    }

    /// The one write that shows a picture.  `PLANE_SURF` arms the whole
    /// double-buffered set for the next vertical blank (Kaby Vol 2c Pt2
    /// p.607-609, docs section 3), so this is a flip, and its completion is the
    /// flip-done interrupt — never a read of the register back.
    fn flip_to<R: Regs + ?Sized>(&mut self, r: &mut R, ggtt: u32) {
        r.write(regs::plane_base(self.found.pipe, 1) + regs::PLANE_SURF_REG, regs::plane_surf(ggtt));
        self.tally.arms += 1;
        self.pending = true;
        self.shown = match ggtt {
            g if g == self.setup.back_ggtt[0] => 0,
            g if g == self.setup.back_ggtt[1] => 1,
            _ => KERNEL,
        };
    }

    /// The whole-picture copy has been done by the caller.  The cursor probe is
    /// register work and small, so take it here too rather than wait for a blank
    /// that would only delay the same two writes.
    pub fn copied<R: Regs + ?Sized>(&mut self, r: &mut R) {
        if self.phase != Phase::Filling {
            return;
        }
        self.need = Need::Nothing;
        if self.want.cursor {
            self.probe_cursor(r);
        } else {
            self.phase = Phase::CursorReady;
        }
    }

    /// A frame the desktop flushed.  `plain_us` is what the compositor's own
    /// copy of these rectangles cost, measured by the caller, so the report can
    /// set the trial's cost against the cost of not running it.
    ///
    /// The rule: the frame is copied into the picture that is not shown, and
    /// what the frame before changed goes with it, because that picture is one
    /// frame older.  Both are on one list, so neither can be forgotten.
    /// A frame the compositor flushed, with the time its own copy took.  The
    /// engine records what both of its pictures missed and, when nothing is
    /// waiting, says what to copy: the caller does the copying outside the lock it
    /// took to ask, with its own interrupts on, and comes back for the one register
    /// write with [`Trial::frame_flushed`].  Nothing here copies and nothing here
    /// writes a register while a lock is held.
    ///
    /// A frame that arrives while a flip is still waiting is joined to the next one:
    /// its damage stays on the pools, the count says so, and the picture that
    /// eventually goes up carries it.  When the flip is answered and something is
    /// still left over, [`Trial::flush_owed`] says so and the *command's* thread —
    /// never a handler — asks for the copy again.
    pub fn frame_ask(&mut self, src: u64, stride: u32, rects: &[Rect4], plain_us: u64) -> Option<Job> {
        if self.phase == Phase::Filling {
            // A frame the run did not ask for, flushed while the first fill had the
            // picture owed.  It is recorded and counted, and the answer is still that
            // the whole picture is owed -- which is what the fill goes on doing, from
            // this buffer rather than the one it started at.  Nothing is copied here:
            // the fill is the copy, and a band of it may already be half done.
            for q in rects {
                self.push(q, src, stride);
            }
            self.tally.frames += 1;
            self.tally.plain_us += plain_us;
            self.need = Need::CopyAll;
            return None;
        }
        if self.phase != Phase::Running {
            return None;
        }
        self.tally.frames += 1;
        self.tally.plain_us += plain_us;
        for q in rects {
            self.push(q, src, stride);
        }
        if self.pending || self.job_out {
            // The damage is in both pools already, so this frame goes out with the
            // next copy rather than starting a second one.
            self.tally.joins += 1;
            return None;
        }
        self.next_job(src, stride)
    }

    /// What the command's thread asks for when a flip has been answered and the
    /// pools still hold damage: the same job shape, from the same pools, and it is
    /// paid outside the lock like any other.  A box copy reads the buffer it was
    /// flushed out of; `src` and `stride` say where to read a whole re-read from.
    pub fn owed_job(&mut self, src: u64, stride: u32) -> Option<Job> {
        if self.phase != Phase::Running || self.pending || self.job_out {
            return None;
        }
        if self.pools[self.slot].empty() && !self.pools[self.slot ^ 1].empty() {
            self.slot ^= 1;
        }
        if self.pools[self.slot].empty() {
            return None;
        }
        self.next_job(src, stride)
    }

    /// The job for the picture that is not on the screen, taking its pool.
    /// `src` and `stride` are the caller's cached copy of the whole desktop, if it has
    /// one: a whole re-read out of the firmware's write-combining picture costs six
    /// times what the same bytes cost out of that buffer, and a re-read is the longest
    /// turn a run takes.
    fn next_job(&mut self, src: u64, stride: u32) -> Option<Job> {
        let slot = self.slot;
        let mut job = Job::empty();
        job.dst = self.setup.back_bus[slot];
        // One answer to "where does a read of the whole picture come from", for the
        // boxes the list holds as well as for the re-read: the buffer the caller named,
        // at its pitch, and the firmware's picture only when it named none.  The
        // re-read is the shape the list cannot describe, not a different source.
        let (src_bus, src_stride) = if src == 0 || stride == 0 { (self.setup.fb_bus, self.found.stride) } else { (src, stride) };
        job.src_bus = src_bus;
        job.src_stride = src_stride;
        job.width = u32::from(self.found.width);
        job.height = u32::from(self.found.height);
        job.ggtt = self.setup.back_ggtt[slot];
        job.slot = slot;
        job.stride = self.found.stride;
        self.pools[slot].take_into(&mut job);
        self.tally.whole += job.rereads;
        // Out the door: nothing else is handed over until this one is paid for,
        // whichever picture it was for.
        self.job_out = true;
        // Both pictures are behind, and the one being filled now is the one that
        // will be on screen next; the other keeps its own list for its own turn.
        Some(job)
    }

    /// The copy has been made: arm the picture.  This is the only place the plane's
    /// surface is written during a run, and it does nothing at all once the trial
    /// has ended, which is what makes a copy that outlived its own frame harmless.
    pub fn frame_flushed<R: Regs + ?Sized>(&mut self, r: &mut R, job: &Job) {
        // The job is back with us whether or not anything is armed with it, and the
        // copy it described has been made either way: the early return below is the
        // one that must not leave the flag set, or the run could never copy again.
        self.job_out = false;
        if self.phase != Phase::Running || job.ggtt == 0 {
            return;
        }
        self.flip_to(r, job.ggtt);
        self.shown = job.slot;
        self.slot = job.slot ^ 1;
        self.tally.copy_bytes += Self::job_bytes(job);
    }

    /// Whether the trial's own picture is the one in frame, for the report and the
    /// checks.  2 is the kernel's picture.
    pub fn shown(&self) -> usize {
        self.shown
    }

    /// Add a damaged box to both pictures' pools: each of them missed it, and each
    /// of them will be copied from the buffer it was flushed out of.
    fn push(&mut self, r: &Rect4, src: u64, stride: u32) {
        if r.2 == 0 || r.3 == 0 {
            return;
        }
        let q = Dirty { x: r.0, y: r.1, w: r.2, h: r.3, src, stride };
        for pool in self.pools.iter_mut() {
            pool.push(q);
        }
    }

    /// Something is left to show, and only a thread can pay for it.
    pub fn flush_owed(&mut self) -> bool {
        // A copy already out rules out a second one, and a frame waiting for its flip
        // rules out a copy: either way the caller is told there is nothing to do, and
        // what is owed stays in the pool for the next turn.
        if self.pending || self.job_out {
            return false;
        }
        !self.pools[0].empty() || !self.pools[1].empty()
    }

    /// What the caller has to read for a job: the cached buffer a job's boxes came
    /// out of, or the kernel's picture when the whole thing is owed.
    pub fn job_src(job: &Job) -> (u64, u32) {
        if job.whole || job.n == 0 {
            (job.src_bus, job.src_stride)
        } else {
            (job.boxes[0].src, job.boxes[0].stride)
        }
    }

    /// Pay for a job: the damaged boxes again, out of the buffer they were flushed
    /// from, into the picture that is not on the screen.  Row by row, the only shape
    /// a damage list has, and the copy the kernel makes outside its lock.  Bytes, for
    /// the tally.
    ///
    /// The source is never the write-combining framebuffer: WC memory is weakly
    /// ordered and not cached for reading, so loads from it cost a memory operation
    /// each (docs/intel-gpu.md §3, "WC memory is not cached for reading: loads miss
    /// and go to memory").  `src` says which cached buffer each box came out of, and a
    /// job that has boxes from more than one source re-reads the whole picture rather
    /// than guess.
    pub fn copy_job<M: Mem + ?Sized>(job: &Job, m: &mut M) -> u64 {
        let (src, stride) = Self::job_src(job);
        let (width, height, pitch) = (job.width, job.height, job.stride);
        let mut bytes = 0u64;
        if job.whole {
            for y in 0..height {
                let n = u64::from(width) * 4;
                m.copy(job.dst + u64::from(y) * u64::from(pitch), src + u64::from(y) * u64::from(stride), n as usize);
                bytes += n;
            }
        } else {
            for b in job.boxes.iter().take(job.n) {
                if b.x >= width || b.y >= height || b.w == 0 || b.h == 0 {
                    continue;
                }
                let (w, h) = (b.w.min(width - b.x), b.h.min(height - b.y));
                for row in 0..h {
                    let n = u64::from(w) * 4;
                    m.copy(
                        job.dst + u64::from(b.y + row) * u64::from(pitch) + u64::from(b.x) * 4,
                        b.src + u64::from(b.y + row) * u64::from(b.stride) + u64::from(b.x) * 4,
                        n as usize,
                    );
                    bytes += n;
                }
            }
        }
        bytes
    }

    /// The bytes a job will move.  Counted by [`Trial::frame_flushed`] rather than by
    /// the copy, because the copy is the caller's and runs outside this lock, and the
    /// tally has to be the same whichever of them walked the list.
    pub fn job_bytes(job: &Job) -> u64 {
        let (width, height) = (job.width, job.height);
        if job.whole {
            return u64::from(width) * 4 * u64::from(height);
        }
        let mut bytes = 0u64;
        for b in job.boxes.iter().take(job.n) {
            if b.x >= width || b.y >= height {
                continue;
            }
            bytes += u64::from(b.w.min(width - b.x)) * 4 * u64::from(b.h.min(height - b.y));
        }
        bytes
    }

    /// The same load, `rows` of it starting at row `first`, for a caller that cannot
    /// hold a lock across a whole picture.  Row boundaries are the only split that
    /// cannot cut a damaged box in half, so this is the grain the kernel copies in;
    /// it is also the grain the host test counts, which is how the claim is checked.
    /// Cost: `rows * stride` bytes, and the tally carries the same total either way.
    /// The next band of the first fill, as plain numbers: what to read, what to write,
    /// how many rows.  Asking costs no copy and no register write, which is what lets
    /// the caller do the copying *outside* the lock that guards the trial and come back
    /// with [`Trial::banded`].  `budget` is the caller's grain, in rows, and `src` is
    /// the buffer to read with `stride` bytes per row: the caller knows whether that is
    /// the compositor's buffer or the firmware's picture, the engine cannot.
    pub fn prime_ask(&self, budget: u64, src: u64, stride: u32) -> Option<Band> {
        if self.phase != Phase::Filling || self.primed_rows >= u64::from(self.found.height) {
            return None;
        }
        let height = u64::from(self.found.height);
        let first = self.primed_rows;
        let rows = budget.min(height - first).max(1);
        let (src, stride) = if src == 0 || stride == 0 { (self.setup.fb_bus, self.found.stride) } else { (src, stride) };
        Some(Band { first, rows, dst: self.setup.back_bus[self.slot], src, pitch: self.found.stride, src_pitch: stride })
    }

    /// A band the caller copied on its own, accounted for: the tally and the position,
    /// and the latch when the picture is whole.  This is the half of [`Trial::copy_rows`]
    /// that needs the lock; the half that needs the memory bus is not here.
    pub fn banded<R: Regs + ?Sized>(&mut self, r: &mut R, band: Band) {
        self.primed_rows = (self.primed_rows + band.rows).min(u64::from(self.found.height));
        self.tally.copy_bytes += band.rows * u64::from(band.pitch);
        if self.primed_rows >= u64::from(self.found.height) {
            self.copied(r);
        }
    }

    /// Where the first fill has got to, for a caller that wants to show progress or
    /// restart after a refusal.
    pub fn primed(&self) -> u64 {
        self.primed_rows
    }

    /// Copy a band of rows into the picture that is about to be shown, reading the
    /// kernel's, all under the caller's lock.  This is the one-call shape of the first
    /// fill and the shape the host checks measure; the kernel splits it into
    /// [`Trial::prime_ask`] and [`Trial::banded`] so that no copy happens inside the
    /// lock, which is the same reason the damage list is paid outside it.
    ///
    /// The other picture keeps its whole-re-read marker until its turn.
    pub fn copy_rows<M: Mem + ?Sized>(&mut self, m: &mut M, first: u64, rows: u64) {
        let (height, stride) = (u64::from(self.found.height), u64::from(self.found.stride));
        let last = (first + rows).min(height);
        let to = self.setup.back_bus[self.slot];
        for row in first..last {
            m.copy(to + row * stride, self.setup.fb_bus + row * stride, stride as usize);
        }
        self.tally.copy_bytes += (last - first) * stride;
    }

    /// The pointer moved, or its image changed.  With the hardware plane on, a
    /// move is two register writes — the position and the base that arms it —
    /// and no redraw anywhere.  A changed image is copied into the trial's own
    /// aligned buffer and written back from the cache first; the module header
    /// says why, and what it costs.
    pub fn on_pointer<R: Regs + ?Sized, M: Mem + ?Sized>(&mut self, r: &mut R, m: &mut M, img: Image, image_changed: bool) {
        if !self.want.cursor || self.cursor_refused.is_some() {
            return;
        }
        self.cur = Some(img);
        if self.phase != Phase::Running {
            return;
        }
        let (x, y) = if img.visible && img.w != 0 {
            (img.x, img.y)
        } else {
            // Off the pipe, so the hardware clips the whole box away.  The image
            // stays loaded, and showing the pointer again costs two writes.
            (self.found.width as i16 + BOX as i16, self.found.height as i16 + BOX as i16)
        };
        if image_changed {
            self.load_image(m, &img);
        }
        if x == self.cur_x && y == self.cur_y && self.cur_on && !image_changed {
            return;
        }
        self.cur_x = x;
        self.cur_y = y;
        self.write_cursor(r, regs::CURSOR_ENABLE | self.cur_probe);
        self.cur_on = true;
        self.tally.moves += 1;
    }

    /// The pointer image, copied into the aligned buffer the plane reads and
    /// written back from the processor's cache.  `src/cursor.rs` keeps a
    /// `SIDE`x`SIDE` ARGB image whose drawn part is `w` x `h` at the top-left,
    /// and the hardware box is 128x128 with no stride register, so the copy is
    /// row for row and the rest of the box is zeroed — which is transparent in
    /// ARGB, so it cannot be seen.
    fn load_image<M: Mem + ?Sized>(&mut self, m: &mut M, img: &Image) {
        let side = BOX as usize;
        let row = side * 4;
        let drawn = (img.w as usize).min(side);
        for y in 0..side {
            let dst = self.setup.image_bus + y as u64 * row as u64;
            if y < img.h as usize {
                m.copy(dst, img.addr + y as u64 * img.stride as u64, drawn * 4);
                if drawn < side {
                    m.zero(dst + drawn as u64 * 4, row - drawn * 4);
                }
            } else {
                m.zero(dst, row);
            }
        }
        m.clean(self.setup.image_bus, side * row);
        self.tally.images += 1;
        self.tally.copy_bytes += side as u64 * row as u64;
    }

    /// Mask the sources: the pipe's events, the master's category, the master
    /// enable, and whatever is latched.  A restore always starts here, which is
    /// Kaby Vol 12 p.142's order for a service pass — disable at the master,
    /// then read what is pending, then clear it.
    pub fn mask<R: Regs + ?Sized>(&mut self, r: &mut R) {
        let block = regs::de_pipe_int(self.found.pipe);
        r.write(block + regs::DE_INT_IMR, 0xFFFF_FFFF);
        r.write(regs::MASTER_INT_IMR, 0xFFFF_FFFF);
        r.write(regs::MASTER_INT_CTL, 0);
        for off in [block + regs::DE_INT_IIR, regs::MASTER_INT_IIR] {
            let seen = r.read(off);
            if seen != 0 {
                r.write(off, seen);
            }
        }
        self.tally.writes += 5;
    }

    /// Give the display state back.  One function, one order, and the normal
    /// end, every error and the time limit all come through it.
    ///
    /// The kept registers go back by rank and then by address, so the plane's
    /// arming write is last for the plane, `CUR_BASE` last for the cursor, and
    /// the interrupt words return to what the firmware left.  The trial's own
    /// GGTT entries are the one thing `restore` does not touch: it has to be
    /// safe from an interrupt, at a moment when the plane may still be scanning
    /// the second picture.  Config space is not touched either, because the
    /// window is behind a lock a handler must not take; [`Trial::restore_pci`]
    /// does those, and the command path calls both.
    pub fn restore<R: Regs + ?Sized>(&mut self, r: &mut R) {
        if self.phase == Phase::Idle || self.phase == Phase::Done || self.phase == Phase::Restored {
            self.stop = true;
            return;
        }
        self.mask(r);
        for i in 0..self.keeps.len() {
            let k = self.keeps[i];
            if k.space != Space::Mmio {
                continue;
            }
            r.write(k.off, k.old as u32);
            self.tally.restores += 1;
        }
        self.pools = [Pool::WHOLE; 2];
        self.pending = false;
        self.job_out = false;
        self.cur_on = false;
        self.shown = KERNEL;
        self.stop = true;
        self.need = Need::Over;
        self.phase = Phase::Restored;
    }

    /// The config words, in the same rank order.  Only a thread can call this.
    pub fn restore_pci<C: Cfg + ?Sized>(&mut self, cfg: &mut C) {
        for i in 0..self.keeps.len() {
            let k = self.keeps[i];
            if k.space != Space::Pci {
                continue;
            }
            cfg.write16(k.off, k.old as u32);
            self.tally.restores += 1;
        }
    }

    /// The kept registers in the order the manual wants them given back.
    /// The keep list, already in write-back order: [`read_keeps`] sorted it once, on
    /// a thread, so restoring in an interrupt walks a slice and allocates nothing.
    fn order(&self) -> &[Keep] {
        &self.keeps
    }

    /// The caller's way to end the run now, with a reason: ^C on the command.  The
    /// same path as every other end, which is the one restore function.
    pub fn end_by<R: Regs + ?Sized>(&mut self, why: Ended, r: &mut R) {
        if self.phase == Phase::Idle || self.phase == Phase::Done {
            return;
        }
        if self.why == Ended::Running {
            self.why = why;
        }
        self.stop = true;
        self.restore(r);
    }

    /// The trial's own translations, once the plane is provably back on the
    /// firmware's picture.  The live address comes in as an argument, so the
    /// host test can prove the check is real and the kernel can pass a read.
    /// False means the plane is not back yet and the entries stay up.
    ///
    /// This is the one place the entries go back, and they go back as the words
    /// that were read, not as zeroes: an entry the firmware left not-present but
    /// not empty (the scratch and null-range entries Broxton Vol 4 p.2 allows) is
    /// not the trial's to clear.  Hence [`Trial::add_keep`], which is how the glue
    /// puts an entry on the keep list in the first place.
    pub fn finish<R: Regs + ?Sized>(&mut self, r: &mut R, live: u32, cursor_clear: bool) -> bool {
        if self.phase == Phase::Done {
            return true;
        }
        // Two proofs, both read by the caller: the live surface naming the
        // firmware's picture, and the pointer plane not reading the trial's image.
        // A run that never enabled the cursor needs only the first.
        if self.phase != Phase::Restored || live != self.found.kernel_ggtt || !cursor_clear {
            return false;
        }
        if !self.put_back_maps(r) {
            // An entry that will not take its word back is reported by the
            // caller, which reads it again; the display state is already back and
            // the plane is not scanning these pages.
            return false;
        }
        self.phase = Phase::Done;
        self.need = Need::Over;
        true
    }

    /// Write every kept graphics-page-table entry back, in the order the ranks
    /// give, and read each one after.  False for the first entry that does not
    /// come back saying what was written, which is the caller's to report.
    pub fn put_back_maps<R: Regs + ?Sized>(&mut self, r: &mut R) -> bool {
        let mut ok = true;
        for i in 0..self.keeps.len() {
            let k = self.keeps[i];
            if k.space != Space::Map {
                continue;
            }
            r.write64(k.off, k.old);
            self.tally.restores += 1;
            // The present bit is the one that matters: an entry that took the
            // write and reads back with a different present bit says the
            // aperture is not answering, and the trial must not walk away from an
            // entry the display could still translate.
            if (r.read64(k.off) & 1) != (k.old & 1) {
                self.tally.stuck += 1;
                ok = false;
            }
        }
        ok
    }

    /// Put one more register, config word or page-table entry on the keep list,
    /// before [`Trial::read_keeps`] runs (which is what sorts the list, so an entry
    /// added afterwards would be out of order and is refused).  The glue uses this for the entries it
    /// maps, which are the only writes `restore` deliberately cannot make safe,
    /// and for nothing else.
    pub fn add_keep(&mut self, space: Space, off: Reg, rank: u8) {
        push_keep(&mut self.keeps, space, off, rank);
    }

    /// Which picture the engine believes is in frame: the trial's own, or the
    /// firmware's.  The report prints the count of each, and a check that wants to
    /// count a copy needs to know which half of the rhythm it is standing in.
    pub fn shows_ours(&self) -> bool {
        self.shown != KERNEL
    }

    /// The surface value the trial last armed, for telling whose picture a blank
    /// went out with.
    fn wanted_surface(&self) -> u32 {
        match self.shown {
            0 => self.setup.back_ggtt[0],
            1 => self.setup.back_ggtt[1],
            // Nothing of ours is armed, so whatever the register names is not ours.
            _ => u32::MAX,
        }
    }

    /// Whether the hardware pointer is on, which after a refusal it never is.
    pub fn cursor_running(&self) -> bool {
        self.cur_on
    }

    /// Whether a `PLANE_SURF` write is waiting for its flip-done interrupt, which is
    /// the only thing that releases the picture it left behind.
    pub fn waiting(&self) -> bool {
        self.pending
    }

    /// How many registers the restore gives back, and how many entries it leaves for
    /// [`Trial::finish`].  Counted off the keep list itself, which the tail does not
    /// empty, so the report still says what the run read after the machine is back.
    pub fn kept(&self) -> (usize, usize) {
        let maps = self.keeps.iter().filter(|k| k.space == Space::Map).count();
        (self.keeps.len() - maps, maps)
    }

    pub fn stopped(&self) -> bool {
        self.stop
    }

    pub fn running(&self) -> bool {
        self.phase == Phase::Running
    }

    /// Whether the screen is showing the trial's own picture.
    pub fn ours_live(&self) -> bool {
        self.shown != KERNEL
    }

    pub fn deadline_us(&self) -> u64 {
        self.deadline_us
    }

    /// The clock the alarm should be armed for next: the trial's deadline, but
    /// no later than a quarter second out, so a displaced alarm re-checks soon
    /// instead of being lost.  Cheap — the handler re-arms once a blank.
    pub fn next_alarm_us(&self, now_us: u64) -> u64 {
        self.deadline_us.min(now_us.saturating_add(250_000))
    }

    /// The frame count the trial paid for, for the caller's own timing.
    pub fn add_trial_us(&mut self, us: u64) {
        self.tally.trial_us += us;
    }

    /// The report: the gate, the counters, the cost, and where the trial had to
    /// guess.
    pub fn report<W: Write + ?Sized>(&self, out: &mut W, device: u16, extra: &[(&'static str, String)]) -> core::fmt::Result {
        writeln!(out, "=== igd try: 0000:00:02.0 (8086:{device:04x}) {} for {} s ===", self.want.name(), self.want.seconds)?;
        for (name, value) in extra {
            writeln!(out, "{name}: {value}")?;
        }
        if !self.refusals.is_empty() {
            write!(out, "{}", crate::igd::glue::refusal_speech(false))?;
            for n in &self.refusals {
                writeln!(out, "  - {}", n.text())?;
            }
            return Ok(());
        }
        writeln!(
            out,
            "gate: passed; pipe {}, plane 1 {}x{} stride {} B, linear, 32 bpp, graphics address {:08X}, vtotal {}",
            ["A", "B", "C"][self.found.pipe as usize],
            self.found.width,
            self.found.height,
            self.found.stride,
            self.found.kernel_ggtt,
            self.found.vtotal
        )?;
        writeln!(out, "  plane 1 watermark {:08X} buffer {:08X}; cursor watermark {:08X}", self.found.wm0, self.found.buf_cfg, self.found.cur_wm)?;
        let (kept, maps) = self.kept();
        writeln!(
            out,
            "state: {kept} registers read and kept before the first write; {maps} GGTT entries belong to the trial and go back at the end, not in the restore"
        )?;
        if let Some(n) = &self.cursor_refused {
            writeln!(out, "refused while running: {}", n.text())?;
        }
        writeln!(out, "ended: {}", self.why.text())?;
        writeln!(
            out,
            "start: {} us from the plan to the first thing this run showed{}",
            self.shown_from_us,
            if self.first_shown_us == 0 { ", which is to say it never showed anything" } else { "" }
        )?;
        writeln!(out, "restore: {} writes back, phase {:?}", self.tally.restores, self.phase)?;
        // The tally of this trial and no other: the counters are in the struct being
        // printed, so a report cannot say zero for numbers it never read.
        writeln!(
            out,
            "damage: {} frames, {} arms, {} flips, {} blanks with no flip in them ({} with the firmware's surface live, {} with ours), \
             {} blanks with our picture on screen and nothing owed, \
             {} writes, {} given back, {} pictures write-combining, {} us of this trial's work against {} us the compositor \
             spent on the same {} frames itself, {} frames joined to a later copy, {} re-reads of the whole picture",
            self.tally.frames,
            self.tally.arms,
            self.tally.flips,
            self.tally.blanks,
            self.tally.blanks_firmware,
            self.tally.blanks_ours,
            self.tally.blanks_live,
            self.tally.writes,
            self.tally.restores,
            self.tally.caching,
            self.tally.trial_us,
            self.tally.plain_us,
            self.tally.frames,
            self.tally.joins,
            self.tally.whole
        )?;
        if self.tally.blanks != 0 {
            writeln!(
                out,
                "blanks: {} of them, {} us to {} us apart, {} with our picture on screen and nothing owed; a re-read of the whole picture is {} bytes",
                self.tally.blanks,
                self.tally.min_gap_us,
                self.tally.max_gap_us,
                self.tally.blanks_live,
                self.setup.back_pages * 4096
            )?;
        }
        writeln!(out, "vertical blanks: {}, shortest gap {} us, longest {} us", self.tally.vblanks, self.tally.min_gap_us, self.tally.max_gap_us)?;
        writeln!(
            out,
            "flips: {} reached the screen, {} PLANE_SURF writes, {} waiting; the {} picture is armed",
            self.tally.flips,
            self.tally.arms,
            self.pending as u64,
            match self.shown {
                0 => "trial's first",
                1 => "trial's second",
                _ => "kernel's",
            }
        )?;
        writeln!(out, "underruns: {}, frames seen: {}, {} of them joined to the next copy", self.tally.underruns, self.tally.frames, self.tally.joins)?;
        writeln!(out, "copies that took the whole picture because a pool filled: {}", self.tally.whole)?;
        if self.want.cursor {
            writeln!(
                out,
                "pointer: {} moves, {} image loads, {}x{} ARGB box, last at ({}, {}), on screen {}",
                self.tally.moves,
                self.tally.images,
                BOX,
                BOX,
                self.cur_x,
                self.cur_y,
                self.cur_on
            )?;
        }
        let frames = self.tally.frames.max(1);
        writeln!(
            out,
            "cost per frame: the compositor's own copy {} us, with the trial {} us; {} KiB copied in {} frames",
            self.tally.plain_us / frames,
            self.tally.trial_us / frames,
            self.tally.copy_bytes / 1024,
            self.tally.frames
        )?;
        writeln!(out, "writes: {} made by the trial, {} by its restore", self.tally.writes, self.tally.restores)?;
        Ok(())
    }
}

/// A keep list never holds the same register twice, and the first rank asked
/// for is the one it keeps.
fn push_keep(list: &mut Vec<Keep>, space: Space, off: Reg, rank: u8) {
    if !list.iter().any(|k| k.space == space && k.off == off) {
        list.push(Keep { space, off, old: 0, rank });
    }
}

/// Fill in every kept register's current value.  Public because the command
/// prints what it will restore before it restores anything.
/// Fill in every kept register's current value, and put the list in the order the
/// restore will walk it.  The sort happens here, once, on a thread, because
/// [`Trial::restore`] runs in an interrupt handler and must not allocate or sort
/// there — and a 2,000-entry keep list is exactly the size where that matters.
pub fn read_keeps<R: Regs + ?Sized, C: Cfg + ?Sized>(keeps: &mut [Keep], r: &mut R, cfg: &mut C) {
    keeps.sort_by_key(|k| (k.rank, k.off));
    let command = cfg.command();
    let msi = cfg.msi();
    for k in keeps.iter_mut() {
        k.old = match k.space {
            Space::Mmio => r.read(k.off) as u64,
            Space::Map => r.read64(k.off),
            Space::Pci => {
                if k.off == PCI_COMMAND {
                    command as u64
                } else {
                    msi.filter(|(off, _)| *off == k.off).map_or(0, |(_, v)| v as u64)
                }
            }
        };
    }
}

/// Make a list of writes, counting them.
pub fn apply<R: Regs + ?Sized, C: Cfg + ?Sized>(r: &mut R, cfg: &mut C, writes: &[Write0], tally: &mut Tally) {
    apply_mmio(r, writes, tally);
    apply_pci(cfg, writes, tally);
}

/// The plan's device-window half, in the notes' order.  Split from the config half
/// because the config window is behind a lock (`pci::with_config`) that the run lock
/// must not nest, and because the notes put the config words last anyway: the split
/// costs nothing in order and buys the lock rule.
pub fn apply_mmio<R: Regs + ?Sized>(r: &mut R, writes: &[Write0], tally: &mut Tally) {
    for w in writes {
        match w.space {
            Space::Mmio => r.write(w.off, w.value as u32),
            Space::Map => r.write64(w.off, w.value),
            Space::Pci => continue,
        }
        tally.writes += 1;
    }
}

/// The plan's config-space half: the command register and the MSI message control, and
/// nothing else.  Called outside the run lock, by the same thread that took the claim.
pub fn apply_pci<C: Cfg + ?Sized>(cfg: &mut C, writes: &[Write0], tally: &mut Tally) {
    for w in writes {
        if w.space != Space::Pci {
            continue;
        }
        cfg.write16(w.off, w.value as u32);
        tally.writes += 1;
    }
}

/// The config offset of the command register, which is where the PCI Local Bus
/// spec puts it (04h) and which the trial's keep list names so a restore needs
/// no argument for it.  The MSI Message Control offset comes from the
/// capability the scan found, and arrives through [`Trial::schedule`].
pub const PCI_COMMAND: Reg = 0x04;

/// `PLANE_CTL`'s format field to bits per pixel, for the refusal's text only.
fn bpp_of(fmt: u32) -> u32 {
    match fmt {
        0b0100 => 32,
        0b1110 => 16,
        0b0001 | 0b0000 => 12,
        0b1010 | 0b1100 => 8,
        _ => 0,
    }
}

/// The picture in frame that is not the trial's.
pub const KERNEL: usize = 2;

/// The smallest box holding both.
fn union_dirty(a: Dirty, b: Dirty) -> Dirty {
    let (x1, y1) = (a.x.min(b.x), a.y.min(b.y));
    let (x2, y2) = ((a.x + a.w).max(b.x + b.w), (a.y + a.h).max(b.y + b.h));
    Dirty { x: x1, y: y1, w: x2 - x1, h: y2 - y1, src: a.src, stride: a.stride }
}

/// One step of putting a trial onto the machine, and the lock it may hold while it
/// happens.  The glue walks the list forwards to set a trial up and backwards to take one
/// down, and a host test walks it against a fake device, so the order is a table and not
/// the shape of one long function.
///
/// While [`Held::Run`] is held nothing else may be taken, allocated, printed or waited
/// for on another core: not `paging::set_cache` (which shoots down other cores' TLB
/// entries and waits), not the config window, not the heap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// The two pictures and the pointer buffer, from the contiguous heap.
    Pages,
    /// The trial's pictures become write-combining.
    Cache,
    /// The GGTT entries the trial will use are read and found free.
    Entries,
    /// Every register the trial may write is read and kept.
    Keeps,
    /// The entries are written, pointing at the trial's own pages.
    Map,
    /// The PCI function is claimed.
    Claim,
    /// One MSI vector, aimed at the core running the command.
    Msi,
    /// This core's timer guard, armed before any display write.
    Guard,
    /// The pointer plane is taken from the CPU drawing.
    Plane,
    /// The trial is installed under the run lock and the plan is applied.
    Arm,
}

/// What a step is allowed to hold.  The two locks have one rule between them: the
/// pointer's is outermost, because the pointer calls its driver with it held and the
/// driver takes the run lock inside that.  Nothing takes them the other way round.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Held {
    /// Nothing.
    None,
    /// The pointer's own state lock, which its driver may take the run lock inside.
    State,
    /// The run lock, and nothing else.
    Run,
}

/// The order, forwards.  Undoing is the same list backwards, through
/// [`Ledger::undo`](Ledger::undo).
pub const ARM_STEPS: [(Step, Held); 10] = [
    (Step::Pages, Held::None),
    (Step::Cache, Held::None),
    (Step::Entries, Held::None),
    (Step::Keeps, Held::None),
    (Step::Map, Held::None),
    (Step::Claim, Held::None),
    (Step::Msi, Held::None),
    (Step::Guard, Held::None),
    (Step::Plane, Held::State),
    (Step::Arm, Held::Run),
];

/// How far a run got, so every way out knows what it has to give back.
#[derive(Clone, Copy, Default)]
pub struct Ledger {
    taken: usize,
}

impl Ledger {
    /// The step about to be taken, and what it may hold.
    pub fn next(&self) -> Option<(Step, Held)> {
        ARM_STEPS.get(self.taken).copied()
    }

    /// Note that the step just returned by `next` is done.
    pub fn did(&mut self) {
        self.taken = (self.taken + 1).min(ARM_STEPS.len());
    }

    /// How many steps are in place.
    pub fn taken(&self) -> usize {
        self.taken
    }

    /// What to give back, last taken first.  Every way out of a run uses this,
    /// which is the difference between a refusal that cleans up and a refusal that
    /// leaks a write-combining page into the heap.
    ///
    /// It takes `&mut self` and empties the ledger as it reads it: a tail that could
    /// be walked twice would give back memory the heap already owns, which is worse
    /// than a tail that never ran.
    pub fn undo(&mut self) -> alloc::vec::IntoIter<Step> {
        let taken = core::mem::take(&mut self.taken);
        ARM_STEPS[..taken].iter().rev().map(|(s, _)| *s).collect::<alloc::vec::Vec<_>>().into_iter()
    }
}

/// Whether a refusal stops only the pointer half of a run that asked for both.  The
/// watermark, an already-enabled cursor and a missing `CLFLUSH` all say something
/// about the cursor plane and nothing about the picture; `Swap`, the gate's register
/// refusals and the run-wide ones (`NoGuard`, `NoMemory`) say the run cannot be made
/// honest, so they stop it.
pub fn is_cursor_only(n: &No) -> bool {
    matches!(n, No::CursorWatermark(_) | No::CursorOn | No::NoClflush | No::CursorMode(_, _) | No::PlaneBusy)
}

fn union(a: Rect4, b: Rect4) -> Rect4 {
    let x = a.0.min(b.0);
    let y = a.1.min(b.1);
    let r = (a.0 + a.2).max(b.0 + b.2);
    let t = (a.1 + a.3).max(b.1 + b.3);
    (x, y, r - x, t - y)
}

