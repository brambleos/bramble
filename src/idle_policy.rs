//! How deep a core with nothing to do may sleep.
//!
//! Sleep state 0 is the shallow park the kernel has always used. The states
//! above it save more power and cost more time to wake from, and how much time
//! the processor does not say: it is measured here. A sleep that ends at the
//! deadline it was given shows its state's cost, the time past that deadline.
//!
//! The rules:
//! - no deep state while the desktop is being drawn, a sound is playing or a key
//!   was just pressed (the gates);
//! - the next deadline and the average of the core's last eight sleeps must both
//!   be at least four times what the state costs to wake from;
//! - states are tried one at a time, each only after the one above it has been
//!   measured, and only by a sleep that has a deadline: no other sleep can
//!   measure anything;
//! - a state that costs more than [WAKE_LIMIT_US] is never used again, and
//!   neither is any state below it.
//!
//! Pure arithmetic in microseconds, so that tools/idle-policy-host can run it.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// The shallow park and at most seven deeper states.
pub const MAX_STATES: usize = 8;

/// Cores with a history of their own. The processor of the 5070 has four.
pub const MAX_CORES: usize = 4;

/// How many sleeps, and how many wake costs, are remembered.
const HISTORY: usize = 8;

/// A shorter sleep than this is always shallow.
pub const MIN_DEEP_US: u64 = 200;

/// The desktop counts as being drawn this long after a frame: far more than the
/// 16.7 ms between two frames, so moving pictures never meet a deep state.
pub const DRAW_WINDOW_US: u64 = 200_000;

/// Somebody is typing for this long after a key.
pub const KEY_WINDOW_US: u64 = 100_000;

/// A state that has not been measured is only tried for a sleep this long.
pub const UNMEASURED_US: u64 = 1_000;

/// The most a wake may cost. A core that is handed work has to start at once,
/// and a frame has 16.7 ms: a state above this saves power at the price of a
/// desktop that feels slow.
pub const WAKE_LIMIT_US: u64 = 300;

/// A sleep has to be this many times as long as its wake.
const FACTOR: u64 = 4;

/// A state counts as measured after this many wakes.
const MIN_SAMPLES: usize = 3;

/// The gates, one bit each.
pub const G_DRAW: u8 = 1;
pub const G_SOUND: u8 = 2;
pub const G_INPUT: u8 = 4;

/// The MWAIT hints of the sleep states, from CPUID leaf 5's EDX. Its group of
/// four bits number n counts the sub-states of C-state n, and 0 means that the
/// processor does not offer that C-state. The hint of C-state n, sub-state s is
/// `((n - 1) << 4) | s`. Returns how many there are and the hints in order: hint
/// 0, the shallow park, and then the first sub-state of every deeper C-state.
pub fn mwait_hints(edx: u32) -> (usize, [u32; MAX_STATES]) {
    let mut hints = [0; MAX_STATES];
    let mut n = 1;
    for c in 2..8 {
        if (edx >> (4 * c)) & 0xF != 0 {
            hints[n] = (c - 1) << 4;
            n += 1;
        }
    }
    (n, hints)
}

/// What one core remembers. Only that core writes it, so a plain load and store
/// do; the reports read it from elsewhere. A cache line of its own keeps four
/// cores that go to sleep at the same moment out of each other's way.
#[repr(align(64))]
struct Core {
    sleeps: [AtomicU64; HISTORY],
    sum: AtomicU64,
    count: AtomicU32,
    entries: [AtomicU64; MAX_STATES],
    slept: [AtomicU64; MAX_STATES],
}

impl Core {
    const fn new() -> Self {
        Core {
            sleeps: [const { AtomicU64::new(0) }; HISTORY],
            sum: AtomicU64::new(0),
            count: AtomicU32::new(0),
            entries: [const { AtomicU64::new(0) }; MAX_STATES],
            slept: [const { AtomicU64::new(0) }; MAX_STATES],
        }
    }

    /// The average of the last eight sleeps, once there have been eight.
    fn average(&self) -> Option<u64> {
        (self.count.load(Relaxed) as usize >= HISTORY).then(|| self.sum.load(Relaxed) / HISTORY as u64)
    }

    fn record(&self, state: usize, slept: u64) {
        bump(&self.entries[state], 1);
        bump(&self.slept[state], slept);
        let n = self.count.load(Relaxed);
        let slot = &self.sleeps[n as usize % HISTORY];
        self.sum.store(self.sum.load(Relaxed) + slept - slot.load(Relaxed), Relaxed);
        slot.store(slept, Relaxed);
        // Kept between 8 and 15 once it is full, so that it never wraps to 0.
        let next = n + 1;
        self.count.store(if next as usize == 2 * HISTORY { HISTORY as u32 } else { next }, Relaxed);
    }
}

