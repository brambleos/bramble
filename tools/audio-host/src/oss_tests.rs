use crate::oss::{self, Geometry};

#[test]
fn formats_decode_to_the_same_sample() {
    let want: [i16; 5] = [0, 16384, -16384, 32767, -32768];
    for &v in &want {
        let le = v.to_le_bytes();
        let be = v.to_be_bytes();
        assert_eq!(oss::sample(oss::AFMT_S16_LE, &le), v);
        assert_eq!(oss::sample(oss::AFMT_S16_BE, &be), v);
        let u = (v as u16 ^ 0x8000).to_le_bytes();
        assert_eq!(oss::sample(oss::AFMT_U16_LE, &u), v);
        let u = (v as u16 ^ 0x8000).to_be_bytes();
        assert_eq!(oss::sample(oss::AFMT_U16_BE, &u), v);
        let w = ((v as i32) << 16 | 0x1234).to_le_bytes();
        assert_eq!(oss::sample(oss::AFMT_S32_LE, &w), v);
        let w = ((v as i32) << 16).to_be_bytes();
        assert_eq!(oss::sample(oss::AFMT_S32_BE, &w), v);
        let hi = (v >> 8) as i8;
        assert_eq!(oss::sample(oss::AFMT_S8, &[hi as u8]), (hi as i16) << 8);
        assert_eq!(oss::sample(oss::AFMT_U8, &[(hi as u8) ^ 0x80]), (hi as i16) << 8);
    }
}

#[test]
fn companded_formats_follow_g711() {
    assert_eq!(oss::sample(oss::AFMT_MU_LAW, &[0xff]), 0);
    assert_eq!(oss::sample(oss::AFMT_MU_LAW, &[0x7f]), 0);
    assert_eq!(oss::sample(oss::AFMT_MU_LAW, &[0x80]), 32124);
    assert_eq!(oss::sample(oss::AFMT_MU_LAW, &[0x00]), -32124);
    assert_eq!(oss::sample(oss::AFMT_A_LAW, &[0xd5]), 8);
    assert_eq!(oss::sample(oss::AFMT_A_LAW, &[0x55]), -8);
    assert_eq!(oss::sample(oss::AFMT_A_LAW, &[0xaa]), 32256);
    assert_eq!(oss::sample(oss::AFMT_A_LAW, &[0x2a]), -32256);
    let mut last = i16::MIN;
    for code in (0u8..=0x7f).rev() {
        let v = oss::sample(oss::AFMT_MU_LAW, &[code | 0x80]);
        assert!(v >= last, "mu-law code {code:#x} is not monotonic");
        last = v;
    }
}

#[test]
fn decode_takes_whole_samples_only() {
    let mut out = Vec::new();
    oss::decode(oss::AFMT_S16_LE, &[1, 0, 2, 0, 3], &mut out);
    assert_eq!(out, [1, 2]);
    out.clear();
    oss::decode(oss::AFMT_U8, &[128, 255, 0], &mut out);
    assert_eq!(out, [0, 127 << 8, -128 << 8]);
}

#[test]
fn unsupported_formats_fall_back_to_s16() {
    assert_eq!(oss::choose(oss::AFMT_U8), oss::AFMT_U8);
    assert_eq!(oss::choose(oss::AFMT_S32_BE), oss::AFMT_S32_BE);
    assert_eq!(oss::choose(0x4000), oss::AFMT_S16_LE);
    assert_eq!(oss::choose(oss::AFMT_U8 | oss::AFMT_S16_LE), oss::AFMT_S16_LE);
    assert_eq!(oss::choose(0x200), oss::AFMT_S16_LE);
    assert_eq!(oss::FORMATS & 0x200, 0);
    assert_eq!(oss::rate(1), oss::MIN_RATE);
    assert_eq!(oss::rate(1_000_000), oss::MAX_RATE);
    assert_eq!(oss::rate(44_100), 44_100);
}

#[test]
fn default_buffer_is_half_a_second_in_fragments() {
    let g = oss::geometry(44_100, 4, 0);
    assert_eq!(g.frames, 22_050);
    assert_eq!(g.fragment, 4096);
    assert_eq!(g.fragments(4), 21);
    let g = oss::geometry(8000, 1, 0);
    assert_eq!(g.frames, 4096);
    assert_eq!(g.fragment, 256);
    assert_eq!(g.fragments(1), 16);
}

#[test]
fn setfragment_is_honoured_within_limits() {
    let g = oss::geometry(48_000, 4, 0x0008_000c);
    assert_eq!(g, Geometry { fragment: 4096, frames: 8192 });
    let g = oss::geometry(48_000, 4, 0x0002_0008);
    assert_eq!(g.frames, 960, "what could not play without gaps is raised to 20 ms");
    assert_eq!(g.fragment, 256);
    let g = oss::geometry(44_100, 4, 0x0004_000b);
    assert_eq!(g, Geometry { fragment: 2048, frames: 2048 }, "46 ms stay as asked");
    let g = oss::geometry(48_000, 4, 0x7fff_000d);
    assert_eq!(g.frames, 24_000);
    assert_eq!(g.fragment, 8192);
    let g = oss::geometry(48_000, 4, 0x1000_0011);
    assert_eq!(g.frames, 96_000);
    assert_eq!(g.fragment, 131_072);
    let g = oss::geometry(4000, 1, 0x0002_0011);
    assert!(g.fragment <= g.bytes(1) / 2, "a fragment is at most half the buffer");
    assert!(g.fragments(1) >= 2);
}

#[test]
fn volume_words_split_and_clamp() {
    assert_eq!(oss::levels(0x3264), (100, 50));
    assert_eq!(oss::levels(0xffff), (100, 100));
    assert_eq!(oss::word(50, 75), 0x4b32);
    assert_eq!(oss::word(500, 0), 100);
    assert_eq!(oss::percent(0.5), 50);
    assert_eq!(oss::percent(0.5625), 56);
    assert_eq!(oss::percent(2.0), 100);
    assert!((oss::gain(50) - 0.25).abs() < 1e-6);
    assert_eq!(oss::gain(100), 1.0);
    assert_eq!(oss::gain(0), 0.0);
}

#[test]
fn per_stream_gain_scales_each_side() {
    use crate::dsp::Resampler;
    use std::collections::VecDeque;
    for from in [48_000, 44_100] {
        let mut r = Resampler::new(from, 48_000);
        let mut fifo = VecDeque::new();
        r.prime(&mut fifo);
        fifo.extend(std::iter::repeat_n([16384i16, 16384], 4000));
        let mut out = vec![[0f32; 2]; 2000];
        let n = r.run(&mut fifo, &mut out, [1.0, 0.25]);
        assert!(n > 1000);
        let (l, rr) = out[500..n - 64].iter().fold((0f32, 0f32), |(a, b), o| (a + o[0], b + o[1]));
        assert!((rr / l - 0.25).abs() < 1e-3, "{from} Hz: right/left {}", rr / l);
        assert!((l / (n - 564) as f32 - 0.5).abs() < 1e-2, "{from} Hz: left level {}", l / (n - 564) as f32);
    }
}
