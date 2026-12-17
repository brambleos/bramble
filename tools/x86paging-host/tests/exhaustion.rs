//! The context engine's waiting policy, at the size a test can fill.
//!
//! Built only with `--features small-rings`, which makes the quarantine two batches
//! of sixteen frames and the deferred list one batch of sixteen (`paging::ctx` says
//! why it has to be that small to be testable at all, next to the constants). This is
//! a binary of its own, so the engine in it has never seen another test: the lib
//! suite shares one machine and one engine, and a test that fills a 1024-frame
//! quarantine in there disturbs every test that runs after it. Run it on one thread,
//! for the same reason the lib suite does.
//!
//!     cargo test --manifest-path tools/x86paging-host/Cargo.toml --release \
//!         --features small-rings --test exhaustion -- --test-threads 1
//!
//! What is under test is the order `ctx::hold_or_defer` promises: quarantine, then
//! this core's deferred list, then a heap receipt behind it, and never a wait, because
//! a core 0 that waits for another core's answer is a frozen desktop. Losing pages is
//! the last resort behind all three, and one test below goes and finds it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use x86paging_host::paging::{self, ctx};
use x86paging_host::paging::ctx::{Config, Hooks};

const ENTRIES: usize = 512;
const POOL_FRAMES: usize = 512;
/// The window `mmu.rs` gives the engine, and the three directory entries it borrows.
const ROOT_SLOT: usize = 255;
const WINDOW_BASE: u64 = 255u64 << 39;
const ONE_GIB: u64 = 1 << 30;
/// Filling the quarantine announces one removal per batch, and a core's announcement
/// box is what carries them: past its four entries the sender sets the full flag and
/// an answer stops naming every range, which would leave a batch nobody can free.
const _: () = assert!(ctx::BATCHES <= ctx::RING, "the box has to hold one announcement per batch");

static BASE: OnceLock<u64> = OnceLock::new();
static FREE: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static BOOT: AtomicU64 = AtomicU64::new(0);
static IPI: AtomicU64 = AtomicU64::new(0);
static MACHINE: Once = Once::new();

/// One engine, one pool, one set of core rows, and the engine knows nothing about
/// tests: a quarantine batch or a deferred chunk left behind by one test is a refusal
/// for the next, which is the panic these four used to hit under libtest's parallel
/// runner. In the kernel these paths are one-core-at-a-time by construction, so the
/// honest harness holds the whole body of each test, not just its start. Poison is
/// kept: a test that panicked has left the engine in the state it panicked in, and
/// the next test says so in its own words rather than in a lock error.
static SUITE: Mutex<()> = Mutex::new(());

fn addr(off: u64) -> u64 {
    *BASE.get().expect("the pool") + off
}

/// Frames are addresses, the way the machine calls them, and only frames inside the
/// pool are frames at all: anything else answers null, which is what the engine
/// checks before it reads a table somebody handed it.
fn page_of(frame: u64) -> *mut u64 {
    let base = *BASE.get().unwrap_or(&1);
    if frame < base || !(frame - base).is_multiple_of(paging::PAGE) {
        return core::ptr::null_mut();
    }
    if ((frame - base) / paging::PAGE) as usize >= POOL_FRAMES {
        return core::ptr::null_mut();
    }
    frame as *mut u64
}

fn words_at(a: u64) -> &'static mut [u64] {
    unsafe { core::slice::from_raw_parts_mut(a as *mut u64, ENTRIES) }
}

fn frame_words(a: u64) -> &'static mut [u64] {
    assert!(!page_of(a).is_null(), "frame {:x} is not in the pool", a);
    words_at(a)
}

fn take_frame() -> Option<u64> {
    FREE.lock().unwrap_or_else(|e| e.into_inner()).pop()
}

fn give_frame(f: u64) {
    if !page_of(f).is_null() {
        FREE.lock().unwrap_or_else(|e| e.into_inner()).push(f);
    }
}

