//! What the trial settles without a board: which runs of graphics entries to take,
//! the order a run gives everything back, who owns its pictures afterwards, and how
//! big one turn of a copy may be.  `kern.rs` keeps the reads, the writes and the
//! memory; every function here is of numbers, which is what lets the host checks
//! drive it with a table of their own and a device that refuses where the real one
//! would not.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::regs;
use super::trial::{Band, Ledger, No, Step, Want};

/// The graphics address table, one entry at a time.  Looking is all a search may do
/// to it, and it looks at nothing above the bound it was given.
pub trait Entries {
    /// The 64-bit word entry `at` holds.
    fn entry(&mut self, at: usize) -> u64;
}

/// The GGTT's entry granularity, and the distance between two entry numbers.
const PAGE: usize = 4096;
/// The first entry the architecturally reserved null range covers.
const NULL_FROM: usize = regs::GGTT_NULL_BASE as usize / PAGE;
/// The last one it covers.
const NULL_THROUGH: usize = regs::GGTT_NULL_END as usize / PAGE;

fn aligned_down(v: usize, align: usize) -> usize {
    v - v % align
}

/// Whether a run touches the null range, which is the firmware's to park a scratch
/// address in at any moment (Broxton Vol 4 p.2).
fn touches_null(start: usize, pages: usize) -> bool {
    start <= NULL_THROUGH && start + pages > NULL_FROM
}

/// Runs of entries that read not-present, taken one after another from one table.  The
/// ceiling moves down whether a look succeeded or failed, which is what stops three calls
/// made before anything is mapped from being handed the same run three times, and keeps
/// each run on the boundary the surface it is for asks for.
pub struct Search<'a> {
    table: &'a mut dyn Entries,
    /// The lowest entry a run may start at.
    floor: usize,
    /// The ceiling of everything still on offer, and the entry above the last run
    /// returned: it only ever moves down, and every run is taken from under it.
    top: usize,
    /// Entries between two looks.
    step: usize,
    /// Looks one call may spend before refusing.
    tries: usize,
    /// Entries read, and looks spent on an entry that was there.  For the report.
    pub reads: usize,
    pub refused: usize,
}

impl<'a> Search<'a> {
    /// A search of `count` entries, from `floor` up, looking `step` entries apart and
    /// `tries` times a call.  A step of zero would look at the same entry forever.
    pub fn new(table: &'a mut dyn Entries, floor: usize, count: usize, step: usize, tries: usize) -> Search<'a> {
        Search { table, floor, top: count.min(regs::GGTT_PTE_COUNT), step: step.max(1), tries: tries.max(1), reads: 0, refused: 0 }
    }

    /// The next `pages` entries, the first on an `align`-entry boundary and every one of
    /// them read and found not present, all below every run this search has returned.
    /// The answer is the run's graphics address, which is its entry index in bytes.
    pub fn run(&mut self, pages: usize, align: usize) -> Option<u32> {
        let align = align.max(1);
        // Candidates are a whole step apart, and the step is a multiple of the alignment
        // so that every one of them begins on a boundary.
        let step = (self.step * align).max(align);
        for _ in 0..self.tries {
            let start = aligned_down(self.top.saturating_sub(pages), align);
            // A run that would hang over the ceiling is not a run the search has room
            // for, and the ceiling is the entries nobody has been given yet.
            if start < self.floor || start.checked_add(pages).is_none_or(|end| end > self.top) {
                return None;
            }
            if touches_null(start, pages) {
                // The range is refused outright: no entry of it is read and no look is
                // spent on it, and it is counted with the other runs the search would
                // not take.  Moving the ceiling under it is the carrying on.
                self.top = NULL_FROM.saturating_sub(1);
                self.refused += 1;
                continue;
            }
            // Spent either way, and so is everything above it: no run can reach past the
            // ceiling, and no lower run comes back into what has already been read.
            self.top = start;
            if self.free(start, pages) {
                return u32::try_from(start as u64 * PAGE as u64).ok();
            }
            self.top = self.top.saturating_sub(step).max(self.floor.saturating_sub(1));
            self.refused += 1;
        }
        None
    }

    /// Every entry of the run, read: present anywhere is not free anywhere.
    fn free(&mut self, start: usize, pages: usize) -> bool {
        if pages == 0 || start.checked_add(pages).is_none_or(|e| e > regs::GGTT_PTE_COUNT) {
            return false;
        }
        for e in start..start + pages {
            self.reads += 1;
            if self.table.entry(e) & regs::GGTT_PTE_PRESENT != 0 {
                return false;
            }
        }
        true
    }
}

/// Which slot holds the trial when its entries have to come down.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    /// The report's: an armed run's trial was lifted out of the lock by the tail.
    Report,
    /// The ready slot's: the run stopped before the trial was ever installed.
    Ready,
}

