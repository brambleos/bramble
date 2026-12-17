mod chacha;

pub use chacha::wipe;
mod source;
#[cfg(not(feature = "wyse"))]
mod virtio;

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::sha512::Sha512;
use crate::smp::MAX_CORES;
use crate::sync::SpinLock;
use crate::timer;

const BUF: usize = 2 * chacha::WIDE;
const DIRECT: usize = 128;
const RESEED_US: u64 = 60_000_000;
const EARLY_US: u64 = 250_000;
const WANT_BITS: u64 = 512;
pub const GENERATOR: u32 = 2;

struct Pool {
    state: [u8; 64],
    hw_bits: u64,
    jitter: u64,
    next: u64,
}

struct Core {
    key: [u32; 8],
    buf: [u8; BUF],
    at: usize,
    epoch: u64,
}

static POOL: SpinLock<Pool> = SpinLock::new(Pool { state: [0; 64], hw_bits: 0, jitter: 0, next: 0 });
static CORES: [SpinLock<Core>; MAX_CORES] = [const { SpinLock::new(Core { key: [0; 8], buf: [0; BUF], at: BUF, epoch: u64::MAX }) }; MAX_CORES];
static GEN: AtomicU64 = AtomicU64::new(0);
static NEXT: AtomicU64 = AtomicU64::new(0);
static SEEDED: AtomicBool = AtomicBool::new(false);

fn absorb(p: &mut Pool, label: &[u8], data: &[u8]) {
    let mut h = Sha512::new();
    h.update(&p.state);
    h.update(label);
    h.update(data);
    h.update(&timer::now().to_le_bytes());
    p.state = h.finish();
}

fn jitter(p: &mut Pool, samples: usize) {
    let mut h = Sha512::new();
    h.update(&p.state);
    let mut last = timer::now();
    let mut scratch = [0u8; 64];
    for i in 0..samples {
        let mut s = Sha512::new();
        s.update(&scratch);
        s.update(&(i as u64).to_le_bytes());
        scratch = s.finish();
        let now = timer::now();
        h.update(&now.wrapping_sub(last).to_le_bytes());
        h.update(&[scratch[0]]);
        last = now;
    }
    p.state = h.finish();
    p.jitter += samples as u64;
    chacha::wipe(&mut scratch);
}

fn harvest(p: &mut Pool) -> u64 {
    let mut words = [0u32; 16];
    let n = source::read(&mut words);
    if n > 0 {
        let mut bytes = [0u8; 64];
        for (b, w) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&words[..n]) {
            *b = w.to_le_bytes();
        }
        absorb(p, b"hw", &bytes[..4 * n]);
        p.hw_bits += 32 * n as u64;
        chacha::wipe(&mut bytes);
        chacha::wipe_words(&mut words);
    }
    32 * n as u64
}

fn schedule(p: &mut Pool, now: u64) {
    let wait = if p.hw_bits >= WANT_BITS || !source::present() { RESEED_US } else { EARLY_US };
    p.next = now + timer::us_to_ticks(wait);
    NEXT.store(p.next, Ordering::Relaxed);
}

pub fn init() {
    let mut p = POOL.lock();
    absorb(&mut p, b"boot", &timer::freq().to_le_bytes());
    source::start();
    jitter(&mut p, 1024);
    harvest(&mut p);
    schedule(&mut p, timer::now());
    SEEDED.store(true, Ordering::Release);
    GEN.fetch_add(1, Ordering::Release);
}

pub fn settle() {
    let deadline = timer::now() + timer::us_to_ticks(50_000);
    {
        let mut p = POOL.lock();
        while p.hw_bits < WANT_BITS && source::present() && timer::now() < deadline {
            if harvest(&mut p) == 0 {
                core::hint::spin_loop();
            }
        }
        if p.hw_bits == 0 && source::present() {
            source::silent();
        }
        if p.hw_bits < WANT_BITS {
            jitter(&mut p, 4096);
        }
        schedule(&mut p, timer::now());
        GEN.fetch_add(1, Ordering::Release);
    }
    crate::println!("{}", report());
}

pub fn report() -> alloc::string::String {
    let p = POOL.lock();
    let (hw, jit) = (p.hw_bits, p.jitter);
    drop(p);
    alloc::format!(
        "random: ChaCha20 generator {GENERATOR} per core with key erasure, seeded from {}; {hw} bits from hardware and {jit} timer jitter samples so far; reseeds from {} every {} s",
        source::describe(),
        if source::present() { "hardware" } else { "timer jitter" },
        RESEED_US / 1_000_000
    )
}

fn reseed() {
    let now = timer::now();
    if now < NEXT.load(Ordering::Relaxed) {
        return;
    }
    let Some(mut p) = POOL.try_lock() else { return };
    if now < p.next {
        return;
    }
    harvest(&mut p);
    if !source::present() {
        jitter(&mut p, 64);
    }
    schedule(&mut p, now);
    GEN.fetch_add(1, Ordering::Release);
}

fn rekey(c: &mut Core, core: usize) {
    if !SEEDED.load(Ordering::Acquire) {
        init();
    }
    let mut p = POOL.lock();
    let mut h = Sha512::new();
    h.update(&p.state);
    h.update(b"core");
    h.update(&(core as u64).to_le_bytes());
    h.update(&timer::now().to_le_bytes());
    let mut out = h.finish();
    let mut next = Sha512::new();
    next.update(&out);
    next.update(b"pool");
    p.state = next.finish();
    c.epoch = GEN.load(Ordering::Acquire);
    drop(p);
    c.key = chacha::key_words(out[..32].try_into().unwrap());
    chacha::wipe(&mut out);
    chacha::wipe(&mut c.buf);
    c.at = BUF;
}

fn refill(c: &mut Core) {
    chacha::stream(&c.key, 0, 0, &mut c.buf);
    c.key = chacha::key_words(c.buf[..32].try_into().unwrap());
    chacha::wipe(&mut c.buf[..32]);
    c.at = 32;
}

pub fn fill(out: &mut [u8]) {
    if out.is_empty() {
        return;
    }
    reseed();
    let core = crate::smp::core_id();
    let mut c = CORES[core].lock();
    if c.epoch != GEN.load(Ordering::Acquire) {
        rekey(&mut c, core);
    }
    if out.len() >= DIRECT {
        let mut block = [0u8; chacha::BLOCK];
        chacha::stream(&c.key, 0, 1, &mut block);
        let mut stream_key = c.key;
        c.key = chacha::key_words(block[..32].try_into().unwrap());
        drop(c);
        chacha::wipe(&mut block);
        chacha::stream(&stream_key, 0, 2, out);
        chacha::wipe_words(&mut stream_key);
        return;
    }
    let mut done = 0;
    while done < out.len() {
        if c.at >= BUF {
            refill(&mut c);
        }
        let n = (out.len() - done).min(BUF - c.at);
        let at = c.at;
        out[done..done + n].copy_from_slice(&c.buf[at..at + n]);
        chacha::wipe(&mut c.buf[at..at + n]);
        c.at += n;
        done += n;
    }
}

pub fn u32() -> u32 {
    let mut b = [0u8; 4];
    fill(&mut b);
    u32::from_le_bytes(b)
}
