// Every helper is a pure fn on fixed-size byte arrays: no_std, no alloc.
// Plain fns rather than const fns: the dynamic indexing below is not
// const-evaluable on the older toolchains the kernel builds on, and
// nothing ever calls these in a const context.
// LE byte order throughout. A None result means the caller must return
// -EINVAL (or, for dirent, 0 records).

/// Sizes of the structures that differ between the arches.
pub const X86_STAT_SIZE: usize = 144;
pub const ARM_STAT_SIZE: usize = 128;
pub const X86_EPOLL_EVENT_SIZE: usize = 12;
pub const ARM_EPOLL_EVENT_SIZE: usize = 16;
pub const X86_DIRENT_BASE: usize = 18; // ino(8) off(8) reclen(2) name(1)
pub const X86_DIRENT_ALIGN: usize = 8;
pub const ARM_DIRENT64_BASE: usize = 20; // ino(8) off(8) reclen(2) type(1) name(1)
pub const X86_SEMID_DS_SIZE: usize = 96;
/// The kernel's semctl(2) IPC_STAT result blob (its own wire format, not
/// the userspace struct of either arch): perm 48 bytes (key i32 @ 0, uid
/// u32 @ 4, gid u32 @ 8, zero, zero, mode u32 @ 20, seq u32 @ 24, zero to
/// 48), sem_ctime u64 @ 48, sem_otime u64 @ 56, sem_nsems u64 @ 64, zero
/// to 88.
pub const SEMCTL_STAT_WIRE: usize = 88;
/// The 48-byte perm the kernel's semctl(2) IPC_SET reads: uid u32 @ 4,
/// gid u32 @ 8, mode u32 @ 20 (it &0o777s the mode).
pub const SEMCTL_SET_WIRE: usize = 48;
/// UTIME_OMIT, the nsec marker that leaves a timestamp untouched.
pub const UTIME_OMIT: i64 = 0x3fff_fffe;
/// UTIME_NOW, the nsec marker that sets a timestamp to the current time.
pub const UTIME_NOW: i64 = 0x3fff_ffff;
pub const TIMEVAL_SIZE: usize = 16;
pub const TIMESPEC_SIZE: usize = 16;
/// The x86_64 utimbuf(8): tv_sec i64 @ 0, tv_usec i32 @ 8, pad to 16.
pub const X86_UTIMBUF_SIZE: usize = 16;
pub const X86_RT_SIGFRAME_SIZE: usize = 792; // rt_sigcontext + 512B FP + retcode + mask

/// Little-endian readers and writers over byte arrays.
fn le_u64<const S: usize>(b: &[u8; S], off: usize) -> u64 {
    let mut v = b[off + 7] as u64;
    let mut i = 6usize;
    loop {
        v = (v << 8) | b[off + i] as u64;
        if i == 0 {
            break;
        }
        i -= 1;
    }
    v
}

fn le_u32<const S: usize>(b: &[u8; S], off: usize) -> u64 {
    let mut v = b[off + 3] as u64;
    let mut i = 2usize;
    loop {
        v = (v << 8) | b[off + i] as u64;
        if i == 0 {
            break;
        }
        i -= 1;
    }
    v
}

fn le_i64<const S: usize>(b: &[u8; S], off: usize) -> i64 {
    le_u64(b, off) as i64
}

fn put_le_u64<const D: usize>(dst: &mut [u8; D], off: usize, v: u64) {
    let mut i = 0usize;
    while i < 8 {
        dst[off + i] = (v >> (8 * i)) as u8;
        i += 1;
    }
}

fn put_le_i64<const D: usize>(dst: &mut [u8; D], off: usize, v: i64) {
    put_le_u64(dst, off, v as u64);
}

fn put_le_u32<const D: usize>(dst: &mut [u8; D], off: usize, v: u32) {
    let mut i = 0usize;
    while i < 4 {
        dst[off + i] = (v >> (8 * i)) as u8;
        i += 1;
    }
}


fn copy_bytes<const D: usize, const S: usize>(dst: &mut [u8; D], doff: usize, src: &[u8; S], soff: usize, n: usize) {
    let mut i = 0usize;
    while i < n {
        dst[doff + i] = src[soff + i];
        i += 1;
    }
}

