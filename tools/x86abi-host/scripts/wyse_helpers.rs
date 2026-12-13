// --- Part 2: pure conversion helpers (byte arrays in, byte arrays out) ---
//
// Every helper is a const fn on fixed-size byte arrays: no_std, no alloc.
// LE byte order throughout. A None result means the caller must return
// -EINVAL (or, for dirent, 0 records).

/// Sizes of the structures that differ between the arches.
pub const X86_STAT_SIZE: usize = 144;
pub const ARM_STAT_SIZE: usize = 128;
pub const X86_EPOLL_EVENT_SIZE: usize = 12;
pub const ARM_EPOLL_EVENT_SIZE: usize = 16;
pub const X86_DIRENT_BASE: usize = 19; // ino(8) off(8) reclen(2) name(1)
pub const X86_DIRENT_ALIGN: usize = 4;
pub const ARM_DIRENT64_BASE: usize = 20; // ino(8) off(8) reclen(2) type(1) name(1)
pub const X86_SEMID_DS_SIZE: usize = 96;
pub const ARM_SEMID_DS_SIZE: usize = 72;
pub const TIMEVAL_SIZE: usize = 16;
pub const TIMESPEC_SIZE: usize = 16;
pub const UTIMBUF_SIZE: usize = 32;
pub const X86_RT_SIGFRAME_SIZE: usize = 792; // rt_sigcontext + 512B FP + retcode + mask

