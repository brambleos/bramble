//! The inner loops: one row of pixels at a time.
//!
//! Pixels are 0xAARRGGBB with the colour already multiplied by its alpha, as egui's are; the
//! row drawn on is opaque. Blending happens on the stored (gamma) values, as egui's own
//! renderers do it. On x86_64 the loops use SSE2, which every such processor has; elsewhere
//! the plain loops, which the compiler turns into vector code itself.

/// egui's Color32 bytes (r, g, b, a) as a pixel.
#[inline(always)]
pub fn pixel(c: [u8; 4]) -> u32 {
    u32::from_be_bytes([c[3], c[0], c[1], c[2]])
}

/// True when no channel is brighter than the alpha, so `over` cannot overflow. egui's
/// "additive" colours are the exception.
#[inline(always)]
pub fn is_premultiplied(s: u32) -> bool {
    let a = s >> 24;
    (s >> 16 & 0xFF) <= a && (s >> 8 & 0xFF) <= a && (s & 0xFF) <= a
}

/// v * m / 255 for the four channels at once, rounded.
#[inline(always)]
pub fn scale(v: u32, m: u32) -> u32 {
    let rb = (v & 0x00FF_00FF) * m + 0x0080_0080;
    let ag = (v >> 8 & 0x00FF_00FF) * m + 0x0080_0080;
    ((rb + (rb >> 8 & 0x00FF_00FF)) >> 8 & 0x00FF_00FF) | ((ag + (ag >> 8 & 0x00FF_00FF)) & 0xFF00_FF00)
}

#[inline(always)]
pub fn over(d: u32, s: u32) -> u32 {
    s.wrapping_add(scale(d, 255 - (s >> 24)))
}

#[inline(always)]
fn add_clamped(a: u32, b: u32) -> u32 {
    let rb = (a & 0x00FF_00FF) + (b & 0x00FF_00FF);
    let ag = (a >> 8 & 0x00FF_00FF) + (b >> 8 & 0x00FF_00FF);
    let fix = |v: u32| (v | ((v >> 8 & 0x0001_0001) * 0xFF)) & 0x00FF_00FF;
    fix(rb) | fix(ag) << 8
}

/// `over` for colours that are not premultiplied.
#[inline(always)]
pub fn over_any(d: u32, s: u32) -> u32 {
    add_clamped(s, scale(d, 255 - (s >> 24))) | 0xFF00_0000
}

#[inline(always)]
pub fn tint(t: u32, c: u32) -> u32 {
    let m = |s: u32| ((t >> s & 0xFF) * (c >> s & 0xFF) + 127) / 255 << s;
    m(24) | m(16) | m(8) | m(0)
}

/// One colour over a row.
pub fn blend_solid(dst: &mut [u32], s: u32) {
    match s >> 24 {
        255 => dst.fill(s),
        0 if s == 0 => {}
        _ if !is_premultiplied(s) => dst.iter_mut().for_each(|d| *d = over_any(*d, s)),
        _ => solid(dst, s),
    }
}

/// A row of texture over a row, one texel a pixel.
pub fn blend_row(dst: &mut [u32], src: &[u32]) {
    row(dst, src);
}

/// A row of texture times one colour over a row.
pub fn blend_tinted(dst: &mut [u32], src: &[u32], c: u32) {
    if c == 0xFFFF_FFFF {
        return row(dst, src);
    }
    tinted(dst, src, c);
}

#[cfg(not(target_arch = "x86_64"))]
fn solid(dst: &mut [u32], s: u32) {
    let m = 255 - (s >> 24);
    dst.iter_mut().for_each(|d| *d = s.wrapping_add(scale(*d, m)));
}

