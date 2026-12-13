use core::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering};

#[cfg(not(feature = "wyse"))]
use crate::mmio::Mmio;

const NONE: u8 = 0;
const BCM2835: u8 = 1;
const RNG200: u8 = 2;
const VIRTIO: u8 = 3;
const FAILED: u8 = 4;

const FROM_TREE: u8 = 1;
const FROM_BOARD: u8 = 2;

static KIND: AtomicU8 = AtomicU8::new(NONE);
static WHENCE: AtomicU8 = AtomicU8::new(NONE);
static BASE: AtomicUsize = AtomicUsize::new(0);
static LAST: AtomicU32 = AtomicU32::new(0);
static SEEN: AtomicU8 = AtomicU8::new(0);
static WHY: AtomicU8 = AtomicU8::new(0);
static TREE: crate::sync::SpinLock<[u8; 32]> = crate::sync::SpinLock::new([0; 32]);

const BCM_CTRL: usize = 0x00;
const BCM_STATUS: usize = 0x04;
const BCM_DATA: usize = 0x08;
const BCM_INT_MASK: usize = 0x10;
const BCM_WARMUP: u32 = 0x40000;

const R200_CTRL: usize = 0x00;
const R200_ENABLE: u32 = 0x1FFF;
const R200_INT_STATUS: usize = 0x18;
const R200_LOCKOUT: u32 = 1 << 31;
const R200_DATA: usize = 0x20;
const R200_COUNT: usize = 0x24;

#[cfg(feature = "pi3")]
const BOARD: Option<(u8, usize)> = Some((BCM2835, crate::board::PERIPHERAL_BASE + 0x10_4000));
#[cfg(feature = "pi4")]
const BOARD: Option<(u8, usize)> = None;
#[cfg(feature = "pi5")]
const BOARD: Option<(u8, usize)> = None;
#[cfg(feature = "virt")]
const BOARD: Option<(u8, usize)> = None;
// wyse: no Pi RNG window; RDRAND answers through the arch facade (rng.rs).
#[cfg(feature = "wyse")]
const BOARD: Option<(u8, usize)> = None;

fn kind_of(compatible: &[u8]) -> Option<u8> {
    match compatible {
        b"brcm,bcm2835-rng" => Some(BCM2835),
        b"brcm,bcm2711-rng200" | b"brcm,iproc-rng200" | b"brcm,bcm7211-rng200" | b"brcm,bcm7278-rng200" => Some(RNG200),
        _ => None,
    }
}

fn looks_like_rng(c: &[u8]) -> bool {
    c.windows(3).any(|w| w == b"rng")
}

/// The BCM2835/RNG200/virtio-mmio windows are Pi hardware. On the Wyse the
/// CPU's RDRAND answers through the arch facade instead (rng.rs).
pub fn start() {
    #[cfg(feature = "wyse")]
    crate::arch::rng::start();
    #[cfg(not(feature = "wyse"))]
    pi_start();
}

#[cfg(not(feature = "wyse"))]
fn pi_start() {
    let tree = crate::dtb::find(looks_like_rng);
    if let Some((name, _)) = tree {
        let mut t = TREE.lock();
        let n = name.len().min(t.len());
        t[..n].copy_from_slice(&name[..n]);
    }
    let chosen = match tree.and_then(|(name, at)| Some((kind_of(name)?, at as usize))) {
        Some(c) => {
            WHENCE.store(FROM_TREE, Ordering::Relaxed);
            Some(c)
        }
        None => {
            WHENCE.store(FROM_BOARD, Ordering::Relaxed);
            BOARD
        }
    };
    if let Some((kind, base)) = chosen {
        BASE.store(base, Ordering::Relaxed);
        let probe = if kind == BCM2835 { BCM_STATUS } else { R200_COUNT };
        if crate::exception::probe_faults(base as u64, false) || crate::exception::probe_faults((base + probe) as u64, false) {
            fail(4);
            return;
        }
        let m = unsafe { Mmio::new(base) };
        match kind {
            BCM2835 => {
                if m.read(BCM_CTRL) & 1 == 0 {
                    m.write(BCM_STATUS, BCM_WARMUP);
                    m.write(BCM_INT_MASK, m.read(BCM_INT_MASK) | 1);
                    m.write(BCM_CTRL, 1);
                }
            }
            _ => {
                let ctrl = m.read(R200_CTRL);
                if ctrl & R200_ENABLE == 0 {
                    m.write(R200_CTRL, (ctrl & !R200_ENABLE) | 1);
                }
            }
        }
        KIND.store(kind, Ordering::Release);
        return;
    }
    // Pi virtio-mmio window: not a Wyse device, so the probe is Pi-only.
    #[cfg(not(feature = "wyse"))]
    if let Some(base) = super::virtio::start() {
        BASE.store(base, Ordering::Relaxed);
        WHENCE.store(FROM_BOARD, Ordering::Relaxed);
        KIND.store(VIRTIO, Ordering::Release);
    }
}