/// arm64 struct stat (128 bytes: mode before nlink, 32-bit uid/gid/rdev/
/// blksize) to x86_64 struct stat (144 bytes: nlink before mode, 64-bit
/// uid/gid, three reserved longs).
pub fn stat_arm_to_x86(src: &[u8; ARM_STAT_SIZE]) -> [u8; X86_STAT_SIZE] {
    let mut d = [0u8; X86_STAT_SIZE];
    copy_bytes(&mut d, 0, src, 0, 8); // st_dev
    copy_bytes(&mut d, 8, src, 8, 8); // st_ino
    put_le_u64(&mut d, 16, le_u32(src, 20)); // st_nlink (32-bit on arm)
    put_le_u64(&mut d, 24, le_u32(src, 16)); // st_mode
    put_le_u64(&mut d, 28, le_u32(src, 24)); // st_uid
    put_le_u64(&mut d, 32, le_u32(src, 28)); // st_gid
    // d[36..40] is __pad0 (zero)
    put_le_u64(&mut d, 40, le_u32(src, 32)); // st_rdev (32-bit on arm)
    put_le_i64(&mut d, 48, le_i64(src, 48)); // st_size
    put_le_u64(&mut d, 56, le_u32(src, 56)); // st_blksize (32-bit on arm)
    put_le_u64(&mut d, 64, le_u64(src, 64)); // st_blocks (after __pad2)
    // the three timespecs sit at the same offset on both arches
    copy_bytes(&mut d, 72, src, 72, 48);
    d
}

/// x86_64 struct stat to arm64 (inverse of stat_arm_to_x86).
pub fn stat_x86_to_arm(src: &[u8; X86_STAT_SIZE]) -> [u8; ARM_STAT_SIZE] {
    let mut d = [0u8; ARM_STAT_SIZE];
    copy_bytes(&mut d, 0, src, 0, 8); // st_dev
    copy_bytes(&mut d, 8, src, 8, 8); // st_ino
    put_le_u64(&mut d, 16, le_u64(src, 24) & 0xffff_ffff); // st_mode
    put_le_u64(&mut d, 20, le_u64(src, 16) & 0xffff_ffff); // st_nlink
    put_le_u64(&mut d, 24, le_u64(src, 28) & 0xffff_ffff); // st_uid
    put_le_u64(&mut d, 28, le_u64(src, 32) & 0xffff_ffff); // st_gid
    put_le_u64(&mut d, 32, le_u64(src, 40) & 0xffff_ffff); // st_rdev (32-bit on arm)
    // d[40..48] is __pad (zero)
    put_le_i64(&mut d, 48, le_i64(src, 48)); // st_size
    put_le_u64(&mut d, 56, le_u64(src, 56) & 0xffff_ffff); // st_blksize
    // d[60..64] is __pad2 (zero)
    put_le_u64(&mut d, 64, le_u64(src, 64)); // st_blocks
    copy_bytes(&mut d, 72, src, 72, 48); // atim/mtim/ctim (same offset)
    d
}

/// Packed 12-byte x86_64 epoll_event to 16-byte arm64 (event is 32-bit on
/// x86_64, 64-bit on arm64; data is a 64-bit union on both).
pub fn epoll_event_x86_to_arm(src: &[u8; X86_EPOLL_EVENT_SIZE]) -> [u8; ARM_EPOLL_EVENT_SIZE] {
    let mut d = [0u8; ARM_EPOLL_EVENT_SIZE];
    put_le_u64(&mut d, 0, le_u64(src, 0) & 0xffff_ffff);
    copy_bytes(&mut d, 8, src, 4, 8);
    d
}

/// 16-byte arm64 epoll_event to packed 12-byte x86_64 (for the event
/// arrays the native epoll_wait/pwait writes back).
pub fn epoll_event_arm_to_x86(src: &[u8; ARM_EPOLL_EVENT_SIZE]) -> [u8; X86_EPOLL_EVENT_SIZE] {
    let mut d = [0u8; X86_EPOLL_EVENT_SIZE];
    put_le_u64(&mut d, 0, le_u64(src, 0) & 0xffff_ffff);
    copy_bytes(&mut d, 4, src, 8, 8);
    d
}

