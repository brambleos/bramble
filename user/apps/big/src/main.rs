#![no_std]
#![no_main]

const SIZE: usize = 32 << 20;

static mut BIG: [u64; SIZE / 8] = [0; SIZE / 8];

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    let words = (&raw mut BIG).cast::<u64>();
    for i in 0..SIZE / 8 {
        if unsafe { words.add(i).read_volatile() } != 0 {
            rt::println!("big: byte {} is not zero", i * 8);
            return 1;
        }
    }
    for i in (0..SIZE / 8).step_by(512) {
        unsafe { words.add(i).write_volatile(i as u64) };
    }
    for i in (0..SIZE / 8).step_by(512) {
        if unsafe { words.add(i).read_volatile() } != i as u64 {
            rt::println!("big: word {i} did not keep its value");
            return 1;
        }
    }
    rt::println!("big: {} MiB zeroed and writable", SIZE >> 20);
    0
}