/// Frames sitting in the pool right now, which is how the tests below tell a receipt
/// page they borrowed from one they lost.
fn free_count() -> usize {
    FREE.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// Take every frame the pool has left, so the engine cannot build a receipt. Returns
/// them; the test that borrowed the machine's whole memory gives it back.
fn drain_pool() -> Vec<u64> {
    let mut gone = Vec::new();
    while let Some(f) = take_frame() {
        gone.push(f);
    }
    gone
}

fn kernel_cr3() -> u64 {
    BOOT.load(Ordering::Relaxed)
}

fn note_ipi(mask: u64) {
    IPI.fetch_or(mask, Ordering::Relaxed);
}

static HOOKS: Hooks = Hooks {
    take: take_frame,
    give: give_frame,
    page_of,
    kernel_cr3,
    ipi: note_ipi,
};

static CFG: Config = Config {
    hooks: &HOOKS,
    root_slot: ROOT_SLOT,
    gen_at: 256,
    token_at: 257,
    root_at: 258,
    invpcid: false,
};

fn dir_entry(child: u64) -> u64 {
    child | paging::PRESENT | paging::WRITABLE | paging::USER
}

fn leaf(frame: u64) -> u64 {
    frame | paging::PRESENT | paging::WRITABLE | paging::USER
}

/// A fresh directory page with one 1 GiB slot holding one 4 KiB leaf, so the window is
/// real and the frames the engine may later free are honest pool frames.
fn new_dir(slot: usize, frame: u64) -> u64 {
    let dir = take_frame().expect("a directory page");
    frame_words(dir).fill(0);
    let pd = take_frame().expect("a page-directory table");
    frame_words(pd).fill(0);
    let pt = take_frame().expect("a page table");
    frame_words(pt).fill(0);
    frame_words(pt)[9] = leaf(frame);
    frame_words(pd)[7] = dir_entry(pt);
    frame_words(dir)[slot] = dir_entry(pd);
    dir
}

fn machine() {
    MACHINE.call_once(|| {
        let buf = Box::leak(vec![0u8; (POOL_FRAMES + 1) * paging::PAGE as usize].into_boxed_slice());
        let base = ((buf.as_mut_ptr() as u64) + paging::PAGE - 1) & !(paging::PAGE - 1);
        BASE.set(base).expect("one pool");
        let boot = addr((POOL_FRAMES as u64 - 1) * paging::PAGE);
        let w = words_at(boot);
        w.fill(0);
        w[paging::KERNEL_FIRST] = 0x1000 | paging::PRESENT | paging::WRITABLE;
        w[paging::KERNEL_FIRST + 1] = 0x20_0000 | paging::PRESENT | paging::WRITABLE;
        w[ENTRIES - 1] = 0x30_0000 | paging::PRESENT | paging::WRITABLE | paging::NX;
        BOOT.store(boot, Ordering::Relaxed);
        // The boot table is the last frame and never comes around, and frame 1 is
        // kept out so nothing can mistake a null-looking address for a frame.
        *FREE.lock().unwrap_or_else(|e| e.into_inner()) =
            (2..POOL_FRAMES as u64 - 1).rev().map(|f| addr(f * paging::PAGE)).collect();
    });
    for core in 0..ctx::MAX_CORES {
        ctx::init(&CFG, core, true);
    }
}

/// The frames of one chunk, straight out of the pool.
fn chunk(n: usize) -> Vec<u64> {
    (0..n).map(|_| take_frame().expect("a pool frame")).collect()
}

fn give_all(frames: &[u64]) -> usize {
    for f in frames.iter() {
        give_frame(*f);
    }
    frames.len()
}

/// Start clean and finish clean: answer everything, drain, poll, drain. That is the
/// order two removals get round on a machine, and it is the only way to assert the
/// engine is empty again at the end of a test.
fn sweep(freed: &mut Vec<u64>) {
    let mut back = |f: u64| {
        freed.push(f);
        give_frame(f);
    };
    for _ in 0..2 {
        for c in 0..ctx::MAX_CORES {
            ctx::on_shootdown(c);
        }
        ctx::drain(&mut back);
        for c in 0..ctx::MAX_CORES {
            ctx::poll(c, &mut back);
        }
        ctx::drain(&mut back);
    }
}

/// A directory on two cores, `ctx::BATCHES` removals - at most the four announcements
/// a core's box holds, so none is dropped and one answer covers every range - and
/// every quarantine batch filled with `BATCH_FRAMES` frames each. The far core is
/// left owing, or the state under test is not the one the test asked for.
fn fill_the_quarantine(cores: (usize, usize)) -> (u64, (u64, u64), Vec<u64>) {
    let mut swept = Vec::new();
    sweep(&mut swept);
    assert_eq!(
        (ctx::quarantined(), ctx::deferred()),
        (0, 0),
        "a binary of its own starts with an empty engine, or these tests mean nothing"
    );
    let dir = new_dir(0, 0x4_0000_0000);
    ctx::switch(cores.0, dir);
    ctx::switch(cores.1, dir);
    let mut held = Vec::new();
    let mut key = (0u64, 0u64);
    for b in 0..ctx::BATCHES {
        let va = WINDOW_BASE + ONE_GIB + (b as u64) * paging::PAGE;
        let (seq, mask) = ctx::unmap(cores.0, va, va + paging::PAGE);
        assert_ne!(
            (seq, mask),
            (0, 0),
            "the far core is running it, so somebody has to be told"
        );
        let f = chunk(ctx::BATCH_FRAMES);
        assert!(ctx::hold(cores.0, seq, mask, &f), "quarantine batch {b} would not take it");
        held.extend(f);
        key = (seq, mask);
    }
    assert_eq!(
        ctx::quarantined(),
        ctx::BATCHES * ctx::BATCH_FRAMES,
        "the quarantine is full"
    );
    assert_eq!(ctx::deferred(), 0, "and it was the quarantine that filled up");
    (dir, key, held)
}

/// The far core answers what it was told, then the deferred list gets its turns: a
/// drain to make room, a poll to use it, a drain to free what came over.
fn answer(cores: (usize, usize), key: (u64, u64), freed: &mut Vec<u64>) {
    assert!(ctx::on_shootdown(cores.1) > 0, "the far core was told, and says so");
    let mut back = |f: u64| {
        freed.push(f);
        give_frame(f);
    };
    ctx::drain(&mut back);
    ctx::poll(cores.0, &mut back);
    ctx::drain(&mut back);
    for _ in 0..2 {
        let one = chunk(1);
        let out = ctx::hold_or_defer(cores.0, key.0, key.1, &one, &mut back);
        assert_eq!(out.lost, 0, "with room at last, nothing is lost");
    }
}

/// A full quarantine is not a reason to wait: the frames go onto this core's deferred
/// list, still keyed on the removal that freed them, and nothing is freed.
#[test]
fn a_full_quarantine_hands_the_chunk_to_the_deferred_list() {
    let _suite = SUITE.lock().unwrap_or_else(|e| e.into_inner());
    machine();
    let cores = (0usize, 1usize);
    let (dir, key, held) = fill_the_quarantine(cores);
    let f = chunk(ctx::DEFER_FRAMES);
    let mut freed = Vec::new();
    let before = ctx::reclaim_counts();
    let out = ctx::hold_or_defer(cores.0, key.0, key.1, &f, |x| {
        freed.push(x);
        give_frame(x);
    });
    assert_eq!(
        (out.held, out.deferred, out.lost),
        (0, ctx::DEFER_FRAMES, 0),
        "nothing held, all deferred, nothing lost"
    );
    assert_eq!(ctx::deferred(), ctx::DEFER_FRAMES, "and the engine says how much is waiting");
    assert!(freed.is_empty(), "deferring frees no page, which is why it is safe to do");
    let after = ctx::reclaim_counts();
    assert_eq!(after.0, before.0 + 1, "one quarantine refusal, counted");
    assert_eq!((after.1, after.2), (before.1, before.2), "and no frame went missing");
    answer(cores, key, &mut freed);
    sweep(&mut freed);
    assert_eq!((ctx::deferred(), ctx::quarantined()), (0, 0), "everything this test held is back");
    assert!(freed.len() >= held.len() + f.len(), "{} frames came back", freed.len());
    ctx::retire(cores.0, dir);
    ctx::retire(cores.1, dir);
}

/// The static list is not the end of the road any more. A chunk that finds the
/// quarantine full and every static batch full is written onto a heap receipt and
/// waited on there: the machine gives up one frame per 508 it is holding, not the
/// frames themselves. This is the shape the old engine lost 512 pages on at a desktop
/// login, and it loses nothing here.
#[test]
fn a_full_static_list_waits_on_a_receipt_and_loses_nothing() {
    let _suite = SUITE.lock().unwrap_or_else(|e| e.into_inner());
    machine();
    let cores = (2usize, 3usize);
    let (dir, key, _held) = fill_the_quarantine(cores);
    let deferred = chunk(ctx::DEFER_FRAMES);
    let out = ctx::hold_or_defer(cores.0, key.0, key.1, &deferred, |_| unreachable!("nothing may be freed yet"));
    assert_eq!((out.held, out.deferred, out.lost), (0, ctx::DEFER_FRAMES, 0), "the deferred list takes it first");
    assert_eq!(ctx::deferred(), ctx::DEFER_SLOTS * ctx::DEFER_FRAMES, "and that is the whole static list");
    // The chunk that used to be the last one. Nothing may be freed for it, because the
    // core it was announced to has not answered.
    let chained = chunk(ctx::DEFER_FRAMES);
    let before = ctx::reclaim_counts();
    let pool = free_count();
    let out = ctx::hold_or_defer(cores.0, key.0, key.1, &chained, |_| unreachable!("a waited frame is never freed early"));
    assert_eq!(
        (out.held, out.deferred, out.lost),
        (0, ctx::DEFER_FRAMES, 0),
        "the chunk that fitted no static batch was waited on anyway"
    );
    let after = ctx::reclaim_counts();
    assert_eq!(after.0 - before.0, 1, "one refusal of the quarantine, counted as ever");
    assert_eq!(after.1 - before.1, 0, "no chunk was refused by the backlog, which is the whole change");
    assert_eq!(after.2 - before.2, 0, "and nothing was lost");
    assert_eq!(ctx::deferred(), ctx::DEFER_SLOTS * ctx::DEFER_FRAMES, "the static list is still just the list");
    assert_eq!(free_count(), pool - 1, "the wait cost one frame, and it is the storage, not a page of the removal");
    answer(cores, key, &mut Vec::new());
    sweep(&mut Vec::new());
    assert_eq!((ctx::deferred(), ctx::quarantined()), (0, 0), "every tier is empty again");
    assert!(
        free_count() >= pool + chained.len() - 1,
        "the removal's frames and the receipt page all came back: pool {pool}",
    );
    ctx::retire(cores.0, dir);
    ctx::retire(cores.1, dir);
}

/// Losing pages is still possible and still needs the machine to have run out: with no
/// frame anywhere for a receipt, a chunk that fits nowhere is counted as lost rather
/// than freed early or spun on. This is the same outcome the old engine reached for any
/// chunk past the static list; the change is that getting here now takes an empty heap.
#[test]
fn the_last_resort_is_a_heap_that_refused_twice() {
    let _suite = SUITE.lock().unwrap_or_else(|e| e.into_inner());
    machine();
    let cores = (2usize, 3usize);
    let (dir, key, _held) = fill_the_quarantine(cores);
    let deferred = chunk(ctx::DEFER_FRAMES);
    let out = ctx::hold_or_defer(cores.0, key.0, key.1, &deferred, |_| unreachable!("nothing may be freed yet"));
    assert_eq!(out.deferred, ctx::DEFER_FRAMES, "the static list is full");
    let chunk_frames = chunk(ctx::DEFER_FRAMES);
    // Nothing left to build a receipt out of: the pool is empty, so the armed spare
    // cannot be refilled and a fresh receipt cannot be taken.
    let gone = drain_pool();
    assert!(take_frame().is_none(), "the machine is out of frames");
    let before = ctx::reclaim_counts();
    let out = ctx::hold_or_defer(cores.0, key.0, key.1, &chunk_frames, |_| unreachable!("a lost frame is never freed"));
    let after = ctx::reclaim_counts();
    assert_eq!(
        (out.held, out.deferred, out.lost),
        (0, 0, ctx::DEFER_FRAMES),
        "with nowhere to write the wait down, the chunk is lost and said so"
    );
    assert_eq!(after.1 - before.1, 1, "counted as a chunk that could not be written down at all");
    assert_eq!(after.2 - before.2, ctx::DEFER_FRAMES as u64, "and every frame in it counted");
    give_all(&gone);
    give_all(&chunk_frames);
    answer(cores, key, &mut Vec::new());
    sweep(&mut Vec::new());
    assert_eq!((ctx::deferred(), ctx::quarantined()), (0, 0));
    ctx::retire(cores.0, dir);
    ctx::retire(cores.1, dir);
}

/// The number the leak brief is about: a removal several times larger than every tier
/// of the waiting policy, which is what closing a big window's double-buffered surface
/// is. Not one frame is lost, none of it is freed before the answer it waits on, and
/// the storage it costs is frames, not pages of the removal.
#[test]
fn a_removal_three_times_the_size_of_every_tier_loses_nothing() {
    let _suite = SUITE.lock().unwrap_or_else(|e| e.into_inner());
    machine();
    let cores = (0usize, 1usize);
    let (dir, key, held) = fill_the_quarantine(cores);
    let tiers = ctx::BATCHES * ctx::BATCH_FRAMES + ctx::DEFER_SLOTS * ctx::DEFER_FRAMES;
    let total = tiers * 3;
    assert!(total + 40 < POOL_FRAMES, "the pool has to hold the removal and its receipts");
    let pool = free_count();
    let frames = chunk(total);
    let before = ctx::reclaim_counts();
    let mut freed = Vec::new();
    let out = ctx::hold_or_defer(cores.0, key.0, key.1, &frames, |f| {
        freed.push(f);
        give_frame(f);
    });
    assert_eq!(out.lost, 0, "{} frames, none of them lost", frames.len());
    assert_eq!(out.held + out.deferred, frames.len(), "and every one of them is being waited on");
    assert!(freed.is_empty(), "nothing was freed before the core it was announced to answered");
    assert_eq!(ctx::reclaim_counts().1 - before.1, 0, "no chunk was refused by the backlog");
    // Storage, not pages: the wait costs receipt frames, and one receipt holds 508 of
    // them, so the whole backlog of a removal this size is paid for in single digits.
    let spent = pool - free_count();
    assert!(
        spent >= frames.len(),
        "the removal's own frames are all held: {spent} gone from the pool for {} of them",
        frames.len()
    );
    assert!(
        spent <= frames.len() + 3,
        "the storage on top is receipt pages - {spent} frames gone for {} of them, so the wait costs {}",
        frames.len(),
        spent - frames.len()
    );
    answer(cores, key, &mut freed);
    sweep(&mut freed);
    assert_eq!((ctx::deferred(), ctx::quarantined()), (0, 0), "the engine is empty again");
    assert!(
        free_count() + 1 >= pool,
        "the removal's frames came back, and so did the storage: pool {pool}, now {}",
        free_count()
    );
    assert!(
        freed.len() >= held.len() + frames.len(),
        "{} of the {} frames this test lent came back through the caller's own free function",
        freed.len(),
        held.len() + frames.len()
    );
    ctx::retire(cores.0, dir);
    ctx::retire(cores.1, dir);
}

/// The deferred list does not drain when it feels like it. An answer arrives, the next
/// removal finds room, and the batch goes into the quarantine and out of it again, to
/// the caller's own free function - which is the whole reason it is a list and not a
/// second quarantine.
#[test]
fn a_deferred_chunk_goes_back_once_the_mask_answers() {
    let _suite = SUITE.lock().unwrap_or_else(|e| e.into_inner());
    machine();
    let cores = (4usize, 5usize);
    let (dir, key, held) = fill_the_quarantine(cores);
    let f = chunk(ctx::DEFER_FRAMES / 2);
    let out = ctx::hold_or_defer(cores.0, key.0, key.1, &f, |_| unreachable!("nothing may be freed yet"));
    assert_eq!((out.held, out.deferred), (0, f.len()), "half a batch, deferred");
    // Still no answer: the poll runs, finds the quarantine as full as it was, and the
    // batch stays put rather than being freed early.
    let mut freed = Vec::new();
    let out2 = ctx::hold_or_defer(cores.0, key.0, key.1, &f[..1], |x| {
        freed.push(x);
        give_frame(x);
    });
    assert_eq!(
        (out2.held, out2.deferred, out2.lost),
        (0, 1, 0),
        "still full, so still deferred, and the new frame goes with it"
    );
    assert_eq!(ctx::deferred(), f.len() + 1, "one batch, because the key is the same");
    assert!(freed.is_empty(), "the far core has not answered");
    answer(cores, key, &mut freed);
    sweep(&mut freed);
    assert_eq!(ctx::deferred(), 0, "polled on the way in, not on a timer");
    assert_eq!(ctx::quarantined(), 0, "and freed by the drain that followed");
    assert!(
        freed.len() >= held.len() + f.len() + 3,
        "{} of the {} frames this test lent came back",
        freed.len(),
        held.len() + f.len() + 3
    );
    ctx::retire(cores.0, dir);
    ctx::retire(cores.1, dir);
}

/// Two chunks from one removal share a deferred batch, because the batch is answered
/// as one thing; two chunks from two removals never share, because one of them would
/// be freed while the other's translations are still live in somebody's TLB. The
/// second removal now waits on a receipt of its own rather than being lost, which is
/// the whole point of the chain, and the rule about the key is unchanged.
#[test]
fn deferred_chunks_share_a_key_and_never_two_keys() {
    let _suite = SUITE.lock().unwrap_or_else(|e| e.into_inner());
    machine();
    let cores = (6usize, 7usize);
    let (dir, key, _held) = fill_the_quarantine(cores);
    assert_eq!(ctx::DEFER_SLOTS, 1, "one batch, so the sharing and the refusing are both visible");
    let quarter = chunk(ctx::DEFER_FRAMES / 4);
    for _ in 0..4 {
        let out = ctx::hold_or_defer(cores.0, key.0, key.1, &quarter, |_| unreachable!("deferred frames stay put"));
        assert_eq!(out.deferred, quarter.len());
    }
    assert_eq!(ctx::deferred(), ctx::DEFER_FRAMES, "four chunks of one removal, one batch");
    let pool_before = free_count();
    // A second removal on the same core: another answer owed, so another batch, and
    // there is none. It does not join the first batch and it is not lost either: it is
    // written down somewhere else and waited on, which is the whole reason the chain is
    // behind the static list.
    let va = WINDOW_BASE + ONE_GIB + 40 * paging::PAGE;
    let (seq2, mask2) = ctx::unmap(cores.0, va, va + paging::PAGE);
    assert_ne!((seq2, mask2), (0, 0), "the far core is running it still");
    let before = ctx::reclaim_counts();
    let out = ctx::hold_or_defer(cores.0, seq2, mask2, &quarter, |_| unreachable!("nor may these be freed"));
    assert_eq!((out.held, out.deferred, out.lost), (0, quarter.len(), 0), "two keys never share, and neither is lost");
    assert_eq!(ctx::deferred(), ctx::DEFER_FRAMES, "the first batch is untouched by the second key");
    assert_eq!(ctx::reclaim_counts().2 - before.2, 0, "nothing was lost to keep them apart");
    assert_eq!(
        free_count(),
        pool_before - 1,
        "the second key's frames are held, and exactly one receipt page was needed to hold them"
    );
    answer(cores, key, &mut Vec::new());
    sweep(&mut Vec::new());
    assert_eq!((ctx::deferred(), ctx::quarantined()), (0, 0), "and the far core's second answer frees the rest");
    ctx::retire(cores.0, dir);
    ctx::retire(cores.1, dir);
}

// CHAIN-SHAPE TESTS: these use the engine API the receipt chain came in with
// (`ctx::backlog`, `Outcome::overflowed`, `ctx::OVERFLOW_SLOTS`), so the run that shows
// the tests above failing on the unpatched engine drops everything from here down.

/// What the chain says about itself: the frames it holds, the pages it holds them in,
/// the deepest one core ever owed, and the fact that a answered removal gives both the
/// frames and the page back.
#[test]
fn the_chain_reports_what_it_holds_and_gives_it_back() {
    let _suite = SUITE.lock().unwrap_or_else(|e| e.into_inner());
    machine();
    let cores = (4usize, 5usize);
    let (dir, key, _held) = fill_the_quarantine(cores);
    assert_eq!(ctx::backlog().chained, 0, "a fresh engine owes nothing");
    let static_chunk = chunk(ctx::DEFER_FRAMES);
    let out = ctx::hold_or_defer(cores.0, key.0, key.1, &static_chunk, |_| unreachable!("nothing may be freed yet"));
    assert_eq!((out.deferred, out.overflowed), (ctx::DEFER_FRAMES, 0), "the static list, not the chain");
    let owed = ctx::DEFER_FRAMES * 3;
    let taken_before = ctx::backlog().taken;
    let frames = chunk(owed);
    let out2 = ctx::hold_or_defer(cores.0, key.0, key.1, &frames, |_| unreachable!("nothing may be freed yet"));
    assert_eq!(out2.overflowed, owed, "all three chunks went to the chain");
    let b = ctx::backlog();
    assert_eq!(b.deferred, ctx::DEFER_SLOTS * ctx::DEFER_FRAMES, "the static list unchanged");
    assert_eq!(b.chained, owed, "and {owed} frames on receipts");
    assert_eq!(b.receipts, 1, "one page holds them, because one removal's chunks share its tail");
    assert!(
        b.high >= owed + ctx::DEFER_FRAMES,
        "the high-water mark remembers the debt: {owed} chained on top of the static batch, saw {}",
        b.high
    );
    assert_eq!(b.taken - taken_before, 1, "one receipt page taken for all three chunks, because they share its tail");
    answer(cores, key, &mut Vec::new());
    sweep(&mut Vec::new());
    let b = ctx::backlog();
    assert_eq!(
        (b.deferred, b.chained, b.receipts),
        (0, 0, 0),
        "nothing is owed and no receipt page is still in use: {b:?}"
    );
    assert!(
        b.high >= owed + ctx::DEFER_FRAMES,
        "the high-water mark remembers the debt: {owed} chained on top of a static batch, saw {}",
        b.high
    );
    ctx::retire(cores.0, dir);
    ctx::retire(cores.1, dir);
}
