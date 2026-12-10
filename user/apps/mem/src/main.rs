#![no_std]
#![no_main]

const PAGE: u64 = 4096;
const GROW: u64 = 8 << 20;
const BIG: u64 = 64 << 20;
const AGAIN: u64 = 16 << 20;

fn touch(at: u64, len: u64, value: u8) -> bool {
    let mut p = at;
    while p < at + len {
        unsafe { (p as *mut u8).write_volatile(value) };
        p += PAGE;
    }
    true
}

fn check(at: u64, len: u64, value: u8) -> bool {
    let mut p = at;
    while p < at + len {
        if unsafe { (p as *const u8).read_volatile() } != value {
            return false;
        }
        p += PAGE;
    }
    true
}

fn zero(at: u64, len: u64) -> bool {
    let mut p = at;
    while p < at + len {
        if unsafe { (p as *const u8).read_volatile() } != 0 {
            return false;
        }
        p += PAGE;
    }
    true
}

fn crash() -> i32 {
    let page = rt::mmap(0, PAGE, rt::PROT_READ | rt::PROT_WRITE, rt::MAP_PRIVATE | rt::MAP_ANONYMOUS);
    if page <= 0 {
        rt::println!("mmap: a page failed with {}", page);
        return 1;
    }
    unsafe { (page as *mut u8).write_volatile(1) };
    if rt::mprotect(page as u64, PAGE, rt::PROT_READ) != 0 {
        rt::println!("mprotect: failed");
        return 1;
    }
    rt::println!("mem: writing to the read-only page");
    unsafe { (page as *mut u8).write_volatile(2) };
    rt::println!("mem: the write was allowed");
    1
}

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    if rt::argc() > 1 {
        return crash();
    }
    let mut ok = true;
    let start = rt::brk(0);
    let grown = rt::brk(start + GROW);
    if grown < start + GROW {
        rt::println!("brk: asked for {} bytes, got {}", GROW, grown - start);
        ok = false;
    } else if !zero(start, GROW) {
        rt::println!("brk: the new pages are not zeroed");
        ok = false;
    } else {
        touch(start, GROW, 0xA5);
        if check(start, GROW, 0xA5) {
            rt::println!("brk: grew {} MiB and wrote every page", GROW >> 20);
        } else {
            rt::println!("brk: the pages did not keep their values");
            ok = false;
        }
    }

    let big = rt::mmap(0, BIG, rt::PROT_READ | rt::PROT_WRITE, rt::MAP_PRIVATE | rt::MAP_ANONYMOUS);
    if big <= 0 {
        rt::println!("mmap: 64 MiB failed with {}", big);
        ok = false;
    } else {
        if !zero(big as u64, BIG) {
            rt::println!("mmap: the pages are not zeroed");
            ok = false;
        }
        touch(big as u64, BIG, 0x5A);
        if !check(big as u64, BIG, 0x5A) {
            rt::println!("mmap: the pages did not keep their values");
            ok = false;
        }
        if rt::munmap(big as u64, BIG) != 0 {
            rt::println!("munmap: failed");
            ok = false;
        }
        rt::println!("mmap: mapped, wrote and unmapped {} MiB", BIG >> 20);
    }

    let again = rt::mmap(0, AGAIN, rt::PROT_READ | rt::PROT_WRITE, rt::MAP_PRIVATE | rt::MAP_ANONYMOUS);
    if again <= 0 {
        rt::println!("mmap: the second {} MiB failed, the memory was not reused", AGAIN >> 20);
        ok = false;
    } else {
        touch(again as u64, AGAIN, 0x3C);
        rt::println!("mmap: mapped {} MiB again", AGAIN >> 20);
        rt::munmap(again as u64, AGAIN);
    }

    let page = rt::mmap(0, PAGE, rt::PROT_READ | rt::PROT_WRITE, rt::MAP_PRIVATE | rt::MAP_ANONYMOUS);
    if page <= 0 {
        rt::println!("mmap: a page failed with {}", page);
        ok = false;
    } else {
        touch(page as u64, PAGE, 1);
        if rt::mprotect(page as u64, PAGE, rt::PROT_READ) != 0 {
            rt::println!("mprotect: failed");
            ok = false;
        } else {
            rt::println!("mprotect: one page is now read-only");
        }
    }

    let wx = rt::mmap(0, PAGE, rt::PROT_READ | rt::PROT_WRITE | rt::PROT_EXEC, rt::MAP_PRIVATE | rt::MAP_ANONYMOUS);
    if wx != rt::EACCES {
        rt::println!("mmap: write and execute was allowed with {}", wx);
        ok = false;
    } else {
        rt::println!("mmap: write with execute refused");
    }

    const RW: u64 = rt::PROT_READ | rt::PROT_WRITE;
    const ANON: u64 = rt::MAP_PRIVATE | rt::MAP_ANONYMOUS;
    if rt::stack() % 16 != 0 {
        rt::println!("stack: the start stack is not 16-byte aligned");
        ok = false;
    }
    let two = rt::mmap(0, 2 * PAGE, RW, ANON);
    if two <= 0 || rt::munmap(two as u64, PAGE) != 0 {
        rt::println!("munmap: could not unmap half of a mapping");
        ok = false;
    } else {
        let kept = two as u64 + PAGE;
        touch(kept, PAGE, 0x11);
        let fresh = rt::mmap(0, 2 * PAGE, RW, ANON);
        if fresh > 0 {
            touch(fresh as u64, 2 * PAGE, 0x22);
        }
        if check(kept, PAGE, 0x11) {
            rt::println!("munmap: half a mapping unmapped, the other half kept");
        } else {
            rt::println!("munmap: the kept half shares memory with a new mapping");
            ok = false;
        }
        rt::munmap(kept, PAGE);
        if fresh > 0 {
            rt::munmap(fresh as u64, 2 * PAGE);
        }
    }
    if rt::munmap(two as u64, 0) != rt::EINVAL || rt::munmap(two as u64 + 1, PAGE) != rt::EINVAL {
        rt::println!("munmap: a zero length or unaligned address was not refused");
        ok = false;
    }
    if rt::mmap(0, PAGE, RW, rt::MAP_PRIVATE) != rt::EBADF || rt::mmap(0, 0, RW, ANON) != rt::EINVAL {
        rt::println!("mmap: a file mapping without a file or zero length was not refused");
        ok = false;
    }
    let top = rt::brk(0);
    if rt::brk(start - PAGE) != top {
        rt::println!("brk: moved below where it started");
        ok = false;
    }
    let end = top.next_multiple_of(PAGE);
    let fixed = rt::mmap(end, PAGE, RW, ANON | rt::MAP_FIXED_NOREPLACE);
    if fixed != end as i64 {
        rt::println!("mmap: MAP_FIXED_NOREPLACE after the break failed with {}", fixed);
        ok = false;
    } else {
        if rt::brk(end + 2 * PAGE) != top {
            rt::println!("brk: grew over a mapping");
            ok = false;
        }
        rt::munmap(end, PAGE);
    }
    rt::println!("mem: edge cases checked");

    let mut pages = 0u64;
    loop {
        let at = rt::mmap(0, 1 << 20, rt::PROT_READ | rt::PROT_WRITE, rt::MAP_PRIVATE | rt::MAP_ANONYMOUS);
        if at <= 0 {
            if at != rt::ENOMEM {
                rt::println!("mmap: expected -ENOMEM, got {}", at);
                ok = false;
            }
            break;
        }
        pages += 1;
    }
    rt::println!("mmap: mapped {} MiB before running out", pages);
    if rt::madvise(0, 0, 0) != 0 {
        rt::println!("madvise: failed");
        ok = false;
    }
    if rt::mremap(0, PAGE, 2 * PAGE, 0) != rt::EFAULT {
        rt::println!("mremap: an unmapped address did not answer -EFAULT");
        ok = false;
    }
    rt::println!("mem ok");
    if ok { 0 } else { 1 }
}
