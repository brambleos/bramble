#![no_std]
#![no_main]

use rt as _;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    loop {
        core::hint::spin_loop();
    }
}
