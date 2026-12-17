//! Host tests for the x86_64 syscall adapter over a fake user memory.
use std::collections::BTreeMap;

use super::syscall_adapter::{
    pre, post, Frame, Post, Pre, UserMem, ADAPTER_NATIVE, ENOSYS, SCRATCH_SIZE,
};
use super::linux_abi::{
    ms_to_timespec, oflags_to_arm, stat_arm_to_x86, AT_FDCWD, AT_REMOVEDIR, AT_SYMLINK_NOFOLLOW,
    CREAT_FLAGS, FORK_FLAGS, O_DIRECTORY, O_DIRECTORY_ARM, O_NOFOLLOW, O_NOFOLLOW_ARM, VFORK_FLAGS,
};

/// A sparse page table: page number to a backing buffer.
#[derive(Default)]
struct Mem {
    pages: BTreeMap<u64, Vec<u8>>,
    last: u64, // end of the last allocation, for contiguous scratch
}

impl Mem {
    /// A fresh page-aligned region of at least `size` bytes, immediately
    /// after the previous one (page 0 is never used).
    fn alloc(&mut self, size: u64) -> u64 {
        let start = ((self.last + 0xfff) & !0xfff).max(0x1000);
        let end = (start + size + 0xfff) & !0xfff;
        for p in (start >> 12)..(end >> 12) {
            self.pages.entry(p).or_insert_with(|| vec![0u8; 4096]);
        }
        self.last = end;
        start
    }

    fn get_mut(&mut self, addr: u64) -> Option<&mut [u8]> {
        self.pages.get_mut(&(addr >> 12)).map(|p| &mut p[..])
    }

    fn put(&mut self, addr: u64, b: &[u8]) {
        assert!(UserMem::store(self, addr, b), "store {addr:#x}");
    }

    fn get(&mut self, addr: u64, b: &mut [u8]) {
        assert!(UserMem::load(self, addr, b), "load {addr:#x}");
    }
}

impl UserMem for Mem {
    fn load(&mut self, addr: u64, out: &mut [u8]) -> bool {
        let mut i = 0usize;
        while i < out.len() {
            let Some(p) = self.get_mut(addr + i as u64) else {
                return false;
            };
            let off = ((addr + i as u64) & 0xfff) as usize;
            if off > p.len() {
                return false;
            }
            let n = (p.len() - off).min(out.len() - i).max(1);
            out[i..i + n].copy_from_slice(&p[off..off + n]);
            i += n;
        }
        true
    }

    fn store(&mut self, addr: u64, in_: &[u8]) -> bool {
        let mut i = 0usize;
        while i < in_.len() {
            let Some(p) = self.get_mut(addr + i as u64) else {
                return false;
            };
            let off = ((addr + i as u64) & 0xfff) as usize;
            if off > p.len() {
                return false;
            }
            let n = (p.len() - off).min(in_.len() - i).max(1);
            p[off..off + n].copy_from_slice(&in_[i..i + n]);
            i += n;
        }
        true
    }

    fn copy(&mut self, dst: u64, src: u64, n: u64) -> bool {
        let mut buf = vec![0u8; n as usize];
        self.load(src, &mut buf) && self.store(dst, &buf)
    }
}

/// A frame with a scratch, for calls that do not use one.
fn frame(nr: u64, a: [u64; 6], mem: &mut Mem) -> Frame {
    Frame { nr, a, scratch: mem.alloc(SCRATCH_SIZE) }
}

fn put64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
}

#[test]
fn stat_round_trip() {
    let mut mem = Mem::default();
    let buf = mem.alloc(4096);
    // An arm64 stat the handler would write into the head of the buffer.
    let mut arm = [0u8; 128];
    put64(&mut arm, 0, 9); // dev
    put64(&mut arm, 8, 7); // ino
    put32(&mut arm, 16, 0o100755); // mode (nlink follows, per struct stat)
    put32(&mut arm, 20, 3); // nlink
    put32(&mut arm, 24, 1000);
    put32(&mut arm, 28, 1000);
    put32(&mut arm, 32, 0x1302);
    put64(&mut arm, 48, 123456); // size
    put64(&mut arm, 64, 100); // blocks
    mem.put(buf, &arm);
    let mut f = frame(5, [3, buf, 0, 0, 0, 0], &mut mem); // fstat
    let Pre::Run { post: Some(Post::Stat { buf: b }) } = pre(&mut f, &mut mem) else {
        panic!("expected Run with Stat");
    };
    assert_eq!(f.nr, 80); // arm64 fstat
    assert_eq!(f.a[0], 3);
    assert_eq!(b, buf);
    // The handler leaves the arm bytes in place; the post converts them.
    assert_eq!(post(Post::Stat { buf }, 0, &mut mem), 0);
    let mut x = [0u8; 144];
    mem.get(buf, &mut x);
    assert_eq!(x, stat_arm_to_x86(&arm));
    // The fields that moved: nlink becomes 64-bit and comes first; the
    // 32-bit mode/uid/gid keep their order and gain a pad before rdev.
    assert_eq!(u64_at(&x, 16), 3); // nlink
    assert_eq!(u32_at(&x, 24), 0o100755); // mode
    assert_eq!(u32_at(&x, 28), 1000); // uid
    assert_eq!(u32_at(&x, 32), 1000); // gid
    assert_eq!(x[36], 0); // __pad0
    assert_eq!(u64_at(&x, 40), 0x1302); // rdev
    assert_eq!(u64_at(&x, 48), 123456); // size
    assert_eq!(u64_at(&x, 64), 100); // blocks
}