pub fn present() -> bool {
    #[cfg(feature = "wyse")]
    return crate::arch::rng::present();
    #[cfg(not(feature = "wyse"))]
    matches!(KIND.load(Ordering::Acquire), BCM2835 | RNG200 | VIRTIO)
}

pub fn silent() {
    #[cfg(not(feature = "wyse"))]
    fail(3);
}

fn fail(why: u8) {
    WHY.store(why, Ordering::Relaxed);
    KIND.store(FAILED, Ordering::Release);
}

fn healthy(w: u32) -> bool {
    let seen = SEEN.load(Ordering::Relaxed);
    if seen > 0 && w == LAST.load(Ordering::Relaxed) {
        fail(1);
        return false;
    }
    LAST.store(w, Ordering::Relaxed);
    SEEN.store(seen.saturating_add(1), Ordering::Relaxed);
    true
}

pub fn read(out: &mut [u32]) -> usize {
    #[cfg(feature = "wyse")]
    {
        crate::arch::rng::read(out)
    }
    #[cfg(not(feature = "wyse"))]
    pi_read(out)
}

#[cfg(not(feature = "wyse"))]
fn pi_read(out: &mut [u32]) -> usize {
    let kind = KIND.load(Ordering::Acquire);
    let base = BASE.load(Ordering::Relaxed);
    let m = unsafe { Mmio::new(base) };
    let mut n = 0;
    match kind {
        BCM2835 => {
            let avail = (m.read(BCM_STATUS) >> 24) as usize;
            while n < avail.min(out.len()) {
                let w = m.read(BCM_DATA);
                if !healthy(w) {
                    return 0;
                }
                out[n] = w;
                n += 1;
            }
        }
        RNG200 => {
            if m.read(R200_INT_STATUS) & R200_LOCKOUT != 0 {
                fail(2);
                return 0;
            }
            let avail = (m.read(R200_COUNT) & 0xFF) as usize;
            while n < avail.min(out.len()) {
                let w = m.read(R200_DATA);
                if !healthy(w) {
                    return 0;
                }
                out[n] = w;
                n += 1;
            }
        }
        VIRTIO => {
            n = super::virtio::read(out);
            for &w in &out[..n] {
                if !healthy(w) {
                    return 0;
                }
            }
        }
        _ => {}
    }
    n
}

pub fn describe() -> alloc::string::String {
    #[cfg(feature = "wyse")]
    return crate::arch::rng::describe();
    #[cfg(not(feature = "wyse"))]
    pi_describe()
}

#[cfg(not(feature = "wyse"))]
fn pi_describe() -> alloc::string::String {
    use alloc::format;
    let base = BASE.load(Ordering::Relaxed);
    let tree = {
        let t = TREE.lock();
        let n = t.iter().position(|&c| c == 0).unwrap_or(t.len());
        alloc::string::String::from_utf8_lossy(&t[..n]).into_owned()
    };
    let whence = match (WHENCE.load(Ordering::Relaxed), tree.is_empty()) {
        (FROM_TREE, _) => format!("{tree} in the device tree"),
        (_, true) => alloc::string::String::from("no RNG node in the device tree, so the board's known address"),
        (_, false) => format!("the device tree names {tree}, which Bramble has no driver for, so the board's known address"),
    };
    match KIND.load(Ordering::Acquire) {
        BCM2835 => format!("the BCM2835 hardware RNG at {base:#x} ({whence}) and timer jitter"),
        RNG200 => format!("the RNG200 hardware RNG at {base:#x} ({whence}) and timer jitter"),
        VIRTIO => format!("QEMU's virtio-rng at {base:#x} and timer jitter"),
        FAILED => format!(
            "timer jitter only: the hardware RNG at {base:#x} ({whence}) {}",
            match WHY.load(Ordering::Relaxed) {
                1 => "repeated a word and was switched off",
                2 => "reports a failure lockout",
                4 => "faults when read, so the block is not there",
                _ => "gave no data within 50 ms",
            }
        ),
        _ if !tree.is_empty() => format!("timer jitter only: the device tree names {tree}, which Bramble has no driver for"),
        _ => alloc::string::String::from("timer jitter only: no hardware RNG in the device tree and no virtio-rng"),
    }
}