/// Little-endian readers and writers as const fns over byte arrays.
const fn le_u64<const S: usize>(b: &[u8; S], off: usize) -> u64 {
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

const fn le_u32<const S: usize>(b: &[u8; S], off: usize) -> u64 {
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

const fn le_i64<const S: usize>(b: &[u8; S], off: usize) -> i64 {
    le_u64(b, off) as i64
}

const fn put_le_u64<const D: usize>(dst: &mut [u8; D], off: usize, v: u64) {
    let mut i = 0usize;
    while i < 8 {
        dst[off + i] = (v >> (8 * i)) as u8;
        i += 1;
    }
}

const fn put_le_i64<const D: usize>(dst: &mut [u8; D], off: usize, v: i64) {
    put_le_u64(dst, off, v as u64);
}


const fn copy_bytes<const D: usize, const S: usize>(dst: &mut [u8; D], doff: usize, src: &[u8; S], soff: usize, n: usize) {
    let mut i = 0usize;
    while i < n {
        dst[doff + i] = src[soff + i];
        i += 1;
    }
}

/// arm64 struct stat (128 bytes: mode before nlink, 32-bit uid/gid/rdev/
/// blksize) to x86_64 struct stat (144 bytes: nlink before mode, 64-bit
/// uid/gid, three reserved longs).
pub const fn stat_arm_to_x86(src: &[u8; ARM_STAT_SIZE]) -> [u8; X86_STAT_SIZE] {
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
pub const fn stat_x86_to_arm(src: &[u8; X86_STAT_SIZE]) -> [u8; ARM_STAT_SIZE] {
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
pub const fn epoll_event_x86_to_arm(src: &[u8; X86_EPOLL_EVENT_SIZE]) -> [u8; ARM_EPOLL_EVENT_SIZE] {
    let mut d = [0u8; ARM_EPOLL_EVENT_SIZE];
    put_le_u64(&mut d, 0, le_u64(src, 0) & 0xffff_ffff);
    copy_bytes(&mut d, 8, src, 4, 8);
    d
}

/// 16-byte arm64 epoll_event to packed 12-byte x86_64 (for the event
/// arrays the native epoll_wait/pwait writes back).
pub const fn epoll_event_arm_to_x86(src: &[u8; ARM_EPOLL_EVENT_SIZE]) -> [u8; X86_EPOLL_EVENT_SIZE] {
    let mut d = [0u8; X86_EPOLL_EVENT_SIZE];
    put_le_u64(&mut d, 0, le_u64(src, 0) & 0xffff_ffff);
    copy_bytes(&mut d, 4, src, 8, 8);
    d
}

/// One arm64 dirent64 record (64-bit ino/off, u16 reclen, d_type) to the
/// x86_64 linux_dirent layout the user space expects (64-bit ino/off, u16
/// reclen, name, d_type in the last byte of the record). Returns the
/// number of bytes written to dst, or 0 if the record does not fit.
pub const fn dirent64_to_linux_dirent(src: &[u8], dst: &mut [u8]) -> usize {
    if src.len() < 20 {
        return 0;
    }
    let reclen = src[16] as usize | ((src[17] as usize) << 8);
    if reclen < 20 || reclen > src.len() {
        return 0;
    }
    let namlen = reclen - 19;
    let mut out = X86_DIRENT_BASE + namlen + (X86_DIRENT_ALIGN - 1);
    out = (out / X86_DIRENT_ALIGN) * X86_DIRENT_ALIGN;
    if out > dst.len() {
        return 0;
    }
    let mut i = 0usize;
    while i < 16 {
        dst[i] = src[i]; // d_ino, d_off
        i += 1;
    }
    i = 0;
    while i < namlen {
        dst[19 + i] = src[19 + i]; // name
        i += 1;
    }
    dst[16] = out as u8;
    dst[17] = (out >> 8) as u8;
    dst[19 + namlen] = src[18]; // d_type is the last byte of the record
    out
}

/// arm64 semid_ds (72 bytes: perm, otime, ctime, nsems) to the x86_64
/// kernel semid_ds (96 bytes: perm, otime, __unused1, ctime, __unused2,
/// nsems). For IPC_STAT results.
pub const fn semid_ds_arm_to_x86(src: &[u8; ARM_SEMID_DS_SIZE]) -> [u8; X86_SEMID_DS_SIZE] {
    let mut d = [0u8; X86_SEMID_DS_SIZE];
    copy_bytes(&mut d, 0, src, 0, 32); // sem_perm
    copy_bytes(&mut d, 32, src, 32, 8); // sem_otime
    // d[40..48] is __unused1 (zero)
    copy_bytes(&mut d, 48, src, 40, 8); // sem_ctime
    // d[56..64] is __unused2 (zero)
    copy_bytes(&mut d, 64, src, 48, 2); // nsems
    d
}

/// x86_64 semid_ds to arm64, for IPC_SET input.
pub const fn semid_ds_x86_to_arm(src: &[u8; X86_SEMID_DS_SIZE]) -> [u8; ARM_SEMID_DS_SIZE] {
    let mut d = [0u8; ARM_SEMID_DS_SIZE];
    copy_bytes(&mut d, 0, src, 0, 32);
    copy_bytes(&mut d, 32, src, 32, 8);
    copy_bytes(&mut d, 40, src, 48, 8); // ctime skips __unused1
    copy_bytes(&mut d, 48, src, 64, 2); // nsems
    d
}

/// Extract one timeval (16 bytes at off) from a utimbuf as a fresh array.
const fn utimbuf_tv(src: &[u8; UTIMBUF_SIZE], off: usize) -> [u8; TIMEVAL_SIZE] {
    let mut d = [0u8; TIMEVAL_SIZE];
    copy_bytes(&mut d, 0, src, off, TIMEVAL_SIZE);
    d
}

/// A user timeval (two i64s: sec, usec) to a timespec (sec, nsec).
/// None if usec is outside [0, 999999].
pub const fn timeval_to_timespec(src: &[u8; TIMEVAL_SIZE]) -> Option<[u8; TIMESPEC_SIZE]> {
    let sec = le_i64(src, 0);
    let usec = le_i64(src, 8);
    if usec < 0 || usec >= 1_000_000 {
        return None;
    }
    let mut d = [0u8; TIMESPEC_SIZE];
    put_le_i64(&mut d, 0, sec);
    put_le_i64(&mut d, 8, usec * 1000);
    Some(d)
}

/// A user utimbuf (atime sec/usec, mtime sec/usec) to two timespecs in
/// one 32-byte array. None if either usec is outside [0, 999999].
pub const fn utimbuf_to_timespecs(src: &[u8; UTIMBUF_SIZE]) -> Option<[u8; 32]> {
    match timeval_to_timespec(&utimbuf_tv(src, 0)) {
        Some(a) => match timeval_to_timespec(&utimbuf_tv(src, 16)) {
            Some(b) => {
                let mut d = [0u8; 32];
                copy_bytes(&mut d, 0, &a, 0, 16);
                copy_bytes(&mut d, 16, &b, 0, 16);
                Some(d)
            }
            None => None,
        },
        None => None,
    }
}

/// Milliseconds (as poll/select pass them) to a timespec. Negative ms is
/// the infinite-wait marker: callers pass it to ppoll/pselect as NULL
/// instead of converting.
pub const fn ms_to_timespec(ms: i64) -> [u8; TIMESPEC_SIZE] {
    let mut d = [0u8; TIMESPEC_SIZE];
    put_le_i64(&mut d, 0, ms / 1000);
    put_le_i64(&mut d, 8, (ms % 1000) * 1_000_000);
    d
}