#[test]
fn epoll_wait_three_events() {
    let mut mem = Mem::default();
    let events = mem.alloc(4096);
    let mut f = frame(232, [4, events, 8, 0, 0, 0], &mut mem); // epoll_wait
    let Pre::Run { post: Some(Post::Epoll { events: e, scratch }) } = pre(&mut f, &mut mem)
    else {
        panic!("expected Run with Epoll");
    };
    // aarch64 has no epoll_wait: the target is the pwait handler (22)
    // with a NULL mask, whose infinite wait matches the x86_64 call.
    assert_eq!(f.nr, 22); // arm64 epoll_pwait
    let evs = f.a[1]; // the epoll region of the scratch (0x00A0)
    assert_eq!(evs, scratch + 0x00A0);
    assert_eq!(f.a[2], 8);
    // The handler wakes with three events in the scratch; the event
    // field carries high bits that must be truncated on the way out.
    for i in 0..3u64 {
        let mut ev = [0u8; 16];
        put64(&mut ev, 0, (0xde00u64 << 32) | (0x0004_0001 + i));
        put64(&mut ev, 8, 100 + i);
        mem.put(evs + i * 16, &ev);
    }
    assert_eq!(post(Post::Epoll { events: e, scratch }, 3, &mut mem), 3);
    // Packed x86_64 events (musl): 12 bytes each, events@0 (4), data@4 (8).
    let mut got = [0u8; 36];
    mem.get(events, &mut got);
    assert_eq!(u32_at(&got, 0), 0x0004_0001, "event field must be the low 32 bits");
    assert_eq!(u64_at(&got, 4), 100);
    assert_eq!(u32_at(&got, 12), 0x0004_0002);
    assert_eq!(u64_at(&got, 16), 101);
    assert_eq!(u32_at(&got, 24), 0x0004_0003);
    assert_eq!(u64_at(&got, 28), 102);
}

#[test]
fn getdents_three_entries() {
    let mut mem = Mem::default();
    let buf = mem.alloc(4096);
    let mut f = frame(78, [4, buf, 4096, 0, 0, 0], &mut mem); // getdents
    let Pre::Run {
        post: Some(Post::Getdents { buf: b, scratch, .. }),
    } = pre(&mut f, &mut mem)
    else {
        panic!("expected Run with Getdents");
    };
    assert_eq!(f.nr, 61); // arm64 getdents64
    let dir = f.a[1]; // the dirent64 region of the scratch (0x20A0)
    assert_eq!(dir, scratch + 0x20A0);
    assert_eq!(f.a[2], 4096);
    // The handler writes three dirent64 records into the scratch: ino(8)
    // off(8) reclen(2) type(1) name@19, NUL-terminated, 8-aligned.
    let recs: [(&str, u64, u64, u8); 3] = [
        ("a.b", 1, 1, 7),
        ("cdefgh", 2, 2, 7),
        ("xyz", 42, 42, 8),
    ];
    let mut off = 0u64;
    for (name, ino, d_off, dtype) in recs {
        let reclen = (20 + name.len() + 7) & !7;
        let mut r = vec![0u8; reclen];
        put64(&mut r, 0, ino);
        put64(&mut r, 8, d_off);
        put32(&mut r, 16, reclen as u32);
        r[18] = dtype;
        r[19..19 + name.len()].copy_from_slice(name.as_bytes()); // NUL + padding zero
        mem.put(dir + off, &r);
        off += reclen as u64;
    }
    // 24 + 32 + 24 bytes in; the same sizes out, the name shifted to 18
    // and the type moved to the last byte of each record.
    assert_eq!(
        post(Post::Getdents { buf: b, scratch, count: 4096 }, off as i64, &mut mem),
        80
    );
    let mut g = [0u8; 80];
    mem.get(b, &mut g);
    // ino(8) off(8) reclen(2) name@18 NUL zero-padding type (last byte).
    assert_eq!(u64_at(&g, 0), 1);
    assert_eq!(u64_at(&g, 8), 1);
    assert_eq!(u16_at(&g, 16), 24);
    assert_eq!(&g[18..21], b"a.b");
    assert_eq!(g[21], 0, "NUL after the name");
    assert_eq!(g[22], 0, "padding");
    assert_eq!(g[23], 7, "d_type is the last byte");
    // The chain walks by reclen: the second record starts at 24.
    assert_eq!(u64_at(&g, 24), 2);
    assert_eq!(u16_at(&g, 40), 32);
    assert_eq!(&g[42..48], b"cdefgh");
    assert_eq!(g[48], 0, "NUL after the name");
    for i in 49..55 {
        assert_eq!(g[i], 0, "padding {i}");
    }
    assert_eq!(g[55], 7);
    // The third starts at 56.
    assert_eq!(u64_at(&g, 56), 42);
    assert_eq!(u16_at(&g, 72), 24);
    assert_eq!(&g[74..77], b"xyz");
    assert_eq!(g[77], 0);
    assert_eq!(g[78], 0);
    assert_eq!(g[79], 8);
    // A buffer that ends on a record boundary: the first 24-byte record
    // fits, the 32-byte next one does not, the walk returns what it wrote.
    let b2 = mem.alloc(4096);
    assert_eq!(
        post(Post::Getdents { buf: b2, scratch, count: 24 }, off as i64, &mut mem),
        24
    );
    let mut g2 = [0u8; 24];
    mem.get(b2, &mut g2);
    assert_eq!(u64_at(&g2, 0), 1);
    assert_eq!(&g2[18..21], b"a.b");
    assert_eq!(g2[21], 0);
    assert_eq!(g2[23], 7);
    // A buffer that ends in the middle of the second record: no partial
    // write, the walk stops before it and returns 24.
    let b3 = mem.alloc(4096);
    assert_eq!(
        post(Post::Getdents { buf: b3, scratch, count: 40 }, off as i64, &mut mem),
        24
    );
    let mut g3 = [0u8; 40];
    mem.get(b3, &mut g3);
    assert_eq!(u16_at(&g3, 16), 24);
    assert_eq!(&g3[18..21], b"a.b");
    assert_eq!(g3[23], 7);
    for i in 24..40 {
        assert_eq!(g3[i], 0, "no partial second record at {i}");
    }
}

