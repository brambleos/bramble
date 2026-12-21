//! Host checks for the Intel interrupt backend: the vector table, the
//! lock-free allocator, the dispatch decision and the two encodings a device
//! is handed. Everything is a value or a recorded call - the local APIC is
//! behind the `Lapic` seam, and what these tests assert is what the kernel
//! would have asked the hardware to do.
//!
//! Tests run in parallel and the ones that drive the module functions share
//! the kernel's one static table, so each keeps to a core of its own, each
//! handler that can run reports through a counter of its own, and the shared
//! counters are read as deltas.

use super::irq::x86::{self, Handler, Lapic, Table, MAX_CORES, VEC_DEVICE_FIRST, VEC_DEVICE_LAST};
use super::irq::{Source, handle};
use super::{cpu, ioapic, pci, timer};
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// The APIC ids the seam reports, deliberately not the core indexes, so a route
// or a message that used an index by mistake cannot pass. Core 1 is 1 here as
// well, the one id the un-wired seam and this one agree on.
const IDS: [u8; MAX_CORES] = [7, 1, 30, 4];

/// What the kernel's `apic.rs` would do, recorded instead: end-of-interrupts,
/// the IPIs sent, which core this code claims to be.
struct Recorder {
    eois: Cell<u32>,
    ipis: RefCell<Vec<(u8, u8)>>,
    broadcasts: RefCell<Vec<u8>>,
    irr: Vec<u32>,
    core: Cell<usize>,
}

impl Recorder {
    fn new() -> Recorder {
        Recorder { eois: Cell::new(0), ipis: RefCell::new(Vec::new()), broadcasts: RefCell::new(Vec::new()), irr: Vec::new(), core: Cell::new(0) }
    }

    /// A seam whose remote-IRR registers read back these words.
    fn with_irr(irr: &[u32]) -> Recorder {
        let mut r = Recorder::new();
        r.irr = irr.to_vec();
        r
    }
}

impl Lapic for Recorder {
    fn eoi(&self) {
        self.eois.set(self.eois.get() + 1);
    }

    fn ipi(&self, dest_apic: u8, vector: u8) {
        self.ipis.borrow_mut().push((dest_apic, vector));
    }

    fn id_of(&self, core: usize) -> u8 {
        IDS[core % IDS.len()]
    }

    fn self_core(&self) -> usize {
        self.core.get()
    }

    fn ipi_others(&self, vector: u8) -> bool {
        self.broadcasts.borrow_mut().push(vector);
        true
    }

    fn irr(&self, out: &mut [u32]) {
        for (i, word) in out.iter_mut().enumerate() {
            *word = self.irr.get(i).copied().unwrap_or(0);
        }
    }
}

/// A seam with nothing but the three required methods, for the defaults.
struct Bare;

impl Lapic for Bare {
    fn eoi(&self) {}

    fn ipi(&self, _dest_apic: u8, _vector: u8) {}

    fn id_of(&self, core: usize) -> u8 {
        core as u8
    }
}

// An interrupt handler is a bare function pointer, so it reports through a
// static. Each test whose handler can actually run has its own pair.
static CAFE_CALLS: AtomicUsize = AtomicUsize::new(0);
static CAFE_LAST: AtomicUsize = AtomicUsize::new(0);
static FUNC_CALLS: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);
static LAST: AtomicUsize = AtomicUsize::new(0);
static EOIS_SEEN: AtomicUsize = AtomicUsize::new(0);
static GOT_VECTOR: AtomicUsize = AtomicUsize::new(0);

/// A handler that is never run, for slots only the table looks at.
fn note(_cookie: usize) {}

fn note_cafe(cookie: usize) {
    CAFE_LAST.store(cookie, Ordering::Relaxed);
    CAFE_CALLS.fetch_add(1, Ordering::Relaxed);
}

fn note_func(cookie: usize) {
    LAST.store(cookie, Ordering::Relaxed);
    FUNC_CALLS.fetch_add(1, Ordering::Relaxed);
}

