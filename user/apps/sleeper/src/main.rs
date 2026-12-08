#![no_std]
#![no_main]

use rt::{CLOCK_MONOTONIC, Timespec};

fn now_us() -> u64 {
    let mut t = Timespec::default();
    rt::clock_gettime(CLOCK_MONOTONIC, &mut t);
    t.as_us()
}

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    let start = now_us();
    for i in 1..=3 {
        rt::nanosleep(&Timespec::from_us(200_000), None);
        rt::println!("tick {i} at {} ms", (now_us() - start) / 1000);
    }
    0
}