#[test]
fn poll_timeouts() {
    // (ms, expected timespec seconds/nanos)
    for (ms, secs, nsecs) in [(0i64, 0u64, 0u64), (1500, 1, 500_000_000), (-1, 0, 0)] {
        let mut mem = Mem::default();
        let fds = mem.alloc(4096);
        let mut f = frame(7, [fds, 1, ms as u64, 0, 0, 0], &mut mem); // poll
        let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
            panic!("poll must run with no post-fixup");
        };
        assert_eq!(f.nr, 73); // arm64 ppoll
        assert_eq!(f.a[0], fds);
        assert_eq!(f.a[1], 1);
        if ms < 0 {
            assert_eq!(f.a[2], 0, "infinite poll: NULL timespec");
        } else {
            assert_eq!(f.a[2], f.scratch);
            let mut ts = [0u8; 16];
            mem.get(f.scratch, &mut ts);
            assert_eq!(ts, ms_to_timespec(ms));
            assert_eq!(u64_at(&ts, 0), secs);
            assert_eq!(u64_at(&ts, 8), nsecs);
        }
    }
}

#[test]
fn time_via_clock_gettime() {
    let mut mem = Mem::default();
    let tloc = mem.alloc(4096);
    let mut f = frame(201, [tloc, 0, 0, 0, 0, 0], &mut mem); // time
    let Pre::Run {
        post: Some(Post::Time { tloc: t, scratch }),
    } = pre(&mut f, &mut mem)
    else {
        panic!("expected Run with Time");
    };
    assert_eq!(f.nr, 113); // arm64 clock_gettime
    assert_eq!(f.a[0], 0, "CLOCK_REALTIME");
    assert_eq!(f.a[1], scratch);
    // The handler stores the timespec into the scratch.
    let mut ts = [0u8; 16];
    put64(&mut ts, 0, 1234);
    put64(&mut ts, 8, 1);
    mem.put(scratch, &ts);
    assert_eq!(post(Post::Time { tloc: t, scratch }, 0, &mut mem), 1234, "the answer is the time with a pointer too");
    let mut v = [0u8; 8];
    mem.get(tloc, &mut v);
    assert_eq!(u64_at(&v, 0), 1234, "the 8-byte time_t at tloc");
    // NULL tloc: the seconds come back in the return value.
    let mut mem = Mem::default();
    let mut f = frame(201, [0, 0, 0, 0, 0, 0], &mut mem);
    if let Pre::Run {
        post: Some(Post::Time { tloc, scratch }),
    } = pre(&mut f, &mut mem)
    {
        mem.put(scratch, &ts);
        assert_eq!(post(Post::Time { tloc, scratch }, 0, &mut mem), 1234);
    } else {
        panic!("expected Run with Time");
    }
}

#[test]
fn utime_semantics() {
    // struct utimbuf is two 64-bit times in whole seconds: access, then
    // modification. The second one was once read as microseconds, so every
    // real pair of times was EINVAL.
    let mut mem = Mem::default();
    let ubuf = mem.alloc(4096);
    let mut u = [0u8; 16];
    put64(&mut u, 0, 1_700_000_000);
    put64(&mut u, 8, (-1i64) as u64); // a second before 1970 is a time like any other
    mem.put(ubuf, &u);
    let mut f = frame(132, [4, ubuf, 0, 0, 0, 0], &mut mem); // utime
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("expected Run without post");
    };
    assert_eq!(f.nr, 88, "x86 utime targets the arm64 utimensat");
    assert_eq!(f.a, [AT_FDCWD, 4, f.scratch + 0x0010, 0, 0, 0]);
    let mut p = [0u8; 32];
    mem.get(f.scratch + 0x0010, &mut p);
    assert_eq!([u64_at(&p, 0), u64_at(&p, 8), u64_at(&p, 16), u64_at(&p, 24)], [1_700_000_000, 0, u64::MAX, 0]);
    // utimes: two timevals of two 64-bit numbers.
    let cases: [([i64; 4], Option<[i64; 4]>); 5] = [
        ([100, 0, 200, 250_000], Some([100, 0, 200, 250_000_000])),
        ([-1, 3, -1, 999_999], Some([-1, 3_000, -1, 999_999_000])),
        ([5, -1, 6, 0], None),
        ([5, 0, 6, 1_000_000], None),
        ([5, 0, 6, 1 << 32], None), // not a 32-bit number with padding
    ];
    for (tv, want) in cases {
        let mut mem = Mem::default();
        let at = mem.alloc(4096);
        let mut t = [0u8; 32];
        for (i, v) in tv.iter().enumerate() {
            put64(&mut t, i * 8, *v as u64);
        }
        mem.put(at, &t);
        let mut f = frame(235, [4, at, 0, 0, 0, 0], &mut mem); // utimes
        let got = pre(&mut f, &mut mem);
        let Some(want) = want else {
            assert_eq!(got, Pre::Done(-22), "{tv:?}");
            continue;
        };
        assert_eq!(got, Pre::Run { post: None });
        assert_eq!(f.nr, 88);
        let mut p = [0u8; 32];
        mem.get(f.scratch + 0x0010, &mut p);
        assert_eq!([0, 8, 16, 24].map(|i| u64_at(&p, i) as i64), want);
    }
    // No times at all: the handler's "now", a null array pointer.
    for nr in [132, 235] {
        let mut mem = Mem::default();
        let mut f = frame(nr, [4, 0, 0, 0, 0, 0], &mut mem);
        assert_eq!(pre(&mut f, &mut mem), Pre::Run { post: None });
        assert_eq!((f.nr, f.a[2]), (88, 0));
    }
    // futimesat carries the user's dirfd, not AT_FDCWD.
    let mut mem = Mem::default();
    let tv = mem.alloc(4096);
    mem.put(tv, &[0u8; 32]);
    let mut f = frame(261, [9, 4, tv, 0, 0, 0], &mut mem); // futimesat
    assert_eq!(pre(&mut f, &mut mem), Pre::Run { post: None });
    assert_eq!((f.nr, f.a[0]), (88, 9), "the user's dirfd stays");
}

