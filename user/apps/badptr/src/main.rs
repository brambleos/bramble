#![no_std]
#![no_main]

const IMAGE: u64 = 0x40_0001_0000;
const WINDOW_END: u64 = 0x40_4000_0000;

const BAD: [(&str, u64, u64); 6] = [
    ("kernel memory at 0x80000", 0x8_0000, 16),
    ("kernel memory at 0x40280000", 0x4028_0000, 16),
    ("address 0", 0, 16),
    ("memory past its image", IMAGE + (32 << 20), 16),
    ("a range past the top of its stack", WINDOW_END - 8, 16),
    ("a range that wraps around", u64::MAX - 7, 16),
];

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    for (what, ptr, len) in BAD {
        let r = rt::write(rt::STDOUT, ptr as *const u8, len);
        if r != rt::EFAULT {
            rt::println!("badptr: write from {what} returned {r}");
            return 1;
        }
    }
    rt::println!("ok");
    0
}