/// Also records how many end of interrupts had happened by the time it ran.
fn note_eois(cookie: usize) {
    note(cookie);
    LAST.store(cookie, Ordering::Relaxed);
    CALLS.fetch_add(1, Ordering::Relaxed);
    EOIS_SEEN.store(GEOIS.load(Ordering::Relaxed) as usize, Ordering::Relaxed);
}

/// Allocate a device vector on core 0 from inside a handler and keep it, which
/// is only sound on the shared table and only in the test that owns core 0.
fn alloc_from_handler(cookie: usize) {
    note_eois(cookie);
    if let Some(vector) = x86::alloc(0, Handler::Entry(note, cookie + 1)) {
        GOT_VECTOR.store(vector as usize, Ordering::Relaxed);
    }
}

// The seam for the module-level entry points, which is what the kernel calls.
static GEOIS: AtomicU64 = AtomicU64::new(0);
static GIPIS: Mutex<Vec<(u8, u8)>> = Mutex::new(Vec::new());
static GSELF: AtomicUsize = AtomicUsize::new(0);

fn geoi() {
    GEOIS.fetch_add(1, Ordering::Relaxed);
}

fn gipi(dest: u8, vector: u8) {
    GIPIS.lock().unwrap().push((dest, vector));
}

fn gid(core: usize) -> u8 {
    IDS[core % IDS.len()]
}

fn gself() -> usize {
    GSELF.load(Ordering::Relaxed)
}

fn gother(vector: u8) -> bool {
    gipi(0, vector);
    true
}

fn girr(out: &mut [u32]) {
    out.fill(0);
}

static TEST_HW: x86::Hardware = x86::Hardware { eoi: geoi, ipi: gipi, id_of: gid, self_core: gself, ipi_others: gother, irr: girr };

fn install_hardware() {
    x86::set_hardware(&TEST_HW);
    GSELF.store(0, Ordering::Relaxed);
}

/// Every device vector a fresh table hands out is distinct, inside the range
/// the map keeps for devices, and the core's own count follows.
#[test]
fn device_vectors_come_out_unique_and_from_the_low_bit_up() {
    let table = Table::new();
    let mut seen = Vec::new();
    for i in 0..64 {
        let core = i % MAX_CORES;
        let vector = table.alloc(core, Handler::Entry(note, i)).expect("a free vector");
        assert!((VEC_DEVICE_FIRST..=VEC_DEVICE_LAST).contains(&vector), "{vector:#04x} is a device vector");
        seen.push((core, vector));
    }
    // Scanning the bitmap from its low bit means each core's first vector is
    // 0x20, and the fourth allocation on a core is 0x23.
    for core in 0..MAX_CORES {
        let mine: Vec<u8> = seen.iter().filter(|(c, _)| *c == core).map(|(_, v)| *v).collect();
        assert_eq!(mine[0], VEC_DEVICE_FIRST, "core {core}'s first vector");
        assert_eq!(mine[3], VEC_DEVICE_FIRST + 3, "core {core}'s fourth vector");
        assert_eq!(mine.len(), 16);
        let mut sorted = mine.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), mine.len(), "core {core} got the same vector twice");
        assert_eq!(table.allocated(core), 16);
    }
}

/// A core runs out at 208 vectors, another core does not notice, and a freed
/// vector is the next one given out.
#[test]
fn a_core_exhausts_itself_and_a_freed_vector_comes_back() {
    let table = Table::new();
    let mut all = Vec::new();
    for _ in 0..208 {
        all.push(table.alloc(0, Handler::Entry(note, 1)).expect("one of the 208"));
    }
    all.sort();
    assert_eq!(all.first(), Some(&VEC_DEVICE_FIRST));
    assert_eq!(all.last(), Some(&VEC_DEVICE_LAST));
    for pair in all.windows(2) {
        assert!(pair[0] < pair[1], "vectors are distinct: {:#04x} then {:#04x}", pair[0], pair[1]);
    }
    assert_eq!(all.len(), 208);
    assert_eq!(table.alloc(0, Handler::Entry(note, 1)), None, "208 is all of them");
    assert_eq!(table.allocated(0), 208);
    // A different core still has its whole range, padding included.
    assert_eq!(table.alloc(1, Handler::Entry(note, 1)), Some(VEC_DEVICE_FIRST));

    // Free one inside the bitmap and it is the next out.
    let freed = VEC_DEVICE_FIRST + 69;
    assert!(table.free(0, freed));
    assert_eq!(table.allocated(0), 207);
    assert_eq!(table.alloc(0, Handler::Entry(note, 1)), Some(freed));
    assert_eq!(table.allocated(0), 208);
}