#[test]
fn alarm_arms_a_one_shot() {
    // alarm(sec) is a one-shot: the seconds go in the itimerval value
    // slot (the kernel arms the timer from that slot, not the interval
    // slot) and a zero interval means no repeat. The new itimerval goes
    // at 0x1F80 and the old one the kernel writes at 0x1FA0: they cannot
    // share ITIM at 0x0030, where the old it_value would land on the new
    // it_value at 0x0040 and the handler's write of the old one would
    // zero the timer it just armed.
    let mut mem = Mem::default();
    let mut f = frame(37, [30, 0, 0, 0, 0, 0], &mut mem); // alarm(30)
    let Pre::Run {
        post: Some(Post::Alarm { scratch }),
    } = pre(&mut f, &mut mem)
    else {
        panic!("expected Run with Alarm");
    };
    assert_eq!(f.nr, 103); // arm64 setitimer
    assert_eq!(f.a[0], 0); // ITIMER_REAL
    assert_eq!(f.a[1], scratch + 0x1F80, "the new itimerval");
    assert_eq!(f.a[2], scratch + 0x1FA0, "the old itimerval, 32 bytes past the new one");
    let mut it = [0u8; 32];
    mem.get(f.a[1], &mut it);
    assert_eq!(u64_at(&it, 0), 0, "no repeat interval");
    assert_eq!(u64_at(&it, 16), 30, "the seconds are in the value slot");
    assert_eq!(u64_at(&it, 24), 0);
    // The two itimervals are disjoint: the old one is 32 bytes past the new
    // one, and the new one's value slot is only written by alarm() itself.
}

/// The old itimerval the kernel writes back is read from its own value
/// slot, not the new one's: the two regions are 32 bytes apart and the
/// post must not see the new it_value as the old, nor the reverse.
#[test]
fn alarm_regions_are_disjoint() {
    let mut mem = Mem::default();
    let mut f = frame(37, [7, 0, 0, 0, 0, 0], &mut mem);
    let Pre::Run { post: Some(Post::Alarm { scratch }) } = pre(&mut f, &mut mem) else { panic!() };
    // The kernel wrote the old it_value here; the post reads it back.
    let mut v = [0u8; 8];
    v.copy_from_slice(&42u64.to_le_bytes());
    mem.put(scratch + 0x1FA0 + 16, &v);
    assert_eq!(post(Post::Alarm { scratch }, 0, &mut mem), 42, "the old it_value is read from the old itimerval's value slot");
    // And the new it_value is not touched by that write: it sits at 0x1F90.
    let mut newv = [0u8; 8];
    mem.get(scratch + 0x1F80 + 16, &mut newv);
    assert_eq!(u64_at(&newv, 0), 7, "the new it_value stays what alarm() armed");
    // The kernel's EFAULT answer passes straight through.
    assert_eq!(post(Post::Alarm { scratch }, -14, &mut mem), -14);
    // The nearest second, but never 0 while an alarm is still to come.
    for (sec, usec, want) in [(0u64, 0u64, 0), (0, 1, 1), (0, 900_000, 1), (29, 999_990, 30), (3, 499_999, 3), (3, 500_000, 4)] {
        mem.put(scratch + 0x1FA0 + 16, &sec.to_le_bytes());
        mem.put(scratch + 0x1FA0 + 24, &usec.to_le_bytes());
        assert_eq!(post(Post::Alarm { scratch }, 0, &mut mem), want, "{sec} s {usec} us");
    }
}

/// The int arguments: the upper half of their register is not part of them.
#[test]
fn int_arguments_ignore_the_upper_half() {
    const UP: u64 = 0xdead_beef << 32;
    let mut mem = Mem::default();
    let mut f = frame(7, [0x1000, 1, UP | 1500, 0, 0, 0], &mut mem); // poll
    assert_eq!(pre(&mut f, &mut mem), Pre::Run { post: None });
    let mut ts = [0u8; 16];
    mem.get(f.a[2], &mut ts);
    assert_eq!(ts, ms_to_timespec(1500));
    let mut f = frame(37, [UP | 5, 0, 0, 0, 0, 0], &mut mem); // alarm
    let _ = pre(&mut f, &mut mem);
    mem.get(f.a[1] + 16, &mut ts);
    assert_eq!(u64_at(&ts, 0), 5);
    for (max, room) in [(UP | 3, 3), (4096, 512), (0, 0), (UP | 0xffff_ffff, 0)] {
        let mut f = frame(232, [4, 0x1000, max, 0, 0, 0], &mut mem); // epoll_wait
        let _ = pre(&mut f, &mut mem);
        assert_eq!(f.a[2], room, "{max:#x}");
    }
}

