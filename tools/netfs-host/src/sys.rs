use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static N: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

pub fn random(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        let mut x = N.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed) ^ SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 29;
        *b = x as u8;
    }
}

pub fn unix_time() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

pub fn filetime() -> u64 {
    (unix_time() + 11_644_473_600) * 10_000_000
}