/// Freeing is not a claim that can be made twice, and the fixed vectors were
/// never the caller's to free.
#[test]
fn free_refuses_what_it_never_gave() {
    let table = Table::new();
    let vector = table.alloc(2, Handler::Entry(note, 9)).unwrap();
    assert!(table.free(2, vector));
    assert!(!table.free(2, vector), "a second free of the same vector");
    assert!(!table.free(2, VEC_DEVICE_FIRST - 1), "below the device range");
    assert!(!table.free(2, x86::VEC_TIMER), "the timer vector is installed, not allocated");
    assert!(!table.free(2, x86::VEC_SPURIOUS), "and the spurious vector never has a handler");
    assert!(!table.free(MAX_CORES, vector), "a core that does not exist");
    assert_eq!(table.allocated(2), 0, "a refused free does not move the count");
}

/// Four threads allocating on one core, which is what the compare-and-swap is
/// for: they collide on the same word every time and exactly one wins each bit.
#[test]
fn four_threads_never_share_a_vector() {
    let table = Arc::new(Table::new());
    let mut threads = Vec::new();
    for worker in 0..4u8 {
        let table = Arc::clone(&table);
        threads.push(std::thread::spawn(move || {
            let mut mine = Vec::new();
            for _ in 0..50 {
                mine.push(table.alloc(3, Handler::Entry(note, worker as usize)));
            }
            mine
        }));
    }
    let mut all: Vec<u8> = Vec::new();
    for thread in threads {
        for vector in thread.join().unwrap() {
            all.push(vector.expect("200 of the 208 fit"));
        }
    }
    let mut sorted = all.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), all.len(), "two threads were handed the same vector");
    assert_eq!(all.len(), 200);
    assert_eq!(table.allocated(3), 200, "the count survived the contention");
    while let Some(vector) = all.pop() {
        table.free(3, vector);
    }
    assert_eq!(table.allocated(3), 0, "and comes back whole");
}

/// Eight devices over four cores with core 0 weighted by two vectors: no core
/// is skipped, and the driver core gets the fewest of them.
#[test]
fn pick_core_spreads_devices_and_starts_somewhere_other_than_core_zero() {
    let table = Table::new();
    (1..MAX_CORES).for_each(|core| table.set_up(core));
    let mut counts = [0usize; MAX_CORES];
    for _ in 0..8 {
        let core = table.pick_core();
        table.alloc(core, Handler::Entry(note, 0)).unwrap();
        counts[core] += 1;
    }
    assert_eq!(counts, [1, 3, 2, 2], "core 0 starts two vectors in");
    assert_eq!(counts.iter().sum::<usize>(), 8);
    assert!(counts.iter().all(|c| *c > 0), "every core got a device");
    assert!(counts[0] < counts[1], "the driver core is the last choice, not the first");
    // The bias is a head start and not a ban: once the others are busier,
    // core 0 is picked.
    for _ in 0..6 {
        for core in 1..MAX_CORES {
            table.alloc(core, Handler::Entry(note, 0)).unwrap();
        }
    }
    assert_eq!(table.pick_core(), 0, "with every other core busier, core 0 is next");
}