/// select: microseconds past a second are carried over, a negative half is
/// EINVAL and a pointer to nothing is EFAULT.
#[test]
fn select_timeouts() {
    for (sec, usec, want) in [(1i64, 250_000i64, Some((1, 250_000_000))), (0, 2_500_000, Some((2, 500_000_000))), (-1, 0, None), (0, -1, None)] {
        let mut mem = Mem::default();
        let tv = mem.alloc(16);
        mem.put(tv, &sec.to_le_bytes());
        mem.put(tv + 8, &usec.to_le_bytes());
        let mut f = frame(23, [0, 0, 0, 0, tv, 0], &mut mem);
        let got = pre(&mut f, &mut mem);
        let Some((s, n)) = want else {
            assert_eq!(got, Pre::Done(-22));
            continue;
        };
        assert_eq!(got, Pre::Run { post: None });
        let mut ts = [0u8; 16];
        mem.get(f.a[4], &mut ts);
        assert_eq!((u64_at(&ts, 0), u64_at(&ts, 8)), (s, n));
    }
    let mut mem = Mem::default();
    let mut f = frame(23, [0, 0, 0, 0, 0x7000_0000_0000, 0], &mut mem);
    assert_eq!(pre(&mut f, &mut mem), Pre::Done(-14));
}

#[test]
fn stat_family_targets_the_native_stat_handlers() {
    // stat(4)/lstat(6) take (path, buf) and become newfstatat with a
    // synthesised AT_FDCWD; newfstatat(262) in this kernel's table is the
    // four-argument fstatat form (dfd, path, buf, flags) and passes
    // through with its own dfd. All three must reach the kernel's
    // Newfstatat (79), which writes the 128-byte arm64 stat that
    // Post::Stat converts; Statx (291) instead reads its flags word where
    // the argument is a buffer pointer and fails with EFAULT.
    for (nr, want) in [
        (4u64, [AT_FDCWD, 0x1000, 0x2000, 0, 0, 0]),
        (6, [AT_FDCWD, 0x1000, 0x2000, AT_SYMLINK_NOFOLLOW, 0, 0]),
        (262, [0x3000, 0x1000, 0x2000, 0x4000, 0, 0]),
    ] {
        let a = if nr == 262 {
            [0x3000, 0x1000, 0x2000, 0x4000, 0, 0]
        } else {
            [0x1000, 0x2000, 0, 0, 0, 0]
        };
        let mut mem = Mem::default();
        let mut f = frame(nr, a, &mut mem);
        let Pre::Run { post: Some(Post::Stat { buf }) } = pre(&mut f, &mut mem) else {
            panic!("expected Run with Stat");
        };
        assert_eq!(f.nr, 79, "x86 {nr} must target arm64 newfstatat");
        assert_eq!(f.a, want);
        assert_eq!(buf, 0x2000, "the buffer pointer is the stat target");
    }
}

#[test]
fn semctl_ipc_stat_and_set_wire() {
    // IPC_STAT: the kernel writes the generic 88-byte semid64_ds into the
    // scratch; the post lays it out as the 104-byte x86_64 semid_ds.
    let mut mem = Mem::default();
    let buf = mem.alloc(4096);
    let mut f = frame(66, [7, 0, 2, buf, 0, 0], &mut mem); // semctl(7, 0, IPC_STAT, buf)
    let Pre::Run {
        post: Some(Post::Semctl { buf: b, cmd, scratch }),
    } = pre(&mut f, &mut mem)
    else {
        panic!("expected Run with Semctl");
    };
    assert_eq!(f.nr, 191); // arm64 semctl
    assert_eq!(&f.a[..3], &[7, 0, 2], "semid, semnum, cmd: the order both kernels take");
    assert_eq!(f.a[3], scratch + 0x0050);
    let mut wire = [0u8; 88];
    put32(&mut wire, 0, 0x1234); // key (i32)
    put32(&mut wire, 4, 1000); // uid
    put32(&mut wire, 8, 100); // gid
    put32(&mut wire, 20, 0o644); // mode
    put32(&mut wire, 24, 99); // seq
    put64(&mut wire, 48, 222); // sem_otime
    put64(&mut wire, 56, 111); // sem_ctime
    put64(&mut wire, 64, 5); // nsems
    mem.put(scratch + 0x0050, &wire);
    assert_eq!(post(Post::Semctl { buf: b, cmd, scratch }, 0, &mut mem), 0);
    assert_eq!(b, buf);
    let mut x = [0u8; 104];
    mem.get(buf, &mut x);
    assert_eq!(u32_at(&x, 0), 0x1234);
    assert_eq!(u32_at(&x, 4), 1000);
    assert_eq!(u32_at(&x, 8), 100);
    assert_eq!(u32_at(&x, 20), 0o644);
    assert_eq!(u32_at(&x, 24), 99);
    assert_eq!(u64_at(&x, 48), 222, "sem_otime");
    assert_eq!(u64_at(&x, 64), 111, "sem_ctime");
    assert_eq!(u16_at(&x, 80), 5, "sem_nsems");
    // IPC_SET: the x86_64 struct's ipc_perm is the kernel's 48-byte perm
    // wire (uid @ 4, gid @ 8, mode @ 20).
    let mut mem = Mem::default();
    let u = mem.alloc(4096);
    let mut s = [0u8; 104];
    put32(&mut s, 0, 0x1234); // key
    put32(&mut s, 4, 1000);
    put32(&mut s, 8, 100);
    put32(&mut s, 20, 0o640);
    mem.put(u, &s);
    let mut f = frame(66, [7, 3, 1, u, 0, 0], &mut mem); // semctl(7, 3, IPC_SET, buf)
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("expected Run without post");
    };
    assert_eq!(f.nr, 191);
    assert_eq!(&f.a[..3], &[7, 3, 1]);
    let mut w = [0u8; 48];
    mem.get(f.scratch + 0x0050, &mut w);
    assert_eq!(u32_at(&w, 4), 1000);
    assert_eq!(u32_at(&w, 8), 100);
    assert_eq!(u32_at(&w, 20), 0o640);
}

