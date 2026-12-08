#![no_std]
#![no_main]

const MAGIC: u64 = 0x0123_4567_89AB_CDEF;

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    let mut ok = true;
    rt::println!("argc {}", rt::argc());
    for i in 0..rt::argc() {
        match rt::argv(i) {
            Some(a) => rt::println!("argv[{i}] {a}"),
            None => ok = false,
        }
    }
    match rt::env("HOME") {
        Some(home) => rt::println!("HOME {home}"),
        None => {
            rt::println!("no HOME in envp");
            ok = false;
        }
    }
    let pagesz = rt::auxv(rt::AT_PAGESZ).unwrap_or(0);
    rt::println!("AT_PAGESZ {pagesz}");
    if pagesz != 4096 {
        ok = false;
    }
    let mut random_ok = false;
    if let Some(at) = rt::auxv(rt::AT_RANDOM) {
        let bytes = unsafe { core::slice::from_raw_parts(at as *const u8, 16) };
        random_ok = bytes.iter().any(|&b| b != 0);
    }
    rt::println!("AT_RANDOM 16 bytes {}", if random_ok { "ok" } else { "bad" });
    ok &= random_ok;
    rt::set_tpidr(MAGIC);
    rt::nanosleep(&rt::Timespec::from_us(100_000), None);
    let kept = rt::get_tpidr();
    rt::println!("TPIDR_EL0 {:#x} {}", kept, if kept == MAGIC { "kept" } else { "lost" });
    ok &= kept == MAGIC;
    let tid = rt::gettid();
    let pid = rt::getpid();
    let uid = rt::getuid();
    rt::println!("tid {tid} pid {pid} uid {uid}");
    ok &= tid > 0 && pid > 0;
    if ok { rt::println!("abi ok") }
    if ok { 0 } else { 1 }
}