/// How the entries have to come down.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Descent {
    pub from: Slot,
    /// Whether they come down straight away, with no proof: true when nothing was
    /// ever flipped to them, so no fetch can be reading them.
    pub direct: bool,
}

/// The two lines the report carries about the graphics addresses.  They are counted
/// here because they are the two a reader acts on and they read alike: a refused run is
/// a machine with no room left, a stuck entry is a machine still holding a translation
/// of ours, and the second is a fault while the first is not.
pub fn address_lines(reads: usize, refused_runs: usize, stuck: usize) -> Vec<(&'static str, String)> {
    let mut out = vec![("translations", format!("{reads} GGTT entries read looking for room, {refused_runs} runs refused"))];
    if stuck > 0 {
        out.push(("entries that did not read back as written", format!("{stuck} times")));
    }
    out
}

/// Who owns the trial's pages once the tail has run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Owner {
    /// The heap: they are cached memory again and nothing points at them.
    Heap,
    /// This module, for the boot: the display may still be scanning them, or they are
    /// still write-combining, and either way the heap must not have them.
    Held,
}

/// What the tail does to the machine, one call per fact, in the order the ledger
/// gives.  Every refusal here is a real device saying no, and is what makes the
/// owner [`Owner::Held`] rather than [`Owner::Heap`].
pub trait Machine {
    /// Out of the run lock, the display state given back, the trial left for the
    /// report.
    fn display_back(&mut self);
    fn cursor_back(&mut self);
    fn guard_off(&mut self);
    fn msi_off(&mut self);
    fn claim_off(&mut self);
    /// The trial's entries, down.  True when every one reads back as the word the
    /// firmware left, and the plane is provably not reading them.
    fn entries_down(&mut self, how: Descent) -> bool;
    /// Picture `n`'s caching type, back to what the heap expects.  True when it is
    /// cached now, whether it ever was anything else or not.
    fn caching_back(&mut self, n: usize) -> bool;
    /// The pages.  `Heap` drops them; `Held` keeps them out of the heap for good.
    fn hand_over(&mut self, owner: Owner);
    /// A line the report has to carry.
    fn say(&mut self, text: &str);
}

/// The line for pages that stay out of the heap because their type did not go back.
pub const STILL_COMBINED: &str = "a trial picture could not be mapped back to cached memory, so its pages stay out of the heap\n";
/// The line for pages that stay out because the display may still be reading them.
pub const STILL_LIVE: &str = "the trial's graphics entries did not come back as they were read, so its pages stay out of the heap\n";

/// Whether the run reached the device, which is what decides both where its trial is
/// and whether its entries need a proof to come down.  Read from the ledger before the
/// drain, because after it the ledger is empty.
pub fn armed(log: &Ledger) -> bool {
    log.taken() == crate::igd::trial::ARM_STEPS.len()
}

/// Give back everything a run took, last taken first, and say who owns its pages.
/// `armed` is whether the trial ever reached the device: one that refused on the way has
/// its entries in the ready slot and its writes to undo without proof.
pub fn undo<M: Machine + ?Sized>(m: &mut M, log: &mut Ledger, armed: bool) -> Owner {
    let how = Descent { from: if armed { Slot::Report } else { Slot::Ready }, direct: !armed };
    let mut owner = Owner::Heap;
    // True while nothing of ours is left pointing at memory the heap could reuse.
    let mut maps = true;
    for step in log.undo() {
        match step {
            Step::Arm => m.display_back(),
            Step::Plane => m.cursor_back(),
            Step::Guard => m.guard_off(),
            Step::Msi => m.msi_off(),
            Step::Claim => m.claim_off(),
            // The one step that can leave the display translating freed memory, so
            // the only one whose answer decides what happens to the pages.
            Step::Map => maps = m.entries_down(how),
            Step::Entries | Step::Keeps => {}
            // Asked at `Pages`, which is after this and is the only place the answer
            // is needed: a run that refused here still has to be asked.
            Step::Cache => {}
            Step::Pages => {
                let mut cached = true;
                for n in 0..2 {
                    if !m.caching_back(n) {
                        cached = false;
                        m.say(STILL_COMBINED);
                    }
                }
                if !maps {
                    m.say(STILL_LIVE);
                }
                owner = if maps && cached { Owner::Heap } else { Owner::Held };
                m.hand_over(owner);
            }
        }
    }
    owner
}

