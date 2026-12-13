//! Hardware random for x86_64: the CPU's own RDRAND/RDSEED. Gemini Lake
//! implements both (CPUID.1:ECX.30 and CPUID.7:EBX.18); RDSEED is preferred
//! because its entropy comes from the processor's on-die source at full
//! rate, while RDRAND is a conditioned DRBG. Cost: one instruction per word,
//! 10-40 cycles; the shared pool (src/random.rs) re-keys from these plus
//! timer jitter, so a cold seed of 512 bits is a few hundred instructions.
//! There is no window to map, no warm-up wait, and no device that can be
//! silent, so start() only classifies and present() never goes false.

use core::arch::asm;
use core::sync::atomic::{AtomicU8, Ordering};

const NONE: u8 = 0;
const RDSEED: u8 = 1;
const RDRAND: u8 = 2;

static KIND: AtomicU8 = AtomicU8::new(NONE);

/// Classify once at boot. No I/O, no wait: two CPUID reads.
pub fn start() {
    let ecx1 = super::cpu::cpuid(1, 0).2;
    let ebx7 = super::cpu::cpuid(7, 0).1;
    KIND.store(
        if ebx7 & (1 << 18) != 0 {
            RDSEED
        } else if ecx1 & (1 << 30) != 0 {
            RDRAND
        } else {
            NONE
        },
        Ordering::Release,
    );
}

pub fn present() -> bool {
    KIND.load(Ordering::Acquire) != NONE
}

/// A bounded retry: RDSEED needs on average ~50 attempts for a 64-bit seed
/// (its self-test load is high), RDRAND succeeds within a handful. A run of
/// failures returns what was filled; the pool treats a short read as less
/// entropy, never as a hang.
fn one(word: &mut u64, rdseed: bool) -> bool {
    let mut w = *word;
    let mut ok: u64 = 0;
    unsafe {
        // al is clobbered between setc and movzx; ok comes back 0 or 1.
        // The word keeps its value on failure so a retry sees no damage.
        if rdseed {
            asm!("rdseed {q}", "setc al", "movzx {c}, al", q = inout(reg) w, c = inout(reg) ok, lateout("rax") _, options(nostack));
        } else {
            asm!("rdrand {q}", "setc al", "movzx {c}, al", q = inout(reg) w, c = inout(reg) ok, lateout("rax") _, options(nostack));
        }
    }
    *word = w;
    ok != 0
}

pub fn read(out: &mut [u32]) -> usize {
    let kind = KIND.load(Ordering::Acquire);
    if kind == NONE {
        return 0;
    }
    let rdseed = kind == RDSEED;
    let mut n = 0;
    while n + 1 < out.len() {
        let mut w = 0u64;
        if !one(&mut w, rdseed) {
            break;
        }
        out[n] = w as u32;
        out[n + 1] = (w >> 32) as u32;
        n += 2;
    }
    n
}

pub fn silent() {}

pub fn describe() -> alloc::string::String {
    match KIND.load(Ordering::Acquire) {
        RDSEED => alloc::string::String::from("the CPU RDSEED instruction and timer jitter"),
        RDRAND => alloc::string::String::from("the CPU RDRAND instruction and timer jitter"),
        _ => alloc::string::String::from("timer jitter only: this CPU offers no RDRAND"),
    }
}
