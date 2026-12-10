use core::sync::atomic::{AtomicU64, Ordering};

use crate::sha512::Sha512;
use crate::sync::SpinLock;
use crate::{clock, net, timer};

static POOL: SpinLock<[u8; 64]> = SpinLock::new([0; 64]);
static COUNT: AtomicU64 = AtomicU64::new(0);

pub fn stir(extra: &[u8]) {
    let mut pool = POOL.lock();
    let mut h = Sha512::new();
    h.update(&*pool);
    h.update(extra);
    h.update(&timer::now().to_le_bytes());
    *pool = h.finish();
}

pub fn random(buf: &mut [u8]) {
    let mut pool = POOL.lock();
    for chunk in buf.chunks_mut(32) {
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let mut h = Sha512::new();
        h.update(&*pool);
        h.update(&n.to_le_bytes());
        h.update(&timer::now().to_le_bytes());
        h.update(&net::random().to_le_bytes());
        h.update(&clock::now().to_le_bytes());
        let out = h.finish();
        chunk.copy_from_slice(&out[..chunk.len()]);
        pool.copy_from_slice(&{
            let mut next = Sha512::new();
            next.update(&out);
            next.update(b"next");
            next.finish()
        });
    }
}

pub fn unix_time() -> u64 {
    clock::now()
}

pub fn filetime() -> u64 {
    (clock::now() + 11_644_473_600) * 10_000_000
}