#[test]
fn fcntl_getfl_and_setfl() {
    let mut mem = Mem::default();
    let mut f = frame(72, [3, 3, 0, 0, 0, 0], &mut mem); // fcntl F_GETFL
    let Pre::Run { post: Some(Post::Getfl) } = pre(&mut f, &mut mem) else {
        panic!("expected Run with Getfl");
    };
    assert_eq!(f.nr, 25); // arm64 fcntl
    assert_eq!(f.a[1], 3);
    // The handler answers with arm64 flags; the post converts.
    let arm = O_DIRECTORY_ARM | O_NOFOLLOW_ARM | 0x800;
    let ret = post(Post::Getfl, arm as i64, &mut mem);
    assert_eq!(ret as u64, O_DIRECTORY | O_NOFOLLOW | 0x800);
    // F_SETFL: the flags convert before dispatch, no post-fixup.
    let mut f = frame(72, [4, 4, O_DIRECTORY, 0, 0, 0], &mut mem);
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("F_SETFL must have no post-fixup");
    };
    assert_eq!(f.nr, 25);
    assert_eq!(f.a[1], 4);
    assert_eq!(f.a[2], O_DIRECTORY_ARM);
}

#[test]
fn dup2_same_fd_asks_whether_the_descriptor_is_open() {
    let mut mem = Mem::default();
    let mut f = frame(33, [5, 5, 0, 0, 0, 0], &mut mem); // dup2
    assert_eq!(pre(&mut f, &mut mem), Pre::Run { post: Some(Post::Dup2Same { fd: 5 }) });
    assert_eq!(f.nr, 25, "fcntl");
    assert_eq!(&f.a[..2], &[5, 1], "F_GETFD");
    assert_eq!(post(Post::Dup2Same { fd: 5 }, 1, &mut mem), 5, "open (FD_CLOEXEC set): the answer is the descriptor");
    assert_eq!(post(Post::Dup2Same { fd: 5 }, -9, &mut mem), -9, "closed: EBADF stays");
}

/// Until 14 Dec these two went to a native helper that did not exist and
/// answered ENOSYS, so no x86_64 program could install a signal handler.
#[test]
fn rt_sigaction_runs_as_the_arm64_call_with_the_same_arguments() {
    let mut mem = Mem::default();
    let mut f = frame(13, [10, 0x7000, 0x7100, 8, 0, 0], &mut mem); // rt_sigaction
    assert_eq!(pre(&mut f, &mut mem), Pre::Run { post: None });
    assert_eq!(f.nr, 134);
    assert_eq!(f.a, [10, 0x7000, 0x7100, 8, 0, 0]);
}

#[test]
fn rt_sigreturn_runs_as_the_arm64_call() {
    let mut mem = Mem::default();
    let mut f = frame(15, [0, 0, 0, 0, 0, 0], &mut mem); // rt_sigreturn
    assert_eq!(pre(&mut f, &mut mem), Pre::Run { post: None });
    assert_eq!(f.nr, 139);
}

#[test]
fn arch_prctl_stays_native() {
    let mut mem = Mem::default();
    let mut f = frame(158, [0x1002, 0x7000, 0, 0, 0, 0], &mut mem);
    assert_eq!(pre(&mut f, &mut mem), Pre::Done(ADAPTER_NATIVE));
    assert_eq!(f.nr, 158);
}

#[test]
fn clone_argument_order() {
    let mut mem = Mem::default();
    let mut f = frame(56, [0x100, 0x1000, 0x2000, 0x3000, 0x4000, 0], &mut mem);
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("clone must run with no post-fixup");
    };
    assert_eq!(f.nr, 220); // arm64 clone
    // x86 (flags, stack, parent_tid, child_tid, tls) becomes
    // arm64 (flags, stack, parent_tid, tls, child_tid, 0).
    assert_eq!(f.a, [0x100, 0x1000, 0x2000, 0x4000, 0x3000, 0]);
}

#[test]
fn open_converts_directory_flag() {
    let mut mem = Mem::default();
    let path = mem.alloc(4096);
    let mut f = frame(2, [path, O_DIRECTORY, 0, 0, 0, 0], &mut mem); // open
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("open must run with no post-fixup");
    };
    assert_eq!(f.nr, 56); // arm64 openat
    assert_eq!(f.a[0], AT_FDCWD);
    assert_eq!(f.a[2], O_DIRECTORY_ARM, "O_DIRECTORY crosses the ABI");
}

#[test]
fn private_and_nosys_calls() {
    // Private numbers (1024+) pass through for the kernel's own use.
    let mut mem = Mem::default();
    let mut f = frame(1025, [1, 2, 3, 4, 5, 6], &mut mem);
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("private numbers must run as-is");
    };
    assert_eq!(f.nr, 1025);
    assert_eq!(f.a, [1, 2, 3, 4, 5, 6]);
    // No arm64 equivalent: the dispatcher answers -ENOSYS.
    let mut f = frame(136, [0; 6], &mut mem); // ustat
    assert_eq!(pre(&mut f, &mut mem), Pre::NoSys);
    // The modern errno table (kernel asm-generic == musl generic) gives
    // ENOSYS=38 / ENOTEMPTY=39 for BOTH x86_64 and arm64. The old x86
    // table's 39 would read as ENOTEMPTY to this userland.
    assert_eq!(ENOSYS, -38);
}

