pub const BLOCK: usize = 64;
pub const LANES: usize = 4;
pub const WIDE: usize = BLOCK * LANES;

const SIGMA: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

#[cfg(target_arch = "aarch64")]
use core::arch::aarch64::*;

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn rot(v: uint32x4_t, r: i32) -> uint32x4_t {
    unsafe {
        match r {
            16 => vreinterpretq_u32_u16(vrev32q_u16(vreinterpretq_u16_u32(v))),
            12 => vsriq_n_u32::<20>(vshlq_n_u32::<12>(v), v),
            8 => vsriq_n_u32::<24>(vshlq_n_u32::<8>(v), v),
            _ => vsriq_n_u32::<25>(vshlq_n_u32::<7>(v), v),
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn quarter(x: &mut [uint32x4_t; 16], a: usize, b: usize, c: usize, d: usize) {
    unsafe {
        x[a] = vaddq_u32(x[a], x[b]);
        x[d] = rot(veorq_u32(x[d], x[a]), 16);
        x[c] = vaddq_u32(x[c], x[d]);
        x[b] = rot(veorq_u32(x[b], x[c]), 12);
        x[a] = vaddq_u32(x[a], x[b]);
        x[d] = rot(veorq_u32(x[d], x[a]), 8);
        x[c] = vaddq_u32(x[c], x[d]);
        x[b] = rot(veorq_u32(x[b], x[c]), 7);
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn wide(key: &[u32; 8], counter: u64, nonce: u64, out: &mut [u8; WIDE]) {
    unsafe {
        let mut init = [vdupq_n_u32(0); 16];
        for (w, s) in init.iter_mut().zip(SIGMA) {
            *w = vdupq_n_u32(s);
        }
        for (w, k) in init[4..12].iter_mut().zip(key) {
            *w = vdupq_n_u32(*k);
        }
        let mut lo = [0u32; LANES];
        let mut hi = [0u32; LANES];
        for i in 0..LANES {
            let c = counter.wrapping_add(i as u64);
            lo[i] = c as u32;
            hi[i] = (c >> 32) as u32;
        }
        init[12] = vld1q_u32(lo.as_ptr());
        init[13] = vld1q_u32(hi.as_ptr());
        init[14] = vdupq_n_u32(nonce as u32);
        init[15] = vdupq_n_u32((nonce >> 32) as u32);
        let mut x = init;
        for _ in 0..10 {
            quarter(&mut x, 0, 4, 8, 12);
            quarter(&mut x, 1, 5, 9, 13);
            quarter(&mut x, 2, 6, 10, 14);
            quarter(&mut x, 3, 7, 11, 15);
            quarter(&mut x, 0, 5, 10, 15);
            quarter(&mut x, 1, 6, 11, 12);
            quarter(&mut x, 2, 7, 8, 13);
            quarter(&mut x, 3, 4, 9, 14);
        }
        for (w, s) in x.iter_mut().zip(init.iter()) {
            *w = vaddq_u32(*w, *s);
        }
        let p = out.as_mut_ptr();
        for g in 0..4 {
            let (a, b, c, d) = (x[4 * g], x[4 * g + 1], x[4 * g + 2], x[4 * g + 3]);
            let t0 = vreinterpretq_u64_u32(vtrn1q_u32(a, b));
            let t1 = vreinterpretq_u64_u32(vtrn2q_u32(a, b));
            let t2 = vreinterpretq_u64_u32(vtrn1q_u32(c, d));
            let t3 = vreinterpretq_u64_u32(vtrn2q_u32(c, d));
            let rows = [vtrn1q_u64(t0, t2), vtrn1q_u64(t1, t3), vtrn2q_u64(t0, t2), vtrn2q_u64(t1, t3)];
            for (i, r) in rows.into_iter().enumerate() {
                vst1q_u8(p.add(BLOCK * i + 16 * g), vreinterpretq_u8_u64(r));
            }
        }
    }
}

// SSE2, four blocks at once in the same shape as the NEON path above: one
// register per state word, its four lanes the four blocks, so both the column
// and the diagonal quarterrounds are plain vector adds and xors. SSE2 has no
// rotate and no immediate rotate of 32-bit lanes, so a rotate by 16 is a pair of
// 16-bit shuffles and the rest are shift, shift, or - one third of what NEON
// costs, which is why this path is close to the ARM one and not above it.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod sse2 {
    use super::{BLOCK, LANES, SIGMA, WIDE};
    use core::arch::x86_64::*;

    #[inline(always)]
    fn rot(v: __m128i, r: i32) -> __m128i {
        // Rotate left, the direction the quarterround wants: the ARM path's
        // vsri(vshl(v, r), v, 32 - r) is (v << r) | (v >> (32 - r)).
        unsafe {
            match r {
                // 0xB1 = _MM_SHUFFLE(2, 3, 0, 1), which swaps the two halves of
                // each 32-bit lane, and the macro is still unstable in core.
                16 => _mm_shufflehi_epi16(_mm_shufflelo_epi16(v, 0xB1), 0xB1),
                12 => _mm_or_si128(_mm_slli_epi32(v, 12), _mm_srli_epi32(v, 20)),
                8 => _mm_or_si128(_mm_slli_epi32(v, 8), _mm_srli_epi32(v, 24)),
                _ => _mm_or_si128(_mm_slli_epi32(v, 7), _mm_srli_epi32(v, 25)),
            }
        }
    }

    #[inline(always)]
    fn quarter(x: &mut [__m128i; 16], a: usize, b: usize, c: usize, d: usize) {
        unsafe {
            x[a] = _mm_add_epi32(x[a], x[b]);
            x[d] = rot(_mm_xor_si128(x[d], x[a]), 16);
            x[c] = _mm_add_epi32(x[c], x[d]);
            x[b] = rot(_mm_xor_si128(x[b], x[c]), 12);
            x[a] = _mm_add_epi32(x[a], x[b]);
            x[d] = rot(_mm_xor_si128(x[d], x[a]), 8);
            x[c] = _mm_add_epi32(x[c], x[d]);
            x[b] = rot(_mm_xor_si128(x[b], x[c]), 7);
        }
    }

    #[inline(always)]
    pub(super) fn wide(key: &[u32; 8], counter: u64, nonce: u64, out: &mut [u8; WIDE]) {
        unsafe {
            let mut init = [_mm_setzero_si128(); 16];
            for (w, s) in init.iter_mut().zip(SIGMA) {
                *w = _mm_set1_epi32(s as i32);
            }
            for (w, k) in init[4..12].iter_mut().zip(key) {
                *w = _mm_set1_epi32(*k as i32);
            }
            let mut lo = [0u32; LANES];
            let mut hi = [0u32; LANES];
            for i in 0..LANES {
                let c = counter.wrapping_add(i as u64);
                lo[i] = c as u32;
                hi[i] = (c >> 32) as u32;
            }
            init[12] = _mm_loadu_si128(lo.as_ptr() as *const __m128i);
            init[13] = _mm_loadu_si128(hi.as_ptr() as *const __m128i);
            init[14] = _mm_set1_epi32(nonce as u32 as i32);
            init[15] = _mm_set1_epi32((nonce >> 32) as u32 as i32);
            let mut x = init;
            for _ in 0..10 {
                quarter(&mut x, 0, 4, 8, 12);
                quarter(&mut x, 1, 5, 9, 13);
                quarter(&mut x, 2, 6, 10, 14);
                quarter(&mut x, 3, 7, 11, 15);
                quarter(&mut x, 0, 5, 10, 15);
                quarter(&mut x, 1, 6, 11, 12);
                quarter(&mut x, 2, 7, 8, 13);
                quarter(&mut x, 3, 4, 9, 14);
            }
            for (w, s) in x.iter_mut().zip(init.iter()) {
                *w = _mm_add_epi32(*w, *s);
            }
            // Word w of block i is lane i of register w, and the output wants
            // them the other way round, so the store transposes four words of
            // four blocks at a time. Two unpacks of 32-bit lanes pair the
            // registers up, and two of 64-bit lanes finish the transpose: with
            // unpacklo_epi32 interleaving consecutive lanes (a0,b0,a1,b1) and
            // unpackhi_epi64 taking the *second* pair, the order out of the
            // second level is block 0, 1, 2, 3.
            let p = out.as_mut_ptr();
            for g in 0..4 {
                let (r0, r1, r2, r3) = (x[4 * g], x[4 * g + 1], x[4 * g + 2], x[4 * g + 3]);
                let t0 = _mm_unpacklo_epi32(r0, r1);
                let t1 = _mm_unpackhi_epi32(r0, r1);
                let t2 = _mm_unpacklo_epi32(r2, r3);
                let t3 = _mm_unpackhi_epi32(r2, r3);
                _mm_storeu_si128(p.add(16 * g) as *mut __m128i, _mm_unpacklo_epi64(t0, t2));
                _mm_storeu_si128(p.add(BLOCK + 16 * g) as *mut __m128i, _mm_unpackhi_epi64(t0, t2));
                _mm_storeu_si128(p.add(2 * BLOCK + 16 * g) as *mut __m128i, _mm_unpacklo_epi64(t1, t3));
                _mm_storeu_si128(p.add(3 * BLOCK + 16 * g) as *mut __m128i, _mm_unpackhi_epi64(t1, t3));
            }
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
use sse2::wide;

// The host tests run the two wide cores against each other, which needs the
// SSE2 one under a name of its own as well as the one `stream` calls.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
pub(crate) fn sse2_wide(key: &[u32; 8], counter: u64, nonce: u64, out: &mut [u8; WIDE]) {
    sse2::wide(key, counter, nonce, out)
}

// Four blocks in turn on the general registers, for a target with no SSE at all:
// which is the kernel's own x86_64-unknown-none build, a soft-float target that
// forbids SSE and will not take no for an answer. It is compiled under `test`
// too, so the host tests - where SSE2 is always on - can run the two wide cores
// side by side and see them agree byte for byte.
#[cfg(all(target_arch = "x86_64", any(not(target_feature = "sse2"), test)))]
pub(crate) fn wide_scalar(key: &[u32; 8], counter: u64, nonce: u64, out: &mut [u8; WIDE]) {
    #[inline(always)]
    fn quarter(x: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        x[a] = x[a].wrapping_add(x[b]);
        x[d] = (x[d] ^ x[a]).rotate_left(16);
        x[c] = x[c].wrapping_add(x[d]);
        x[b] = (x[b] ^ x[c]).rotate_left(12);
        x[a] = x[a].wrapping_add(x[b]);
        x[d] = (x[d] ^ x[a]).rotate_left(8);
        x[c] = x[c].wrapping_add(x[d]);
        x[b] = (x[b] ^ x[c]).rotate_left(7);
    }

    for i in 0..LANES {
        let c = counter.wrapping_add(i as u64);
        let mut x = [0u32; 16];
        x[..4].copy_from_slice(&SIGMA);
        x[4..12].copy_from_slice(key);
        x[12] = c as u32;
        x[13] = (c >> 32) as u32;
        x[14] = nonce as u32;
        x[15] = (nonce >> 32) as u32;
        let init = x;
        for _ in 0..10 {
            quarter(&mut x, 0, 4, 8, 12);
            quarter(&mut x, 1, 5, 9, 13);
            quarter(&mut x, 2, 6, 10, 14);
            quarter(&mut x, 3, 7, 11, 15);
            quarter(&mut x, 0, 5, 10, 15);
            quarter(&mut x, 1, 6, 11, 12);
            quarter(&mut x, 2, 7, 8, 13);
            quarter(&mut x, 3, 4, 9, 14);
        }
        let at = i * BLOCK;
        for w in 0..16 {
            out[at + w * 4..at + w * 4 + 4].copy_from_slice(&x[w].wrapping_add(init[w]).to_le_bytes());
        }
    }
}

#[cfg(all(target_arch = "x86_64", not(target_feature = "sse2")))]
use wide_scalar as wide;

pub fn key_words(key: &[u8; 32]) -> [u32; 8] {
    let mut k = [0u32; 8];
    for (w, b) in k.iter_mut().zip(key.as_chunks::<4>().0) {
        *w = u32::from_le_bytes(*b);
    }
    k
}

pub fn stream(key: &[u32; 8], counter: u64, nonce: u64, out: &mut [u8]) {
    let mut ctr = counter;
    let (full, tail) = out.as_chunks_mut::<WIDE>();
    for c in full {
        wide(key, ctr, nonce, c);
        ctr = ctr.wrapping_add(LANES as u64);
    }
    if !tail.is_empty() {
        let mut t = [0u8; WIDE];
        wide(key, ctr, nonce, &mut t);
        tail.copy_from_slice(&t[..tail.len()]);
        wipe(&mut t);
    }
}

pub fn wipe(b: &mut [u8]) {
    for x in b.iter_mut() {
        unsafe { core::ptr::write_volatile(x, 0) };
    }
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

pub fn wipe_words(w: &mut [u32]) {
    for x in w.iter_mut() {
        unsafe { core::ptr::write_volatile(x, 0) };
    }
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}