#[cfg(not(target_arch = "x86_64"))]
fn row(dst: &mut [u32], src: &[u32]) {
    for (d, &s) in dst.iter_mut().zip(src) {
        *d = if s >> 24 == 255 { s } else if s == 0 { *d } else { over_any(*d, s) };
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn tinted(dst: &mut [u32], src: &[u32], c: u32) {
    for (d, &s) in dst.iter_mut().zip(src) {
        if s != 0 {
            *d = over_any(*d, tint(s, c));
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod sse {
    use core::arch::x86_64::*;

    /// (v + 128 + (v + 128 >> 8)) >> 8: v / 255 rounded, for eight 16-bit products.
    #[inline(always)]
    unsafe fn div255(v: __m128i) -> __m128i {
        unsafe {
            let v = _mm_add_epi16(v, _mm_set1_epi16(128));
            _mm_srli_epi16(_mm_add_epi16(v, _mm_srli_epi16(v, 8)), 8)
        }
    }

    /// The alpha of each of two pixels spread over its four channels.
    #[inline(always)]
    unsafe fn alphas(v: __m128i) -> __m128i {
        unsafe { _mm_shufflehi_epi16(_mm_shufflelo_epi16(v, 0xFF), 0xFF) }
    }

    /// Four source pixels over four destination pixels, clamped, with the result opaque.
    #[inline(always)]
    unsafe fn over4(d: __m128i, s: __m128i) -> __m128i {
        unsafe {
            let zero = _mm_setzero_si128();
            let full = _mm_set1_epi16(255);
            let lo = _mm_sub_epi16(full, alphas(_mm_unpacklo_epi8(s, zero)));
            let hi = _mm_sub_epi16(full, alphas(_mm_unpackhi_epi8(s, zero)));
            let dl = div255(_mm_mullo_epi16(_mm_unpacklo_epi8(d, zero), lo));
            let dh = div255(_mm_mullo_epi16(_mm_unpackhi_epi8(d, zero), hi));
            _mm_or_si128(_mm_adds_epu8(s, _mm_packus_epi16(dl, dh)), _mm_set1_epi32(0xFF00_0000u32 as i32))
        }
    }

    pub fn solid(dst: &mut [u32], s: u32) {
        let (chunks, rest) = dst.as_chunks_mut::<4>();
        unsafe {
            let zero = _mm_setzero_si128();
            let color = _mm_set1_epi32(s as i32);
            let m = _mm_set1_epi16(255 - (s >> 24) as i16);
            for c in chunks {
                let p = c.as_mut_ptr().cast::<__m128i>();
                let d = _mm_loadu_si128(p);
                let l = div255(_mm_mullo_epi16(_mm_unpacklo_epi8(d, zero), m));
                let h = div255(_mm_mullo_epi16(_mm_unpackhi_epi8(d, zero), m));
                _mm_storeu_si128(p, _mm_adds_epu8(color, _mm_packus_epi16(l, h)));
            }
        }
        rest.iter_mut().for_each(|d| *d = super::over(*d, s));
    }

    pub fn row(dst: &mut [u32], src: &[u32]) {
        let n = dst.len().min(src.len());
        let (dc, dr) = dst[..n].as_chunks_mut::<4>();
        let (sc, sr) = src[..n].as_chunks::<4>();
        unsafe {
            let top = _mm_set1_epi32(0xFF00_0000u32 as i32);
            for (d, s) in dc.iter_mut().zip(sc) {
                let sv = _mm_loadu_si128(s.as_ptr().cast());
                let a = _mm_and_si128(sv, top);
                if _mm_movemask_epi8(_mm_cmpeq_epi32(a, top)) == 0xFFFF {
                    _mm_storeu_si128(d.as_mut_ptr().cast(), sv);
                    continue;
                }
                if _mm_movemask_epi8(_mm_cmpeq_epi32(sv, _mm_setzero_si128())) == 0xFFFF {
                    continue;
                }
                let dv = _mm_loadu_si128(d.as_ptr().cast());
                _mm_storeu_si128(d.as_mut_ptr().cast(), over4(dv, sv));
            }
        }
        for (d, &s) in dr.iter_mut().zip(sr) {
            *d = super::over_any(*d, s);
        }
    }

    pub fn tinted(dst: &mut [u32], src: &[u32], c: u32) {
        let n = dst.len().min(src.len());
        let (dc, dr) = dst[..n].as_chunks_mut::<4>();
        let (sc, sr) = src[..n].as_chunks::<4>();
        unsafe {
            let zero = _mm_setzero_si128();
            let color = _mm_unpacklo_epi8(_mm_set1_epi32(c as i32), zero);
            for (d, s) in dc.iter_mut().zip(sc) {
                let sv = _mm_loadu_si128(s.as_ptr().cast());
                if _mm_movemask_epi8(_mm_cmpeq_epi32(sv, zero)) == 0xFFFF {
                    continue;
                }
                let l = div255(_mm_mullo_epi16(_mm_unpacklo_epi8(sv, zero), color));
                let h = div255(_mm_mullo_epi16(_mm_unpackhi_epi8(sv, zero), color));
                let dv = _mm_loadu_si128(d.as_ptr().cast());
                _mm_storeu_si128(d.as_mut_ptr().cast(), over4(dv, _mm_packus_epi16(l, h)));
            }
        }
        for (d, &s) in dr.iter_mut().zip(sr) {
            *d = super::over_any(*d, super::tint(s, c));
        }
    }
}

#[cfg(target_arch = "x86_64")]
use sse::{row, solid, tinted};

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(d: u32, s: u32) -> [i32; 3] {
        let a = (s >> 24) as i32;
        [16, 8, 0].map(|k| ((s >> k & 0xFF) as i32 + ((d >> k & 0xFF) as i32 * (255 - a) + 127) / 255).min(255))
    }

    fn close(got: u32, d: u32, s: u32) {
        let want = exact(d, s);
        for (i, k) in [16, 8, 0].into_iter().enumerate() {
            let g = (got >> k & 0xFF) as i32;
            assert!((g - want[i]).abs() <= 1, "{got:08x} for {s:08x} over {d:08x}");
        }
        assert_eq!(got >> 24, 255);
    }

    fn noise(n: usize) -> Vec<u32> {
        let mut x = 0x1234_5678u32;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x
            })
            .collect()
    }

    fn premultiply(p: u32) -> u32 {
        let a = p >> 24;
        a << 24 | scale(p, a) & 0x00FF_FFFF
    }

    #[test]
    fn rows_match_the_exact_sum_at_every_length() {
        for n in 0..23 {
            let dst: Vec<u32> = noise(n).iter().map(|p| p | 0xFF00_0000).collect();
            let src: Vec<u32> = noise(n + 40)[40..].iter().map(|&p| premultiply(p)).collect();
            let mut a = dst.clone();
            blend_row(&mut a, &src);
            let mut b = dst.clone();
            blend_solid(&mut b, 0x8040_2010);
            for i in 0..n {
                close(a[i], dst[i], src[i]);
                close(b[i], dst[i], 0x8040_2010);
            }
        }
    }

    #[test]
    fn tint_of_white_coverage_is_the_colour_scaled() {
        let src = [0xFFFF_FFFFu32, 0x8080_8080, 0, 0xFFFF_FFFF, 0x4040_4040];
        let mut dst = [0xFF00_0000u32; 5];
        blend_tinted(&mut dst, &src, 0xFFFF_0000);
        assert_eq!(dst[0], 0xFFFF_0000);
        assert_eq!(dst[2], 0xFF00_0000);
        assert!(((dst[1] >> 16 & 0xFF) as i32 - 128).abs() <= 1);
        assert!(((dst[4] >> 16 & 0xFF) as i32 - 64).abs() <= 1);
    }

    #[test]
    fn additive_colours_clamp() {
        let mut dst = [0xFFF0_F0F0u32; 7];
        blend_solid(&mut dst, 0x0040_4040);
        assert!(dst.iter().all(|&d| d == 0xFFFF_FFFF));
        let mut dst = [0xFFF0_F0F0u32; 7];
        blend_row(&mut dst, &[0x0040_4040; 7]);
        assert!(dst.iter().all(|&d| d == 0xFFFF_FFFF));
    }
}
