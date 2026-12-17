use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::{cpu, crypt, ed25519, exception, heap, mmu, println, sha512, timer};

const TICK_HZ: u64 = 1000;
const TICKS_TO_COUNT: u64 = 100;
const TIMER_TIMEOUT_US: u64 = 2_000_000;

pub fn run() -> bool {
    // The timer check counts 100 ticks at 1000 Hz. It used to be a 100 ms wait
    // of its own on the boot core before the other checks (100,002 us of a
    // 773 ms ready on the real Wyse). Interrupts are on here - both boards
    // enable them before the self-tests - so the beat starts first, the ticks
    // arrive while the CPU-bound checks run, and the timer check at the end
    // only waits out whatever is left of its 100 ms.
    // The beat may already be running: the Wyse arms it before its device
    // bring-up (`arm_timer_check`), so the ticks arrive under that work too.
    let ticking = TimerCheck::start();
    let results = [
        check("MMU and caches", mmu_on()),
        check("exception vectors", breakpoint()),
        check("memory protection", protection()),
        check("password hashing", hashing()),
        check("package signatures", signatures()),
        check("Wi-Fi key derivation", wifi_keys()),
        check("memory allocator", allocator()),
        check("timer interrupts", ticking.finish()),
    ];
    results.iter().all(|&ok| ok)
}

fn allocator() -> Result<(), &'static str> {
    let (before, size) = heap::usage();
    if size == 0 {
        return Err("no heap");
    }
    let mut blocks: Vec<Vec<u8>> = Vec::new();
    for i in 0..64usize {
        let mut v = Vec::new();
        v.try_reserve_exact(1 + i * 97).map_err(|_| "allocation failed")?;
        v.resize(1 + i * 97, i as u8);
        blocks.push(v);
    }
    for i in (0..64).step_by(2) {
        blocks[i] = Vec::new();
    }
    let mut big = Vec::new();
    big.try_reserve_exact(1 << 20).map_err(|_| "1 MiB allocation failed")?;
    big.resize(1 << 20, 0xA5u8);
    if blocks.iter().enumerate().any(|(i, b)| b.iter().any(|&x| x != i as u8)) || big.iter().any(|&x| x != 0xA5) {
        return Err("allocated memory was overwritten");
    }
    drop(blocks);
    drop(big);
    if heap::usage().0 != before {
        return Err("memory was not given back");
    }
    Ok(())
}

fn check(name: &str, result: Result<(), &'static str>) -> bool {
    match result {
        Ok(()) => {
            println!("  ok    {name}");
            true
        }
        Err(why) => {
            println!("  FAIL  {name}: {why}");
            false
        }
    }
}

const ABC_SHA512: [u8; 64] = [0xdd, 0xaf, 0x35, 0xa1, 0x93, 0x61, 0x7a, 0xba, 0xcc, 0x41, 0x73, 0x49, 0xae, 0x20, 0x41, 0x31, 0x12, 0xe6, 0xfa, 0x4e, 0x89, 0xa9, 0x7e, 0xa2, 0x0a, 0x9e, 0xee, 0xe6, 0x4b, 0x55, 0xd3, 0x9a, 0x21, 0x92, 0x99, 0x2a, 0x27, 0x4f, 0xc1, 0xa8, 0x36, 0xba, 0x3c, 0x23, 0xa3, 0xfe, 0xeb, 0xbd, 0x45, 0x4d, 0x44, 0x23, 0x64, 0x3c, 0xe8, 0x0e, 0x2a, 0x9a, 0xc9, 0x4f, 0xa5, 0x4c, 0xa4, 0x9f];
const CRYPT_PASSWORD: &[u8] = b"the minimum number is still observed";
const CRYPT_HASH: &str =
    "$6$rounds=1000$roundstoolow$kUMsbe306n21p9R.FRkW3IGn.S9NPN0x50YhH1xhLsPuWGsUSklZt58jaTfF4ZEQpyUNGc0dqbpBYYBaHHrsX.";

fn hashing() -> Result<(), &'static str> {
    if sha512::digest(b"abc") != ABC_SHA512 {
        return Err("SHA-512 gives a wrong digest");
    }
    if !crypt::verify(CRYPT_PASSWORD, CRYPT_HASH) {
        return Err("SHA-512 crypt gives a wrong hash");
    }
    if crypt::verify(b"wrong", CRYPT_HASH) {
        return Err("a wrong password was accepted");
    }
    Ok(())
}

const RFC8032_KEY: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
const RFC8032_SIG: &str = "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00";

