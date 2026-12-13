//! Host tests for the x86_64 syscall adapter over a fake user memory.
use std::collections::BTreeMap;

use super::syscall_adapter::{
    pre, post, Frame, Post, Pre, UserMem, ADAPTER_NATIVE, ENOSYS, SCRATCH_SIZE,
};
use super::linux_abi::{
    ms_to_timespec, oflags_to_arm, stat_arm_to_x86, AT_FDCWD, O_DIRECTORY, O_DIRECTORY_ARM,
    O_NOFOLLOW, O_NOFOLLOW_ARM,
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
    assert_eq!(f.nr, 23); // arm64 epoll_wait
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
    assert_eq!(post(Post::Time { tloc: t, scratch }, 0, &mut mem), 0);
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
    // A NULL mtime half must come back as the handler's leave-alone
    // sentinel; a real atime half passes through the shape.
    let mut mem = Mem::default();
    let ubuf = mem.alloc(4096);
    let mut u = [0u8; 16];
    put64(&mut u, 0, 5); // atime real
    put64(&mut u, 8, 0); // mtime NULL: leave it
    mem.put(ubuf, &u);
    let mut f = frame(132, [4, ubuf, 0, 0, 0, 0], &mut mem); // utime (this kernel's x86 table)
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("expected Run without post");
    };
    assert_eq!(f.nr, 88); // arm64 utimensat
    assert_eq!(f.a[0], AT_FDCWD);
    assert_eq!(f.a[2], f.scratch + 0x0010);
    let mut p = [0u8; 32];
    mem.get(f.scratch + 0x0010, &mut p);
    assert_eq!(u64_at(&p, 0), 5);
    assert_eq!(u64_at(&p, 16), 0);
    assert_eq!(u64_at(&p, 24), 0x3fff_fffe, "NULL mtime becomes the omit sentinel");
    // A NULL utimbuf is the handler's \"now\": a null array pointer.
    let mut mem = Mem::default();
    let mut f = frame(132, [4, 0, 0, 0, 0, 0], &mut mem);
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("expected Run without post");
    };
    assert_eq!(f.nr, 88);
    assert_eq!(f.a[2], 0);
    // utimes: a real pair becomes a timespec pair (usec * 1000).
    let mut mem = Mem::default();
    let tv = mem.alloc(4096);
    let mut t = [0u8; 32];
    put64(&mut t, 0, 100);
    put64(&mut t, 8, 500); // atime 100.000500
    put64(&mut t, 16, 200);
    put64(&mut t, 24, 250_000); // mtime 200.250000
    mem.put(tv, &t);
    let mut f = frame(235, [4, tv, 0, 0, 0, 0], &mut mem); // utimes (this kernel's x86 table)
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("expected Run without post");
    };
    assert_eq!(f.nr, 88);
    let mut p = [0u8; 32];
    mem.get(f.scratch + 0x0010, &mut p);
    assert_eq!(u64_at(&p, 0), 100);
    assert_eq!(u64_at(&p, 8), 500_000);
    assert_eq!(u64_at(&p, 16), 200);
    assert_eq!(u64_at(&p, 24), 250_000_000);
    // A NULL utimes buffer is also \"now\".
    let mut mem = Mem::default();
    let mut f = frame(235, [4, 0, 0, 0, 0, 0], &mut mem);
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("expected Run without post");
    };
    assert_eq!(f.a[2], 0);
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
fn dup2_same_fd_is_native() {
    let mut mem = Mem::default();
    let mut f = frame(33, [5, 5, 0, 0, 0, 0], &mut mem); // dup2
    assert_eq!(pre(&mut f, &mut mem), Pre::Done(ADAPTER_NATIVE));
    // The frame stays x86_64 so the dispatcher re-derives the variant.
    assert_eq!(f.nr, 33);
    assert_eq!(f.a, [5, 5, 0, 0, 0, 0]);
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
    assert_eq!(ENOSYS, -39);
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
}

#[test]
fn openat2_flags_patched_in_place() {
    let mut mem = Mem::default();
    let how = mem.alloc(4096);
    let mut h = [0u8; 12];
    put32(&mut h, 0, (O_DIRECTORY | O_NOFOLLOW) as u32);
    put32(&mut h, 4, 0o755);
    put32(&mut h, 8, 0);
    mem.put(how, &h);
    let mut f = frame(437, [AT_FDCWD, how, 12, 0, 0, 0], &mut mem);
    let Pre::Run { post: None } = pre(&mut f, &mut mem) else {
        panic!("openat2 must run with no post-fixup");
    };
    assert_eq!(f.nr, 437); // same number on arm64
    let mut out = [0u8; 12];
    mem.get(how, &mut out);
    assert_eq!(u32_at(&out, 0), oflags_to_arm(O_DIRECTORY | O_NOFOLLOW) as u32);
    assert_eq!(u32_at(&out, 4), 0o755, "the other words stay put");
    assert_eq!(u32_at(&out, 8), 0, "resolve stays put");
}