/// Nanoseconds per KiB of a copy read out of cached memory — the compositor's own
/// buffer, which is where a frame comes from.  Measured on this code, in the emulator,
/// from the report line of a run with the desktop up: 8.3 MB in the 2898 µs the
/// compositor said its frame cost, 0.35 ns a byte.
pub const NS_CACHED: u64 = 350;
/// The same out of write-combining memory, where every load is a trip of its own and
/// nothing is fetched ahead of it: 16.6 MB of the firmware's picture in the 35135 µs
/// turn that copied it, 2.1 ns a byte.  Six times the price, which is why the two
/// sources are bounded differently.
pub const NS_UNCACHED: u64 = 2_100;
/// The most one turn of the first fill may cost, microseconds — about a thirtieth of a
/// frame at 59.4 Hz, which is what the compositor is waiting for.
pub const BAND_US: u64 = 500;
/// The most one turn may read out of write-combining memory, bytes.  A bound in bytes
/// rather than time, because the figure above is one measurement of one machine and a
/// wrong guess there is a stalled desktop; the trial's own report line carries the rate
/// it actually got, and [`next_rows`] halves a band that cost more than it was allowed.
pub const BAND_BYTES: u64 = 64 * 1024;
/// The most rows one turn may hold however narrow the pitch is, because a band is a
/// row-aligned thing in the engine and 1400 rows of a 1024-byte pitch is a screen.
pub const MAX_ROWS: u64 = 128;

/// What a run's build does at one step: the counterpart of [`Machine`].  A call per step
/// rather than a loop the board writes, because the loop is where a step once skipped its
/// own bookkeeping and the run never came back: there is nowhere to jump from here.
pub trait Steps {
    /// Do `step`, or say why it cannot be done.
    fn at(&mut self, step: Step) -> Result<(), No>;
}

/// Whether a step belongs to a run of these wants.  A run that maps no picture has no
/// caching to change either; skipping it is the step's own answer, not a refusal.
pub fn wanted(want: Want, step: Step) -> bool {
    !(step == Step::Cache && !want.flip)
}

/// Take a trial's worth of machine in the order [`super::trial::ARM_STEPS`] gives, one call
/// per step, and note each one as it is done: the counterpart of [`undo`] and the only
/// place the ledger moves forwards.  A step that cannot be done ends the walk with the
/// ledger stopped where it is, so the tail gives back exactly what was taken.
pub fn take<M: Steps + ?Sized>(m: &mut M, log: &mut Ledger, want: Want) -> Result<(), No> {
    // The rounds are counted off the table, because the walk is only over when the
    // ledger is empty and every round moves it by exactly one.  Asking for more rounds
    // than there are steps can therefore only mean the note was skipped, which is the
    // shape that used to hang a cursor run here: stop, and let the tail give back what
    // was taken.
    for _ in 0..crate::igd::trial::ARM_STEPS.len() + 1 {
        let Some((step, _held)) = log.next() else {
            return Ok(());
        };
        if wanted(want, step) {
            m.at(step)?;
        }
        log.did();
    }
    Err(No::Interrupted)
}

/// Whether the run had written entries by the point its ledger stands at.  `Map` is
/// the first step that writes, and its own failure counts: the words went down and
/// were put back inside the step.
pub fn wrote_entries(log: &Ledger) -> bool {
    log.taken() > crate::igd::trial::ARM_STEPS.iter().take_while(|(s, _)| *s != Step::Map).count()
}

/// The first line of a refusal.  From `Map` on, entries were written and the tail gave
/// them back; before it the display was never touched, and what had been got ready --
/// pages, a caching change, a keep list -- was handed back too.  The two are not one
/// sentence to read, and a reader who cannot tell them apart cannot tell what the
/// machine is left in.
pub fn refusal_speech(wrote: bool) -> &'static str {
    if wrote {
        "refused after the entries were written; they and everything else were given back:\n"
    } else {
        "refused before the display was touched; what had been prepared was given back:\n"
    }
}

/// What the pointer plane is doing with the trial's image, and how long the firmware's
/// state has been back.  Both facts about the cursor come from the machine; the rule for
/// whether they are enough is here, so a host check can ask it about a plane that will
/// not answer.
pub struct Pointer {
    /// Whether the trial ever aimed the plane at its own image.
    pub wanted: bool,
    /// What `CURSURFLIVE` says the scanner is reading, and where our image is: the
    /// pair is the direct proof, and the only one the manual offers (Broxton Vol 7
    /// p.68 has the register as read-only, so the base going back proves only that
    /// we wrote it).
    pub live: Option<u32>,
    pub ours: u32,
    /// Microseconds since the firmware's state went back, and the frame time to
    /// measure it against.
    pub since_restore_us: u64,
    pub frame_us: u64,
}

/// Whether the trial's pages have stopped being the cursor plane's picture: the
/// register says elsewhere, or two frame times have gone by since the restore.  The
/// time is the fallback, because the register's name comes from the Kaby table
/// (docs/intel-gpu.md flags it as an inference): a reading that never moves may be
/// the wrong register at all, and no waiting proves the plane has left it.  What does
/// stop the plane is the disable the restore wrote, and that takes on the next vblank,
/// so two frame times are enough.  No register at all, the time is the only proof.
pub fn pointer_back(p: Pointer) -> bool {
    if !p.wanted {
        return true;
    }
    let register_elsewhere = match p.live {
        Some(live) => regs::plane_surf(live) != p.ours,
        None => false,
    };
    register_elsewhere || p.since_restore_us >= 2 * p.frame_us
}