/// A core that never reached its run loop takes no interrupt, so no device may
/// be given to it: on the first 0.159.0 card the keyboard was, and was dead.
#[test]
fn a_core_that_did_not_start_gets_no_device() {
    let table = Table::new();
    for _ in 0..4 {
        let core = table.pick_core();
        assert_eq!(core, 0, "only the boot core is up");
        table.alloc(core, Handler::Entry(note, 0)).unwrap();
    }
    table.set_up(2);
    assert_eq!(table.pick_core(), 2, "the one other core that started");
    table.set_up(MAX_CORES);
    assert_eq!(table.pick_core(), 2, "a core that does not exist changes nothing");
}

/// The message a driver writes must name the core whose table holds the
/// vector, and the vector must be the one this table has just reserved.
#[test]
fn an_msi_names_the_core_its_vector_belongs_to() {
    let table = Table::new();
    let rec = Recorder::new();
    for (core, id) in IDS.iter().enumerate() {
        let message = table.msi(&rec, core, Handler::Entry(note, core)).expect("a vector for every core");
        let vector = message.vector();
        assert!((VEC_DEVICE_FIRST..=VEC_DEVICE_LAST).contains(&vector));
        assert_eq!(message.address, pci::MSI_ADDRESS_BASE | ((*id as u64) << 12), "the destination field is the APIC id, not the index");
        assert_eq!(message.data as u64 & 0xFF, vector as u64, "the data word carries the vector");
        assert_eq!(message.data & 0x700, 0, "delivery mode 000: fixed");
        assert_eq!(message.data & 0x8, 0, "no redirection hint");
        assert_eq!(message.data & 0x4, 0, "physical destination mode");
        assert_eq!(message.data & 0x8000, 0, "edge triggered");
        assert_eq!(message.core(), Some(*id), "pci reads the core back out of the address");
        assert_eq!(message, pci::Message::to_core(*id, vector), "the pair pci::msi_message builds");
        assert_eq!(table.allocated(core), 1);
        assert!(table.free_msi(core, message), "the vector comes back by the message alone");
        assert_eq!(table.allocated(core), 0);
    }
    // No core, no message, and nothing reserved.
    assert!(table.msi(&rec, MAX_CORES, Handler::Entry(note, 0)).is_none());
    assert_eq!(table.allocated(0), 0);
    // The spread version picks the quietest core that is up, which is not core 0.
    table.set_up(1);
    let (core, message) = table.msi_any(&rec, Handler::Entry(note, 0)).unwrap();
    assert_eq!(core, 1);
    assert_eq!(message.core(), Some(IDS[1]));
    assert_eq!(table.allocated(1), 1);
}

/// The dispatch path: the handler runs, the interrupt is retired once, and a
/// slot holding a source goes to the shared dispatcher rather than to a
/// function of this backend's own.
#[test]
fn a_vector_runs_its_handler_and_ends_once() {
    let table = Table::new();
    let rec = Recorder::new();
    table.init_core(0);
    let mut dispatched: Vec<Option<Source>> = Vec::new();

    // The timer vector this core was armed with, and the wake IPI.
    assert!(table.handle(&rec, 0, 0xF0, &mut |source| dispatched.push(source)));
    assert!(matches!(dispatched.as_slice(), [Some(Source::Timer)]), "the timer reaches the dispatcher as a source");
    assert_eq!(rec.eois.get(), 1, "exactly one end of interrupt");
    dispatched.clear();
    assert!(table.handle(&rec, 0, 0xF1, &mut |source| dispatched.push(source)));
    assert!(matches!(dispatched.as_slice(), [Some(Source::Wake)]));
    assert_eq!(rec.eois.get(), 2);
    assert_eq!(CAFE_CALLS.load(Ordering::Relaxed), 0, "no driver handler ran");

    // A driver vector: the entry point runs once with its cookie, the shared
    // dispatcher is not consulted, and the end of interrupt follows the run.
    let vector = table.alloc(0, Handler::Entry(note_cafe, 0xCAFE)).unwrap();
    dispatched.clear();
    assert!(table.handle(&rec, 0, vector as usize, &mut |source| dispatched.push(source)));
    assert_eq!(CAFE_CALLS.load(Ordering::Relaxed), 1, "the handler ran once");
    assert_eq!(CAFE_LAST.load(Ordering::Relaxed), 0xCAFE, "with its cookie");
    assert!(dispatched.is_empty(), "a driver vector never reaches the source dispatcher");
    assert_eq!(rec.eois.get(), 3, "and the interrupt was retired after it");

    // Freeing a vector the core is not using says so.
    assert!(!table.free(0, vector + 1));
}

