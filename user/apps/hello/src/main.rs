#![no_std]
#![no_main]

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    rt::println!("Hello from a Bramble app");
    0
}