/// How long to leave the processor alone after a copy band that took `band_us`: about
/// as long again as the band itself, so a fill that is half a core stays half a core,
/// and never so short that the compositor cannot get the cache back.  A band that
/// needed more than the pause's ceiling is already too big, and `band_rows` halves it
/// next time.
pub fn fill_pause(band_us: u64) -> u64 {
    band_us.clamp(PAUSE_MIN_US, PAUSE_MAX_US)
}

/// The floor and ceiling of that pause, microseconds.
pub const PAUSE_MIN_US: u64 = 1_000;
pub const PAUSE_MAX_US: u64 = 4_000;

/// Rows for one turn of the first fill of a picture `stride` wide, off the compositor's
/// buffer (`cached`) or off the firmware's picture.  A row costs what the pitch makes
/// it, so the same "128 rows" is 128 KB of one picture and 1 MB of another; both bounds
/// are applied, and the row cap is what stops a narrow mode buying a whole screen.
pub fn band_rows(stride: u32, cached: bool) -> u64 {
    let stride = u64::from(stride.max(4));
    let bytes = if cached { BAND_US * 1_000 * 1_024 / NS_CACHED } else { BAND_BYTES };
    (bytes / stride).clamp(1, MAX_ROWS)
}

/// Bytes in one turn of the first fill, for the report's line.
pub fn band_bytes(stride: u32, cached: bool) -> u64 {
    band_rows(stride, cached) * u64::from(stride.max(4))
}

/// Whether the command may stop waiting for the firmware's picture to be live again.
/// The live address ending the wait is the proof; the grace time is only for the run
/// that never gets one, and it is bounded so the tail always runs.
pub fn wait_over(now_us: u64, deadline_us: u64, back: bool, grace_us: u64) -> bool {
    back || now_us >= deadline_us.saturating_add(grace_us)
}

/// Rows for the next turn of a copy, after one that took `took_us`.  A turn over the
/// limit is halved and never grows back: the limit is there for the frames the
/// compositor is waiting on, and a trial that guesses wrong must not guess big again.
pub fn next_rows(rows: u64, took_us: u64, limit_us: u64) -> u64 {
    if took_us > limit_us { (rows / 2).max(1) } else { rows.max(1) }
}

/// How wide the keep-off band is around the line the pipe is scanning, in lines:
/// the line a copy reads and the line it writes are not simultaneous, and the
/// scan line register moves between them, so a few lines on either side.
pub const SCAN_MARGIN: u16 = 8;

/// Whether a copy of `band` may go ahead with the pipe scanning `line`: the
/// copy writes the band's rows and the scanner reads the line it names, so the
/// copy must not run while the line it writes is the line being read, or
/// `margin` lines from it.  The caller reads the scan line register once
/// (one read, no wait: the value moves with the picture) and asks here; a
/// `false` waits one turn, not one frame — the scanner is moving and the
/// next turn asks for the same band again.
pub fn band_off_scan(band: &Band, line: u16, margin: u16) -> bool {
    let lo = band.first.saturating_sub(u64::from(margin));
    let hi = band.first + band.rows + u64::from(margin);
    let l = u64::from(line);
    l < lo || l >= hi
}

/// Why a run cannot start at all, or `None`.  A trial that had to keep its pictures left
/// memory the next one would be built on top of, and the only thing that could tell the
/// two apart is a boot.
pub fn second_run(held: bool) -> Option<No> {
    held.then_some(No::Held)
}

/// The one box holding `n` boxes of a damage list.  Only the first `n` entries of the
/// array mean anything; past them is what an older, longer list left behind, and a
/// stale zero at the origin would swallow the whole picture into the bounding box.
pub fn bound(boxes: &[(u32, u32, u32, u32)], n: usize) -> (u32, u32, u32, u32) {
    if n == 0 || boxes.is_empty() {
        // Nothing on the list is nothing to copy; a box taken from the stale words
        // behind the list would copy the whole picture instead.
        return (0, 0, 0, 0);
    }
    let n = n.min(boxes.len());
    let mut a = boxes[0];
    for b in &boxes[1..n] {
        a = union(a, *b);
    }
    a
}

/// The smallest box holding both.
fn union(a: (u32, u32, u32, u32), b: (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
    let x = a.0.min(b.0);
    let y = a.1.min(b.1);
    let r = (a.0 + a.2).max(b.0 + b.2);
    let t = (a.1 + a.3).max(b.1 + b.3);
    (x, y, r - x, t - y)
}
