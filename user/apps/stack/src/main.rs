#![no_std]
#![no_main]

use rt as _;

#[inline(never)]
fn down(depth: u64) -> u64 {
    let mut frame = [depth; 32];
    core::hint::black_box(&mut frame);
    if depth == u64::MAX {
        return frame[0];
    }
    down(depth + 1).wrapping_add(frame[31])
}

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    down(0) as i32
}