fn bump(c: &AtomicU64, by: u64) {
    c.store(c.load(Relaxed).wrapping_add(by), Relaxed);
}

/// One for the whole machine. The costs are shared, because the cores are all
/// the same.
pub struct Picker {
    cores: [Core; MAX_CORES],
    /// The deepest state that may be used; 0 while deep sleep is switched off.
    depth: AtomicU32,
    /// States 1 to this one have been measured and are cheap enough.
    proven: AtomicU32,
    /// The first state that was too expensive.
    barred: AtomicU32,
    /// The last wake costs of each state, and how many were ever taken.
    costs: [[AtomicU64; HISTORY]; MAX_STATES],
    taken: [AtomicU32; MAX_STATES],
    /// The shortest sleep that pays for a measured state.
    pays: [AtomicU64; MAX_STATES],
}

impl Picker {
    pub const fn new() -> Self {
        Picker {
            cores: [const { Core::new() }; MAX_CORES],
            depth: AtomicU32::new(0),
            proven: AtomicU32::new(0),
            barred: AtomicU32::new(u32::MAX),
            costs: [const { [const { AtomicU64::new(0) }; HISTORY] }; MAX_STATES],
            taken: [const { AtomicU32::new(0) }; MAX_STATES],
            pays: [const { AtomicU64::new(0) }; MAX_STATES],
        }
    }

    pub fn depth(&self) -> u32 {
        self.depth.load(Relaxed)
    }

    pub fn set_depth(&self, n: u32) {
        self.depth.store(n.min(MAX_STATES as u32 - 1), Relaxed);
    }

    /// The state for a sleep that starts now. `next` is the time to its
    /// deadline; None when only an event can end it.
    pub fn pick(&self, core: usize, next: Option<u64>, gates: u8) -> u32 {
        let top = self.depth().min(self.barred.load(Relaxed) - 1);
        if top == 0 || gates != 0 {
            return 0;
        }
        let Some(average) = self.cores[core.min(MAX_CORES - 1)].average() else {
            return 0;
        };
        let expect = next.map_or(average, |n| n.min(average));
        if expect < MIN_DEEP_US {
            return 0;
        }
        let proven = self.proven.load(Relaxed).min(top);
        for s in 1..=proven {
            if expect < self.pays[s as usize].load(Relaxed) {
                return s - 1;
            }
        }
        if proven < top && next.is_some() && expect >= UNMEASURED_US {
            return proven + 1;
        }
        proven
    }

    /// A sleep in `state` has ended after `slept`. `late` is how far past its
    /// deadline it ended; None when something else woke it first.
    pub fn record(&self, core: usize, state: u32, slept: u64, late: Option<u64>) {
        let s = state as usize % MAX_STATES;
        self.cores[core.min(MAX_CORES - 1)].record(s, slept);
        if s > 0
            && let Some(late) = late
        {
            self.measured(s, late);
        }
    }

    /// Take in one wake cost. Two cores can do this at the same time, and then
    /// one may read the other's slot before it is written. That puts one old
    /// value among the eight the median is taken from, and the next wake takes
    /// the median again: no reason for a lock.
    fn measured(&self, s: usize, late: u64) {
        let n = self.taken[s].load(Relaxed) as usize;
        self.costs[s][n % HISTORY].store(late, Relaxed);
        let next = n + 1;
        self.taken[s].store(if next == 2 * HISTORY { HISTORY } else { next } as u32, Relaxed);
        if next < MIN_SAMPLES {
            return;
        }
        let have = next.min(HISTORY);
        let mut v = [0; HISTORY];
        for (to, from) in v.iter_mut().zip(&self.costs[s]) {
            *to = from.load(Relaxed);
        }
        v[..have].sort_unstable();
        let cost = v[have / 2];
        if cost > WAKE_LIMIT_US {
            self.barred.fetch_min(s as u32, Relaxed);
            return;
        }
        self.pays[s].store((cost * FACTOR).max(MIN_DEEP_US), Relaxed);
        self.proven.fetch_max(s as u32, Relaxed);
    }

    /// For the speed report: how often each state was entered and the time spent
    /// in it, over all cores.
    pub fn stats(&self) -> [(u64, u64); MAX_STATES] {
        core::array::from_fn(|s| {
            self.cores.iter().fold((0, 0), |(n, t), c| (n + c.entries[s].load(Relaxed), t + c.slept[s].load(Relaxed)))
        })
    }

    /// The wake cost each state is judged by, as four times its median; 0 for a
    /// state that has not been measured or was too expensive.
    pub fn pays(&self, s: usize) -> u64 {
        self.pays[s % MAX_STATES].load(Relaxed)
    }
}
