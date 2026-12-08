#![no_std]
#![no_main]

const MAX: usize = 256;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    let mut buf = [0u8; MAX];
    loop {
        let n = rt::read(0, &mut buf);
        if n < 0 {
            rt::println!("echo-lines: read failed with {n}");
            return 1;
        }
        if n == 0 {
            break;
        }
        let mut text = [0u8; MAX];
        let len = (n as usize).min(MAX);
        for i in 0..len {
            text[i] = buf[i].to_ascii_uppercase();
        }
        rt::write_all(1, &text[..len]);
    }
    rt::println!("echo-lines: end of input");
    0
}