/// One arm64 dirent64 record to the x86_64 `linux_dirent` wire layout that
/// the raw `getdents` call hands to user space (getdents(2)): 64-bit
/// `d_ino` @ 0, 64-bit `d_off` @ 8, u16 `d_reclen` @ 16, `d_name` @ 18
/// NUL-terminated, zero padding, and `d_type` in the LAST byte of the
/// record (offset `d_reclen - 1`). `d_reclen = round_up(18 + strlen + 2,
/// 8)`; note the source's `d_type` sits at 18 and its name at 19, so the
/// copy is a shift, not a block move. Returns the number of bytes written
/// to dst, or 0 if the record does not fit.
pub fn dirent64_to_linux_dirent(src: &[u8], dst: &mut [u8]) -> usize {
    if src.len() < ARM_DIRENT64_BASE {
        return 0;
    }
    let reclen = src[16] as usize | ((src[17] as usize) << 8);
    if reclen < ARM_DIRENT64_BASE || reclen > src.len() {
        return 0;
    }
    // strlen of the source name, bounded by the source record (its name
    // region is the bytes after the NUL the kernel wrote at 19 + strlen).
    let mut len = 0;
    while len < reclen - (X86_DIRENT_BASE + 1) && src[X86_DIRENT_BASE + 1 + len] != 0 {
        len += 1;
    }
    // name(18..) + NUL + d_type at the end, padded out to an 8-multiple.
    let out = (X86_DIRENT_BASE + len + 2 + (X86_DIRENT_ALIGN - 1)) & !(X86_DIRENT_ALIGN - 1);
    if out > dst.len() {
        return 0;
    }
    let mut i = 0usize;
    while i < 16 {
        dst[i] = src[i]; // d_ino, d_off
        i += 1;
    }
    dst[16] = out as u8;
    dst[17] = (out >> 8) as u8;
    i = 0;
    while i < len {
        dst[X86_DIRENT_BASE + i] = src[X86_DIRENT_BASE + 1 + i]; // name at 18
        i += 1;
    }
    i = X86_DIRENT_BASE + len;
    while i < out {
        dst[i] = 0; // NUL, then zero padding
        i += 1;
    }
    dst[out - 1] = src[ARM_DIRENT64_BASE - 2]; // d_type is the last byte
    out
}

/// The kernel's 88-byte IPC_STAT wire blob to the x86_64 userspace
/// semid_ds (96 bytes). The userspace ipc_perm is: key i64 @ 0, uid u32
/// @ 8, gid u32 @ 12, mode u16 @ 16, pad @ 18, seq u32 @ 20, pad to 48;
/// then sem_otime u64 @ 48, sem_ctime u64 @ 56, three reserved pointers
/// (zero here), sem_nsems u16 @ 88.
pub fn semctl_stat_wire_to_x86(src: &[u8; SEMCTL_STAT_WIRE]) -> [u8; X86_SEMID_DS_SIZE] {
    let mut d = [0u8; X86_SEMID_DS_SIZE];
    // ipc_perm: the kernel's i32 key zero-extends into the userspace i64.
    copy_bytes(&mut d, 0, src, 0, 4);
    put_le_u32(&mut d, 8, le_u32(src, 4) as u32); // uid
    put_le_u32(&mut d, 12, le_u32(src, 8) as u32); // gid
    put_le_u32(&mut d, 16, (le_u32(src, 20) & 0o777) as u32); // mode u16
    put_le_u32(&mut d, 20, le_u32(src, 24) as u32); // seq
    // The kernel's times[0] is the creation time and times[1] the last
    // operation time.
    copy_bytes(&mut d, 56, src, 48, 8); // sem_ctime
    copy_bytes(&mut d, 48, src, 56, 8); // sem_otime
    // The kernel keeps nsems as a u64; the userspace field is a u16.
    d[88] = src[64];
    d[89] = src[65];
    d
}

/// The x86_64 userspace semid_ds (96 bytes) to the kernel's 48-byte perm
/// wire for IPC_SET; the kernel reads uid @ 4, gid @ 8 and mode @ 20.
pub fn semctl_set_wire_from_x86(src: &[u8; X86_SEMID_DS_SIZE]) -> [u8; SEMCTL_SET_WIRE] {
    let mut d = [0u8; SEMCTL_SET_WIRE];
    copy_bytes(&mut d, 0, src, 0, 4); // low 32 bits of the key
    copy_bytes(&mut d, 4, src, 8, 4); // uid
    copy_bytes(&mut d, 8, src, 12, 4); // gid
    copy_bytes(&mut d, 20, src, 16, 2); // mode u16 zero-extends to u32
    d
}