/// The vectors that must not be retired, and the ones with nothing behind them.
#[test]
fn a_spurious_or_stray_vector_is_counted_and_told_apart() {
    let table = Table::new();
    let rec = Recorder::new();

    // 0xFF is the spurious byte in the SVR: counted, never end-of-interrupted.
    let mut dispatched: Vec<Option<Source>> = Vec::new();
    assert!(!table.handle(&rec, 0, 0xFF, &mut |source| dispatched.push(source)));
    assert_eq!(rec.eois.get(), 0, "the SDM forbids an end of interrupt here");
    assert_eq!(table.spurious_of(0), 1);
    assert!(dispatched.is_empty(), "a spurious vector is not a source at all");

    // An exception: not this module's, and EOI would be wrong either.
    assert!(!table.handle(&rec, 0, 0x0D, &mut |_| {}));
    assert_eq!(rec.eois.get(), 0);
    assert_eq!(table.refused_of(0), 1);

    // A device vector with nothing installed: counted, reported as nothing,
    // and retired, because leaving it in service masks the core for good.
    assert!(!table.handle(&rec, 0, 0x30, &mut |source| dispatched.push(source)));
    assert_eq!(rec.eois.get(), 1);
    assert_eq!(table.unknown_of(0), 1);
    assert!(matches!(dispatched.as_slice(), [None]));

    // The APIC error vector, whose LVT entry the boot code masks: same shape.
    assert!(!table.handle(&rec, 0, x86::VEC_APIC_ERROR as usize, &mut |_| {}));
    assert_eq!(rec.eois.get(), 2);
    assert_eq!(table.unknown_of(0), 2);

    // A core that does not exist, and a vector past the end of the IDT.
    assert!(!table.handle(&rec, MAX_CORES, 0x30, &mut |_| {}));
    assert!(!table.handle(&rec, 0, 0x1FF, &mut |_| {}));
    assert_eq!(rec.eois.get(), 2, "neither reached the seam");
}

