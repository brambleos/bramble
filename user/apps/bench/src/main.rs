#![no_std]
#![no_main]

use rt::{CLOCK_MONOTONIC, Timespec};

const CALLS: u64 = 100_000;

fn now_us() -> u64 {
    let mut t = Timespec::default();
    rt::clock_gettime(CLOCK_MONOTONIC, &mut t);
    t.as_us()
}

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    let start = now_us();
    for _ in 0..CALLS {
        now_us();
    }
    let took = now_us() - start;
    rt::println!("syscall round trip: {} ns ({CALLS} calls in {took} us)", took * 1000 / CALLS);
    0
}