/// A user timeval (sec i64, usec u32, 4 bytes of padding) to a timespec
/// (sec, nsec). The padding is ignored, so a caller's uninitialised pad
/// cannot make the conversion fail; None if usec is outside
/// [0, 999999]. Used by the pselect/ppoll duration conversions.
pub fn timeval_to_timespec(src: &[u8; TIMEVAL_SIZE]) -> Option<[u8; TIMESPEC_SIZE]> {
    let sec = le_i64(src, 0);
    let usec = le_u32(src, 8);
    if usec >= 1_000_000 {
        return None;
    }
    let mut d = [0u8; TIMESPEC_SIZE];
    put_le_i64(&mut d, 0, sec);
    put_le_u64(&mut d, 8, usec * 1000);
    Some(d)
}

/// The x86_64 utimbuf (16 bytes: tv_sec i64 @ 0, tv_usec i32 @ 8, pad)
/// to the kernel's 32-byte timespec pair for utimensat. Only the mtime
/// half matters to this kernel (it keeps no access times), so the atime
/// half is carried as {0, 0}. The old utime(2) sentinels apply to the
/// single (sec, usec) pair: (-1, -1) sets the time to now (UTIME_NOW in
/// the nsec slot), (-1, u) zeroes the seconds and keeps u, and (s, -1)
/// zeroes the subsecond part; otherwise nsec is usec * 1000 and a zero
/// usec is an explicit zero, not an omit. None if usec is outside
/// [-1, 999999].
pub fn utimbuf_to_utimensat(src: &[u8; X86_UTIMBUF_SIZE]) -> Option<[u8; 32]> {
    let sec = le_i64(src, 0);
    // Sign-extend the 32-bit usec: a plain `as i64` on the u32 would turn
    // the -1 sentinel (0xFFFF_FFFF) into 4294967295.
    let usec = le_u32(src, 8) as i32 as i64;
    let (ms, ns) = if sec == -1 && usec == -1 {
        (0, UTIME_NOW)
    } else if sec == -1 {
        if usec < 0 || usec >= 1_000_000 {
            return None;
        }
        (0, usec * 1000)
    } else if usec == -1 {
        (sec, 0)
    } else {
        if usec < 0 || usec >= 1_000_000 {
            return None;
        }
        (sec, usec * 1000)
    };
    let mut d = [0u8; 32];
    put_le_i64(&mut d, 16, ms);
    put_le_i64(&mut d, 24, ns);
    Some(d)
}

/// The two user timevals utimes(2)/futimesat(2) pass (16 bytes each:
/// sec i64, usec i32, pad) to the kernel's 32-byte timespec pair.
/// Per field, sec == -1 is "set to now" (UTIME_NOW in the nsec slot, the
/// seconds half zeroed) and usec == -1 is "set the subsecond part to
/// zero"; otherwise nsec is usec * 1000. The atime half is carried but
/// this kernel's utimensat never reads it. None if a usec is outside
/// [-1, 999999].
pub fn timeval_pair_to_utimensat(src: &[u8; 32]) -> Option<[u8; 32]> {
    let a_sec = le_i64(src, 0);
    // Sign-extend each 32-bit usec (a plain `as i64` on the u32 would
    // turn the -1 sentinel into 4294967295).
    let a_usec = le_u32(src, 8) as i32 as i64;
    let m_sec = le_i64(src, 16);
    let m_usec = le_u32(src, 24) as i32 as i64;
    let (a_out, m_out) = {
        let fa = if a_sec == -1 {
            (0, UTIME_NOW)
        } else if a_usec == -1 {
            (a_sec, 0)
        } else {
            if a_usec < 0 || a_usec >= 1_000_000 {
                return None;
            }
            (a_sec, a_usec * 1000)
        };
        let fm = if m_sec == -1 {
            (0, UTIME_NOW)
        } else if m_usec == -1 {
            (m_sec, 0)
        } else {
            if m_usec < 0 || m_usec >= 1_000_000 {
                return None;
            }
            (m_sec, m_usec * 1000)
        };
        (fa, fm)
    };
    let mut d = [0u8; 32];
    put_le_i64(&mut d, 0, a_out.0);
    put_le_i64(&mut d, 8, a_out.1);
    put_le_i64(&mut d, 16, m_out.0);
    put_le_i64(&mut d, 24, m_out.1);
    Some(d)
}

/// Milliseconds (as poll/select pass them) to a timespec. Negative ms is
/// the infinite-wait marker: callers pass it to ppoll/pselect as NULL
/// instead of converting.
pub fn ms_to_timespec(ms: i64) -> [u8; TIMESPEC_SIZE] {
    let mut d = [0u8; TIMESPEC_SIZE];
    put_le_i64(&mut d, 0, ms / 1000);
    put_le_i64(&mut d, 8, (ms % 1000) * 1_000_000);
    d
}