#[test]
fn scratch_layout_fits() {
    // Every region the pre-rewrite writes must stay inside the scratch and
    // may not overlap a neighbour: checked as an end-point ordering, not as
    // a list of constant assertions, so the test still means something if
    // the offsets move.
    let regions: [(u64, u64, &str); 6] = [
        (0x0000, 16, "TS"),
        (0x0010, 32, "TS_PAIR"),
        (0x0030, 32, "ITIM"),
        (0x0050, 72, "SEM"),
        (0x00A0, 8192, "EPOLL"),
        (0x20A0, 4096, "DIRENT"),
    ];
    assert_eq!(SCRATCH_SIZE, 16 * 1024);
    let mut prev_end: u64 = 0;
    for (base, size, name) in regions {
        let end = base + size;
        assert!(base >= prev_end, "{} overlaps its predecessor", name);
        assert!(end <= SCRATCH_SIZE, "{} spills past the scratch", name);
        prev_end = end;
    }
    // The alarm pair sits at 0x1F80..0x1FC0: inside the two pages each
    // thread's slot maps (task.rs: 2 * PAGE = 8 KiB) and clear of ITIM
    // (0x0030..0x0050) and the small regions. It shares the tail of the
    // epoll window only nominally: a thread stages one call at a time.
    assert!(0x1F80 >= 0x0098 && 0x1F80 + 64 <= 2 * 4096, "the alarm pair inside the mapped slot");
    assert!(0x1F80 >= 0x0030 + 32, "clear of the ITIM region it used to alias");
}

#[test]
fn openat2_is_not_there() {
    // It once answered EINVAL for the right structure size, and a program
    // falls back to openat only when it hears ENOSYS.
    let mut mem = Mem::default();
    let mut f = frame(437, [AT_FDCWD, 0x1000, 0x2000, 24, 0, 0], &mut mem);
    assert_eq!(pre(&mut f, &mut mem), Pre::NoSys);
}

// ---------------------------------------------------------------------------
// The x86_64-only legacy calls (disassembly of the 31 Stage 3 programs shows
// 181 reachable numbers; every one of these arms is exercised by at least one
// of them). The arm64 targets are the kernel's handler numbers from
// src/shell/app.rs's CALLS table.
// ---------------------------------------------------------------------------

#[test]
fn legacy_translation_arms() {
    let atfd = AT_FDCWD;
    let cases: [(u64, [u64; 6], u64, [u64; 6]); 24] = [
        // (nr, x86 args) -> (arm nr, arm args)
        (2, [0x1000, 0, 0, 0, 0, 0], 56, [atfd, 0x1000, 0, 0, 0, 0]), // open
        (85, [0x1000, 0o644, 0, 0, 0, 0], 56, [atfd, 0x1000, CREAT_FLAGS, 0o644, 0, 0]), // creat
        (21, [0x1000, 4, 0, 0, 0, 0], 48, [atfd, 0x1000, 4, 0, 0, 0]), // access
        (22, [0x2000, 0, 0, 0, 0, 0], 59, [0x2000, 0, 0, 0, 0, 0]), // pipe
        (34, [0; 6], 73, [0; 6]), // pause = ppoll(0, 0, NULL)
        (57, [0; 6], 220, [FORK_FLAGS, 0, 0, 0, 0, 0]), // fork
        (58, [0; 6], 220, [VFORK_FLAGS, 0, 0, 0, 0, 0]), // vfork
        (82, [0x1000, 0x2000, 0, 0, 0, 0], 38, [atfd, 0x1000, atfd, 0x2000, 0, 0]), // rename
        (83, [0x1000, 0o755, 0, 0, 0, 0], 34, [atfd, 0x1000, 0o755, 0, 0, 0]), // mkdir
        (84, [0x1000, 0, 0, 0, 0, 0], 35, [atfd, 0x1000, AT_REMOVEDIR, 0, 0, 0]), // rmdir
        (86, [0x1000, 0x2000, 0, 0, 0, 0], 37, [atfd, 0x1000, atfd, 0x2000, 0, 0]), // link
        (87, [0x1000, 0, 0, 0, 0, 0], 35, [atfd, 0x1000, 0, 0, 0, 0]), // unlink
        (88, [0x1000, 0x2000, 0, 0, 0, 0], 36, [0x1000, atfd, 0x2000, 0, 0, 0]), // symlink
        (89, [0x1000, 0x3000, 255, 0, 0, 0], 78, [atfd, 0x1000, 0x3000, 255, 0, 0]), // readlink
        (90, [0x1000, 0o640, 0, 0, 0, 0], 53, [atfd, 0x1000, 0o640, 0, 0, 0]), // chmod
        (92, [0x1000, 0, 1, 0, 0, 0], 54, [atfd, 0x1000, 0, 1, 0, 0]), // chown
        (94, [0x1000, 2, 3, 0, 0, 0], 54, [atfd, 0x1000, 2, 3, AT_SYMLINK_NOFOLLOW, 0]), // lchown
        (133, [0x1000, 0o600, 0x103, 0, 0, 0], 33, [atfd, 0x1000, 0o600, 0x103, 0, 0]), // mknod
        (111, [0x1234, 5, 6, 7, 8, 9], 155, [0; 6]), // getpgrp: no argument, whatever the registers hold
        (213, [8, 0, 0, 0, 0, 0], 20, [0; 6]), // epoll_create
        (253, [0; 6], 26, [0; 6]), // inotify_init
        (282, [5, 0x4000, 1, 0, 0, 0], 74, [5, 0x4000, 1, 0, 0, 0]), // signalfd
        (284, [7, 0, 0, 0, 0, 0], 19, [7, 0, 0, 0, 0, 0]), // eventfd
        (290, [7, 8, 0, 0, 0, 0], 19, [7, 8, 0, 0, 0, 0]), // eventfd2
    ];
    let mut mem = Mem::default();
    for (nr, a, want_nr, want_a) in cases {
        let mut f = frame(nr, a, &mut mem);
        let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
            panic!("{nr} must be a plain rewrite, no post-fixup");
        };
        assert_eq!(f.nr, want_nr, "{nr} -> wrong arm number");
        assert_eq!(f.a, want_a, "{nr} -> wrong arm args");
    }
}