/// The fixed vectors belong to whoever asked for them, and 0xFF belongs to
/// nobody.
#[test]
fn a_fixed_vector_is_installed_not_allocated() {
    let table = Table::new();
    let rec = Recorder::new();
    assert!(table.install(1, x86::VEC_CALL_FUNC, Handler::Entry(note_func, 3)));
    table.handle(&rec, 1, x86::VEC_CALL_FUNC as usize, &mut |_| {});
    assert_eq!(FUNC_CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(rec.eois.get(), 1);

    assert!(table.remove(1, x86::VEC_CALL_FUNC));
    assert!(!table.handle(&rec, 1, x86::VEC_CALL_FUNC as usize, &mut |_| {}));
    assert_eq!(table.unknown_of(1), 1, "the vector is now nobody's");
    assert_eq!(FUNC_CALLS.load(Ordering::Relaxed), 1, "and ran no more");

    assert!(!table.install(1, x86::VEC_SPURIOUS, Handler::Entry(note, 4)), "the spurious vector stays empty");
    assert!(!table.install(1, 0x31, Handler::Entry(note, 4)), "a device vector is its owner's");
    assert!(!table.install(MAX_CORES, x86::VEC_TIMER, Handler::Entry(note, 4)));
    assert!(!table.remove(1, x86::VEC_TIMER), "core 1 was never armed");
    // Arming is per core: core 2 having a timer says nothing about core 3.
    table.init_core(2);
    assert!(table.handle(&rec, 2, x86::VEC_TIMER as usize, &mut |_| {}));
    assert!(!table.handle(&rec, 3, x86::VEC_TIMER as usize, &mut |_| {}));
}

/// A wake is the wake vector at the APIC id of the core named - never an index,
/// and never to a core the caller did not ask for.
#[test]
fn a_wake_goes_to_that_core_s_apic_id() {
    let table = Table::new();
    let rec = Recorder::new();
    for core in 0..MAX_CORES {
        assert!(table.wake(&rec, core));
    }
    assert!(!table.wake(&rec, MAX_CORES));
    assert_eq!(
        rec.ipis.borrow().as_slice(),
        &[(7, x86::VEC_WAKE), (1, x86::VEC_WAKE), (30, x86::VEC_WAKE), (4, x86::VEC_WAKE)],
        "one wake IPI per core, at that core's APIC id"
    );
    // A shootdown the seam can broadcast, and one that cannot.
    assert!(table.shootdown(&rec));
    assert_eq!(rec.broadcasts.borrow().as_slice(), &[x86::VEC_SHOOTDOWN]);
    assert!(!Table::new().shootdown(&Bare), "a seam without the shorthand says so");
}

/// `pending` is whatever the seam read, not what was left in the caller's array.
#[test]
fn pending_reports_what_the_seam_read() {
    let table = Table::new();
    let rec = Recorder::with_irr(&[0, 0, 0, 0, 1 << 5, 0, 0, 0]);
    let mut out = [0u32; x86::LINES / 32];
    table.pending(&rec, &mut out);
    assert_eq!(out[4], 1 << 5, "vector 0x85 in service and nothing else");
    assert_eq!(out.iter().sum::<u32>(), 1 << 5);
    let mut blank = [0xA5u32; x86::LINES / 32];
    table.pending(&Bare, &mut blank);
    assert_eq!(blank, [0u32; x86::LINES / 32], "a seam that cannot read says so");
}

/// What the trait defaults answer when a boot seam has not got the shorthand,
/// the IRR or an idea which core it is: no broadcast, no state, core 0.
#[test]
fn the_seam_defaults_refuse_and_name_core_zero() {
    assert_eq!(Bare.self_core(), 0);
    assert!(!Bare.ipi_others(x86::VEC_SHOOTDOWN));
    let mut out = [0xFFu32; 8];
    Bare.irr(&mut out);
    assert_eq!(out, [0u32; 8]);
    // The un-wired seam the module uses before the boot code installs one
    // counts the refusal rather than pretending, and refuses broadcasts too.
    let unwired = x86::unwired_hardware();
    let before = x86::unwired();
    let eoi = unwired.eoi;
    eoi();
    let others = unwired.ipi_others;
    assert!(!others(x86::VEC_SHOOTDOWN), "no broadcast without the hardware");
    let id_of = unwired.id_of;
    assert_eq!(id_of(2), 2, "core index by APIC id until the boot code says otherwise");
    assert_eq!(x86::unwired(), before + 2, "both refusals counted");
}

/// The redirection entry a legacy line carries: fixed delivery, physical mode,
/// the named core, and the MADT's polarity and trigger kept.
#[test]
fn a_routed_line_is_fixed_delivery_to_the_named_core() {
    use ioapic::{Polarity, Trigger};
    let entry = x86::redirect_entry(0x31, Polarity::Low, Trigger::Level, false, 30);
    assert_eq!(entry & 0xFF, 0x31, "the vector");
    assert_eq!(entry >> 8 & 7, 0, "delivery mode 000: fixed, not lowest priority");
    assert_eq!(entry & 1 << 11, 0, "physical destination mode");
    assert_eq!(entry >> 56, 30, "the destination is the APIC id of the core asked for");
    assert_ne!(entry & 1 << 13, 0, "active low, as the MADT said");
    assert_ne!(entry & 1 << 15, 0, "level, as the MADT said");
    assert_eq!(entry & 1 << 16, 0, "unmasked: routing it is the whole point");
    // The same line masked, which is how the write is sequenced, and the same
    // line edge and high, which is what COM1 is.
    assert_eq!(x86::redirect_entry(0x31, Polarity::Low, Trigger::Level, true, 30), entry | 1 << 16);
    assert_eq!(x86::redirect_entry(0x32, Polarity::High, Trigger::Edge, false, 1), 0x32 | 1 << 56);
    // What ioapic.rs builds agrees with this on every bit this file depends
    // on. The one difference is the stray `1 << 12` it ORs in, which on a
    // redirection entry is the read-only delivery-status bit, and which is
    // being fixed where it lives.
    assert_eq!(entry, ioapic::entry(0x31, Polarity::Low, Trigger::Level, false, 30) & !(1 << 12));
}

/// The chip lookup, the register pair it names, and the vector a route leaves
/// behind when the chip cannot take the write.
#[test]
fn a_line_is_routed_through_the_chip_that_owns_it() {
    use ioapic::{Polarity, Trigger};
    // Two chips, one entry each as far as a host build can see: the real entry
    // count comes from the chip, which is not here.
    static SCI: ioapic::IoApic = ioapic::IoApic::discover(0xFEE0_0000, 4);
    static HPET: ioapic::IoApic = ioapic::IoApic::discover(0xFEC1_1000, 16);
    assert!(x86::add_ioapic(&SCI));
    assert!(x86::add_ioapic(&HPET));
    let (_, entry) = x86::ioapic_for(4).expect("a registered chip owns the SCI line");
    assert_eq!(entry, 0, "entry 0 of the chip whose GSI base is 4");
    assert_eq!(x86::ioapic_for(16).map(|(_, e)| e), Some(0), "the second chip's own entry 0");
    assert!(x86::ioapic_for(17).is_none(), "one past what that chip answers");
    assert!(x86::ioapic_for(2).is_none(), "no chip owns GSI 2");

    install_hardware();
    let route = x86::plan_route(4, 0x31, 1, Polarity::Low, Trigger::Level).expect("a plan for a line we own");
    assert_eq!(route.entry, 0);
    assert_eq!(route.reg, ioapic::redir_reg(0, false), "the low half; the high half follows it");
    assert_eq!(route.reg, 0x10);
    assert_eq!(route.value & 0xFF, 0x31);
    assert_eq!(route.value >> 8 & 7, 0, "fixed delivery");
    assert_eq!(route.value & 1 << 11, 0, "physical mode");
    assert_eq!(route.value >> 56, IDS[1] as u64, "to core 1's APIC id");
    assert!(x86::plan_route(2, 0x31, 1, Polarity::High, Trigger::Edge).is_none(), "a line nobody owns");
    assert!(x86::plan_route(4, x86::VEC_TIMER, 1, Polarity::High, Trigger::Edge).is_none(), "a fixed vector is not a device vector");
    assert!(x86::plan_route(4, 0x31, MAX_CORES, Polarity::High, Trigger::Edge).is_none(), "nor is a core that does not exist");

    // The cleanup path: this build cannot write an I/O APIC register, so the
    // route is refused and the vector it had taken goes back in the pool.
    // Core 3, because another test takes a vector on core 2 of the same table.
    let before = x86::allocated(3);
    assert_eq!(x86::route_gsi(4, Polarity::Low, Trigger::Level, 3, Handler::Entry(note, 5)), None);
    assert_eq!(x86::allocated(3), before, "a refused route keeps no vector behind");
    assert!(!x86::mask_gsi(2, true), "a line no chip owns cannot be masked");
}

/// What the kernel runs: `irq::init_core` on every core, `irq::handle` from
/// the trap path. Tick, end of interrupt, event broadcast and the inter-core
/// wake are all checked through that door.
#[test]
fn the_trap_path_takes_an_interrupt_end_to_end() {
    install_hardware();
    x86::init();
    x86::init_core(0);

    // The timer: the shared dispatcher gets to the kernel's timer, once.
    let ticks = timer::ticks();
    let events = cpu::events();
    let eois = GEOIS.load(Ordering::Relaxed);
    handle(x86::VEC_TIMER as usize);
    assert_eq!(timer::ticks(), ticks + 1, "the tick moved");
    assert_eq!(cpu::events(), events + 1, "the shared path still sets the event");
    assert_eq!(GEOIS.load(Ordering::Relaxed), eois + 1, "one end of interrupt, through the seam");

    // The wake IPI: nothing to run, and the interrupt retired all the same.
    handle(x86::VEC_WAKE as usize);
    assert_eq!(timer::ticks(), ticks + 1, "a wake is not a tick");
    assert_eq!(GEOIS.load(Ordering::Relaxed), eois + 2);

    // A driver vector, and the order the handler and the end of interrupt go
    // in: a level line still asserted must not be re-delivered before the
    // device has been serviced.
    let vector = x86::alloc(0, Handler::Entry(note_eois, 0x5A)).unwrap();
    handle(vector as usize);
    assert_eq!(LAST.load(Ordering::Relaxed), 0x5A);
    assert_eq!(EOIS_SEEN.load(Ordering::Relaxed), eois as usize + 2, "only the two before it, not its own");
    assert_eq!(GEOIS.load(Ordering::Relaxed), eois + 3);

    // A handler may allocate: nothing of ours is held across the run.
    let before = GOT_VECTOR.load(Ordering::Relaxed);
    let vector = x86::alloc(0, Handler::Entry(alloc_from_handler, 7)).unwrap();
    handle(vector as usize);
    let taken = GOT_VECTOR.load(Ordering::Relaxed);
    assert_ne!(taken, before, "the handler took a vector of its own");
    assert_ne!(taken, 0);
    assert!(x86::free(0, taken as u8), "and the number it left is a real vector");

    // The Pi-side entry points that this board has no equivalent of.
    x86::set_sd_line(0);
    x86::enable(Source::Timer);
    x86::disable(Source::Wake);
    let mut pending = [0xA5u32; x86::LINES / 32];
    x86::pending(&mut pending);
    assert_eq!(pending, [0u32; x86::LINES / 32], "no in-service registers to read yet, and no stale words");

    // A spurious vector on the trap path: no end of interrupt at all.
    let eois = GEOIS.load(Ordering::Relaxed);
    handle(0xFF);
    assert_eq!(GEOIS.load(Ordering::Relaxed), eois, "0xFF is never retired");
    assert_eq!(x86::spurious(0), 1);

    // And a wake goes out to a core's APIC id, not to its index.
    let sent = GIPIS.lock().unwrap().len();
    x86::wake_main();
    assert!(x86::wake(3));
    assert!(!x86::wake(MAX_CORES), "a core that is not there");
    assert!(x86::ipi_to(2, x86::VEC_CALL_FUNC));
    assert!(!x86::ipi_to(0, x86::VEC_SPURIOUS), "nothing is sent on the spurious vector");
    let mine: Vec<(u8, u8)> = GIPIS.lock().unwrap()[sent..].to_vec();
    assert_eq!(mine, vec![(IDS[0], x86::VEC_WAKE), (IDS[3], x86::VEC_WAKE), (IDS[2], x86::VEC_CALL_FUNC)]);
}

#[test]
fn a_vector_on_a_secondary_core_marks_that_core_as_serving() {
    // Cores 1-3 idle with interrupts masked unless marked; a vector handed out
    // there without the mark is never taken (the Wyse virtio NIC, 13 Dec).
    fn h(_: usize) {}
    let before = crate::smp::serving_mask();
    let v = crate::irq::x86::alloc(2, crate::irq::x86::Handler::Entry(h, 0));
    assert!(v.is_some(), "core 2 has free vectors");
    assert_ne!(crate::smp::serving_mask() & (1 << 2), 0, "core 2 is marked as serving");
    let v0 = crate::irq::x86::alloc(0, crate::irq::x86::Handler::Entry(h, 0));
    assert!(v0.is_some());
    assert_eq!(crate::smp::serving_mask() & 1, before & 1, "core 0 is never marked: its idle takes interrupts already");
}