fn signatures() -> Result<(), &'static str> {
    let key = ed25519::from_hex::<32>(RFC8032_KEY).ok_or("bad test key")?;
    let mut sig = ed25519::from_hex::<64>(RFC8032_SIG).ok_or("bad test signature")?;
    if !ed25519::verify(&key, &[0x72], &sig) {
        return Err("a good Ed25519 signature was refused");
    }
    sig[63] ^= 0x80;
    if ed25519::verify(&key, &[0x72], &sig) {
        return Err("a forged Ed25519 signature was accepted");
    }
    Ok(())
}

fn wifi_keys() -> Result<(), &'static str> {
    if crate::sha1::digest(b"abc") != ed25519::from_hex::<20>("a9993e364706816aba3e25717850c26c9cd0d89d").ok_or("bad test digest")? {
        return Err("SHA-1 gave the wrong digest");
    }
    let want = ed25519::from_hex::<32>("f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e").ok_or("bad test key")?;
    if crate::sha1::wpa_pmk(b"password", b"IEEE") != want {
        return Err("the WPA key from a password was wrong");
    }
    Ok(())
}

fn mmu_on() -> Result<(), &'static str> {
    if mmu::enabled() { Ok(()) } else { Err("SCTLR_EL1 does not show M, C and I set") }
}

fn protection() -> Result<(), &'static str> {
    let (text, _) = mmu::text_range();
    if !exception::probe_faults(mmu::kernel_block(), false) {
        return Err("memory below the kernel is mapped");
    }
    if !exception::probe_faults(mmu::stack_guard(), false) {
        return Err("stack guard page is mapped");
    }
    if exception::probe_faults(text, false) {
        return Err("kernel code is not readable");
    }
    if !exception::probe_faults(text, true) {
        return Err("kernel code is writable");
    }
    Ok(())
}

fn breakpoint() -> Result<(), &'static str> {
    let before = exception::breakpoints();
    cpu::breakpoint();
    if exception::breakpoints() == before + 1 { Ok(()) } else { Err("breakpoint was not handled") }
}

/// The timer check, split so the beat runs underneath the other checks.
struct TimerCheck {
    start_ticks: u64,
    start: u64,
}

/// The window an early [`arm_timer_check`] opened: start tick count and start
/// time, with `ARMED` saying they are set. Core 0 alone writes and reads them.
static ARMED: AtomicBool = AtomicBool::new(false);
static ARMED_TICKS: AtomicU64 = AtomicU64::new(0);
static ARMED_AT: AtomicU64 = AtomicU64::new(0);

/// Start the timer check's 1000 Hz beat now, on the boot core, so its 100
/// ticks arrive under whatever the boot does before the self-tests (on the
/// Wyse, the device bring-up). Interrupts must already be on. `run` picks up
/// the window; without this call it opens its own, as before.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn arm_timer_check() {
    if ARMED.load(Ordering::Relaxed) {
        return;
    }
    ARMED_TICKS.store(timer::ticks(), Ordering::Relaxed);
    ARMED_AT.store(timer::now(), Ordering::Relaxed);
    ARMED.store(true, Ordering::Relaxed);
    timer::start_periodic(TICK_HZ);
}

impl TimerCheck {
    fn start() -> Self {
        arm_timer_check();
        TimerCheck { start_ticks: ARMED_TICKS.load(Ordering::Relaxed), start: ARMED_AT.load(Ordering::Relaxed) }
    }

    /// Wait for whatever is left of the 100 ticks, then judge the rate over the
    /// whole window: more ticks than the elapsed time allows means the timer
    /// runs fast. Fewer is not a failure - a check that runs with interrupts
    /// masked delays a tick, and the deadline timer re-arms from the late one.
    fn finish(self) -> Result<(), &'static str> {
        let deadline = self.start + timer::us_to_ticks(TIMER_TIMEOUT_US);
        while timer::ticks() < self.start_ticks + TICKS_TO_COUNT {
            if timer::now() > deadline {
                timer::stop();
                return Err("no timer interrupts within 2 s");
            }
            // A one-shot wake on this core since the window opened (an idle
            // nap through `timer::wake_at`) ends the beat; start it again.
            // Ticks lost in the gap only lengthen the wait, and the rate check
            // below allows for fewer, never more.
            if !timer::periodic() {
                timer::start_periodic(TICK_HZ);
            }
            crate::cpu::wfi();
        }
        timer::stop();
        let counted = timer::ticks() - self.start_ticks;
        let elapsed_us = timer::ticks_to_us(timer::now() - self.start);
        println!("        {counted} ticks at {TICK_HZ} Hz in {elapsed_us} us");
        if counted * 1_000_000 / TICK_HZ * 9 / 10 > elapsed_us {
            return Err("ticks arrived faster than programmed");
        }
        Ok(())
    }
}