#[test]
fn gettimeofday_fixup() {
    let mut mem = Mem::default();
    let tv = mem.alloc(4096);
    let tz = mem.alloc(16);
    let mut f = frame(96, [tv, tz, 0, 0, 0, 0], &mut mem);
    let Pre::Run { post: Some(Post::Gettimeofday { ts, tz: ptz }) } = pre(&mut f, &mut mem) else {
        panic!("gettimeofday must run clock_gettime with a post-fixup");
    };
    assert_eq!((ts, ptz), (tv, tz));
    assert_eq!(f.nr, 113, "the arm64 clock_gettime number");
    assert_eq!(f.a, [0, tv, 0, 0, 0, 0], "CLOCK_REALTIME, tv, tz dropped from the call");
    // The kernel wrote the arm64 timespec: 8-byte sec, 8-byte nsec.
    let nsec: u64 = 12_345_678;
    mem.put(tv, &5i64.to_le_bytes());
    mem.put(tv + 8, &nsec.to_le_bytes());
    assert_eq!(post(Post::Gettimeofday { ts: tv, tz }, 0, &mut mem), 0);
    // The x86_64 timeval: 8-byte sec, 32-bit usec at +8, zeroed pad.
    let mut out = [0u8; 16];
    mem.get(tv, &mut out);
    assert_eq!(u64_at(&out, 0), 5, "sec survives");
    assert_eq!(u32_at(&out, 8), nsec as u32 / 1000, "usec = nsec / 1000");
    assert_eq!(u32_at(&out, 12), 0, "pad zeroed");
    // A non-null tz is zero-filled (the kernel's timezone is {0, 0}).
    mem.put(tz, &[9u8; 8]);
    assert_eq!(post(Post::Gettimeofday { ts: tv, tz }, 0, &mut mem), 0);
    mem.get(tz, &mut out);
    assert_eq!(&out[0..8], &[0u8; 8], "tz zero-filled on success");
    // Only the zone.
    mem.put(tz, &[9u8; 8]);
    let mut f = frame(96, [0, tz, 0, 0, 0, 0], &mut mem);
    assert_eq!(pre(&mut f, &mut mem), Pre::Done(0));
    mem.get(tz, &mut out);
    assert_eq!(&out[0..8], &[0u8; 8]);
}

#[test]
fn gettimeofday_fixup_error_passes_through() {
    let mut mem = Mem::default();
    let tv = mem.alloc(4096);
    let tz = mem.alloc(8);
    mem.put(tv + 8, &9u64.to_le_bytes());
    mem.put(tz, &[9u8; 8]);
    assert_eq!(post(Post::Gettimeofday { ts: tv, tz }, -14, &mut mem), -14);
    // On an error the handler wrote nothing; both buffers stay untouched.
    let mut out = [0u8; 8];
    mem.get(tv + 8, &mut out);
    assert_eq!(u64_at(&out, 0), 9);
    mem.get(tz, &mut out);
    assert_eq!(&out, &[9u8; 8]);
}

/// semctl(id, 0, SETVAL, 0) is the call musl makes for semctl(id, 0,
/// SETVAL, arg). Until 14 Dec the adapter took semnum (0) for the command
/// and ran an IPC_STAT into address 0: EFAULT for every semaphore test.
#[test]
fn semctl_value_commands_pass_through_in_order() {
    let mut mem = Mem::default();
    for (num, cmd, arg) in [(0u64, 16u64, 5u64), (1, 12, 0), (0, 0, 0), (0, 13, 0x7000), (0, 17, 0x7000), (0, 3, 0x7000), (0, 19, 0x7000)] {
        let mut f = frame(66, [9, num, cmd, arg, 0, 0], &mut mem);
        assert_eq!(pre(&mut f, &mut mem), Pre::Run { post: None }, "cmd {cmd}");
        assert_eq!(f.nr, 191);
        assert_eq!(f.a, [9, num, cmd, arg, 0, 0], "cmd {cmd}");
    }
}

/// IPC_RMID answers 0 and must not be reshaped as a stat.
#[test]
fn semctl_rmid_has_no_stat_fixup() {
    let mut mem = Mem::default();
    assert_eq!(post(Post::Semctl { buf: 0, cmd: 0, scratch: 0 }, 0, &mut mem), 0);
}

/// epoll_ctl hands the kernel a 16-byte arm64 event for ADD (1) and MOD
/// (3), unpacked from the program's 12-byte one; DEL (2) passes the
/// pointer through untouched, since the kernel ignores it. MOD once went
/// through unconverted and the kernel read the data four bytes late.
#[test]
fn epoll_ctl_unpacks_the_event_for_add_and_mod() {
    for op in [1u64, 3] {
        let mut mem = Mem::default();
        let event = mem.alloc(4096);
        let mut x = [0u8; 12];
        put32(&mut x, 0, 0x4000_0001); // EPOLLIN | EPOLLONESHOT
        put64(&mut x, 4, 44); // data
        mem.put(event, &x);
        let mut f = frame(233, [5, op, 7, event, 0, 0], &mut mem);
        let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
            panic!("epoll_ctl op {op} must run with no fixup");
        };
        assert_eq!(f.nr, 21, "arm64 epoll_ctl");
        assert_eq!(&f.a[..3], &[5, op, 7]);
        assert_ne!(f.a[3], event, "op {op} must read the converted copy");
        let mut arm = [0u8; 16];
        mem.get(f.a[3], &mut arm);
        assert_eq!(u32_at(&arm, 0), 0x4000_0001, "op {op} events");
        assert_eq!(u64_at(&arm, 8), 44, "op {op} data at the arm64 offset");
    }
    let mut mem = Mem::default();
    let mut f = frame(233, [5, 2, 7, 0, 0, 0], &mut mem);
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("epoll_ctl DEL must run");
    };
    assert_eq!(f.a[..4], [5, 2, 7, 0], "DEL passes its arguments through");
}
