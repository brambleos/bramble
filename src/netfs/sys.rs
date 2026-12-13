use crate::clock;

pub fn random(buf: &mut [u8]) {
    crate::random::fill(buf);
}

pub fn unix_time() -> u64 {
    clock::now()
}

pub fn filetime() -> u64 {
    (clock::now() + 11_644_473_600) * 10_000_000
}
