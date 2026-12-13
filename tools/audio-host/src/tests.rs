use std::collections::VecDeque;

use crate::dsp::{self, Frame, Ramp, Resampler};
use crate::{bcmdma, edid, iec958, pwmfmt, synth, uac, wav};

fn goertzel(x: &[f32], rate: f64, freq: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / rate;
    let c = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &v in x {
        let s = v as f64 + c * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let p = s1 * s1 + s2 * s2 - c * s1 * s2;
    2.0 * p.max(0.0).sqrt() / x.len() as f64
}

fn sine(freq: f64, rate: u32, frames: usize, amp: f64) -> Vec<Frame> {
    (0..frames)
        .map(|i| {
            let v = ((2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin() * amp * 32767.0) as i16;
            [v, v]
        })
        .collect()
}

fn resample(input: &[Frame], from: u32, to: u32) -> Vec<[f32; 2]> {
    let mut r = Resampler::new(from, to);
    let mut fifo: VecDeque<Frame> = VecDeque::new();
    r.prime(&mut fifo);
    fifo.extend(input.iter().copied());
    for _ in 0..r.tail() {
        fifo.push_back([0, 0]);
    }
    let mut out = vec![[0f32; 2]; input.len() * to as usize / from as usize + 64];
    let mut done = 0;
    loop {
        let n = r.run(&mut fifo, &mut out[done..], [1.0; 2]);
        done += n;
        if n == 0 {
            break;
        }
    }
    out.truncate(done);
    out
}

#[test]
fn sin_cos_and_exp_are_accurate() {
    for i in -2000..2000 {
        let x = i as f64 * 0.0137;
        assert!((dsp::sin(x) - x.sin()).abs() < 1e-8, "sin {x}");
        assert!((dsp::cos(x) - x.cos()).abs() < 1e-8, "cos {x}");
    }
    for i in -300..300 {
        let x = i as f64 * 0.05;
        assert!((dsp::exp(x) / x.exp() - 1.0).abs() < 1e-10, "exp {x}");
    }
    assert_eq!(dsp::exp(-800.0), 0.0);
}

#[test]
fn passthrough_keeps_every_sample() {
    let input = sine(1000.0, 48_000, 4800, 0.5);
    let out = resample(&input, 48_000, 48_000);
    assert_eq!(out.len(), input.len());
    for (o, i) in out.iter().zip(&input) {
        assert!((o[0] - i[0] as f32 / 32768.0).abs() < 1e-6);
    }
}

#[test]
fn resampling_keeps_pitch_length_and_level() {
    for (from, to) in [(44_100, 48_000), (22_050, 48_000), (8_000, 48_000), (96_000, 48_000), (48_000, 44_100), (32_000, 48_000)] {
        let secs = 0.5;
        let input = sine(997.0, from, (from as f64 * secs) as usize, 0.5);
        let out = resample(&input, from, to);
        let want = (input.len() as f64 * to as f64 / from as f64) as isize;
        assert!((out.len() as isize - want).abs() <= 2, "{from}->{to}: {} frames, want {want}", out.len());
        let left: Vec<f32> = out[200..out.len() - 200].iter().map(|f| f[0]).collect();
        let level = goertzel(&left, to as f64, 997.0);
        assert!((level - 0.5).abs() < 0.01, "{from}->{to}: level {level}");
        let off = goertzel(&left, to as f64, 1500.0);
        assert!(off < 0.005, "{from}->{to}: energy off the tone {off}");
    }
}

#[test]
fn downsampling_filters_what_cannot_be_kept() {
    let input = sine(36_000.0, 96_000, 48_000, 0.5);
    let out = resample(&input, 96_000, 48_000);
    let left: Vec<f32> = out[100..out.len() - 100].iter().map(|f| f[0]).collect();
    let alias = goertzel(&left, 48_000.0, 12_000.0);
    let rms = (left.iter().map(|v| (v * v) as f64).sum::<f64>() / left.len() as f64).sqrt();
    assert!(alias < 0.01 && rms < 0.02, "a 30 kHz tone leaked through: alias {alias}, rms {rms}");
}

#[test]
fn resampler_works_in_small_pieces() {
    let input = sine(440.0, 44_100, 22_050, 0.4);
    let whole = resample(&input, 44_100, 48_000);
    let mut r = Resampler::new(44_100, 48_000);
    let mut fifo: VecDeque<Frame> = VecDeque::new();
    r.prime(&mut fifo);
    let mut out = Vec::new();
    let mut fed = 0;
    let mut buf = [[0f32; 2]; 48];
    while fed < input.len() || r.available(fifo.len()) > 0 {
        if fed < input.len() {
            let take = 37.min(input.len() - fed);
            fifo.extend(input[fed..fed + take].iter().copied());
            fed += take;
            if fed == input.len() {
                for _ in 0..r.tail() {
                    fifo.push_back([0, 0]);
                }
            }
        }
        buf.iter_mut().for_each(|b| *b = [0.0; 2]);
        let n = r.run(&mut fifo, &mut buf, [1.0; 2]);
        out.extend_from_slice(&buf[..n]);
    }
    assert_eq!(out.len(), whole.len());
    for (a, b) in out.iter().zip(&whole) {
        assert!((a[0] - b[0]).abs() < 1e-6);
    }
}

#[test]
fn ramp_mixes_and_clips() {
    let mix = vec![[0.5f32, -0.5]; 100];
    let mut out = vec![0i16; 200];
    let mut ramp = Ramp::new(1.0);
    ramp.finish(&mix, 1.0, &mut out);
    assert_eq!(out[0], 16384);
    assert_eq!(out[1], -16384);
    let loud = vec![[1.7f32, -3.0]; 4];
    ramp.finish(&loud, 1.0, &mut out[..8]);
    assert_eq!(&out[..2], &[32767, -32768]);
    let mut out = vec![0i16; 200];
    ramp.finish(&mix, 0.0, &mut out);
    assert_eq!(out[198], 0);
    assert!(out[0] > 16000 && out[100] > 0 && out[100] < 16384);
    assert_eq!(dsp::to_i16(0.0), 0);
    assert_eq!(dsp::volume_gain(0.5), 0.25);
    assert_eq!(dsp::volume_gain(1.5), 1.0);
    assert_eq!(dsp::volume_gain(-1.0), 0.0);
}

#[test]
fn frames_from_bytes_turn_mono_into_stereo() {
    let pcm = [0x34, 0x12, 0xFF, 0xFF];
    let mono: Vec<Frame> = dsp::frames_from(&pcm, 1).collect();
    assert_eq!(mono, vec![[0x1234, 0x1234], [-1, -1]]);
    let stereo: Vec<Frame> = dsp::frames_from(&pcm, 2).collect();
    assert_eq!(stereo, vec![[0x1234, -1]]);
}

#[test]
fn pacer_gives_whole_packets_at_44100() {
    let mut p = uac::Pace::new(44_100, 1000, 48);
    let ten: Vec<usize> = (0..10).map(|_| p.next()).collect();
    assert_eq!(ten.iter().sum::<usize>(), 441);
    assert!(ten.iter().all(|&n| n == 44 || n == 45));
    let mut p = uac::Pace::new(48_000, 1000, 48);
    assert!((0..100).all(|_| p.next() == 48));
}

#[test]
fn alerts_and_startup_are_short_and_clean() {
    for i in 0..synth::ALERTS.len() {
        let a = synth::alert(i, 48_000);
        let secs = a.len() as f64 / 2.0 / 48_000.0;
        assert!((0.08..1.0).contains(&secs), "{} lasts {secs} s", synth::ALERTS[i]);
        let peak = a.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(peak > 8000 && peak < 32767, "{} peaks at {peak}", synth::ALERTS[i]);
        assert!(a[a.len() - 2].unsigned_abs() < 200, "{} ends with a click", synth::ALERTS[i]);
    }
    let s = synth::startup(44_100);
    assert!(s.len() / 2 > 44_100 && s.len() / 2 < 3 * 44_100);
    assert_ne!(synth::alert(0, 48_000), synth::alert(1, 48_000));
}

#[test]
fn tone_has_the_asked_frequency() {
    let t = synth::tone(440.0, 0.5, 48_000, 0.5);
    assert_eq!(t.len(), 48_000);
    let left: Vec<f32> = t.iter().step_by(2).map(|&s| s as f32 / 32768.0).collect();
    assert!((goertzel(&left, 48_000.0, 440.0) - 0.5).abs() < 0.02);
    assert!(goertzel(&left, 48_000.0, 880.0) < 0.005);
    assert_eq!(t[0], 0);
}

#[test]
fn wav_round_trip_and_formats() {
    let samples: Vec<i16> = (0..200).map(|i| (i * 300 - 30000) as i16).collect();
    let file = wav_file(22_050, 2, &samples);
    let w = wav::parse(&file).unwrap();
    assert_eq!((w.rate, w.channels, w.bits, w.frames()), (22_050, 2, 16, 100));
    assert_eq!(w.samples, samples);
    let mut eight = file[..44].to_vec();
    eight[34] = 8;
    eight[32] = 2;
    eight[40..44].copy_from_slice(&4u32.to_le_bytes());
    eight.extend_from_slice(&[128, 255, 0, 128]);
    let w = wav::parse(&eight).unwrap();
    assert_eq!(w.samples, vec![0, 127 << 8, -128 << 8, 0]);
    let mut f = b"RIFF\0\0\0\0WAVE".to_vec();
    f.extend_from_slice(b"LIST\x03\0\0\0abc\0");
    f.extend_from_slice(b"fmt \x28\0\0\0");
    f.extend_from_slice(&0xFFFEu16.to_le_bytes());
    f.extend_from_slice(&3u16.to_le_bytes());
    f.extend_from_slice(&48_000u32.to_le_bytes());
    f.extend_from_slice(&(48_000u32 * 12).to_le_bytes());
    f.extend_from_slice(&12u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(&22u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(&0u32.to_le_bytes());
    f.extend_from_slice(&3u16.to_le_bytes());
    f.extend_from_slice(&[0; 14]);
    f.extend_from_slice(b"data\x0c\0\0\0");
    for v in [0.5f32, -1.5, 0.25] {
        f.extend_from_slice(&v.to_le_bytes());
    }
    let w = wav::parse(&f).unwrap();
    assert!(w.float);
    assert_eq!((w.channels, w.source_channels), (2, 3));
    assert_eq!(w.samples, vec![16384, -32768]);
    let mut f24 = file[..44].to_vec();
    f24[34] = 24;
    f24[32] = 3;
    f24[22] = 1;
    f24[40..44].copy_from_slice(&3u32.to_le_bytes());
    f24.extend_from_slice(&[0x11, 0x34, 0x12, 0]);
    assert_eq!(wav::parse(&f24).unwrap().samples, vec![0x1234]);
    assert_eq!(wav::parse(b"RIFX0000WAVE").unwrap_err(), wav::Error::NotWave);
    let mut bad = file.clone();
    bad[20] = 2;
    assert!(matches!(wav::parse(&bad), Err(wav::Error::Unsupported(2, 16))));
    let mut slow = file.clone();
    slow[24..28].copy_from_slice(&1000u32.to_le_bytes());
    assert_eq!(wav::parse(&slow).unwrap_err(), wav::Error::Rate(1000));
    assert_eq!(wav::parse(&file[..36]).unwrap_err(), wav::Error::NoData);
}

#[test]
fn iec958_subframes_follow_the_standard() {
    let mut f = iec958::Framer::new(48_000, 16);
    let mut words = Vec::new();
    for i in 0..iec958::BLOCK * 2 {
        words.push(f.frame(i as i16 * 7 - 1000, -(i as i16)));
    }
    assert_eq!(words[0][0] & 0xF, iec958::PREAMBLE_B);
    assert_eq!(words[1][0] & 0xF, iec958::PREAMBLE_M);
    assert_eq!(words[0][1] & 0xF, iec958::PREAMBLE_W);
    assert_eq!(words[iec958::BLOCK][0] & 0xF, iec958::PREAMBLE_B);
    for (i, w) in words.iter().enumerate() {
        assert!(iec958::parity_ok(w[0]) && iec958::parity_ok(w[1]), "parity at frame {i}");
        assert_eq!(iec958::audio_of(w[0], 16), i as i32 % 1 + (i as i16 * 7 - 1000) as i32);
        assert_eq!(iec958::audio_of(w[1], 16), -(i as i16) as i32);
        assert_eq!(w[0] >> 28 & 1, 0, "validity at frame {i}");
    }
    let status = |ch: usize| -> Vec<u8> {
        (0..24).map(|byte| (0..8).fold(0u8, |b, bit| b | (((words[byte * 8 + bit][ch] >> 30) & 1) as u8) << bit)).collect()
    };
    let left = status(0);
    assert_eq!(left[0], 0x04, "consumer, PCM, copying permitted");
    assert_eq!(left[2] >> 4, 1, "left channel number");
    assert_eq!(left[3] & 0xF, 0b0010, "48 kHz");
    assert_eq!(left[4], 0b0010, "16-bit words");
    assert_eq!(status(1)[2] >> 4, 2, "right channel number");
    assert_eq!(iec958::channel_status(44_100, 24, 1)[3] & 0xF, 0);
    assert_eq!(iec958::channel_status(44_100, 24, 1)[4], 0b1011);
    let w = iec958::subframe(-1 << 4, 20, iec958::PREAMBLE_M, false, true);
    assert_eq!(iec958::audio_of(w, 20), -16);
    let mut out = [0u32; 8];
    assert_eq!(iec958::Framer::new(44_100, 16).fill(&[1, 2, 3, 4, 5], &mut out), 2);
}

#[test]
fn hdmi_audio_clock_regeneration_and_infoframe() {
    assert_eq!(iec958::acr_n(48_000), 6144);
    assert_eq!(iec958::acr_n(44_100), 6272);
    assert_eq!(iec958::acr_n(32_000), 4096);
    assert_eq!(iec958::acr_n(96_000), 12_288);
    assert_eq!(iec958::acr_n(88_200), 12_544);
    assert_eq!(iec958::acr_cts(148_500_000, 48_000), 148_500);
    assert_eq!(iec958::acr_cts(74_250_000, 44_100), 82_500);
    assert_eq!(iec958::acr_cts(25_200_000, 32_000), 25_200);
    let f = iec958::infoframe(2);
    assert_eq!(&f[..3], &[0x84, 1, 10]);
    assert_eq!(f.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0);
    assert_eq!(f[4], 1);
}

fn edid_fixture() -> Vec<Vec<u8>> {
    let mut base = vec![0u8; 128];
    base[..8].copy_from_slice(&[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
    base[18] = 1;
    base[19] = 3;
    base[54 + 18 * 3..54 + 18 * 3 + 5].copy_from_slice(&[0, 0, 0, 0xFC, 0]);
    base[54 + 18 * 3 + 5..54 + 18 * 3 + 18].copy_from_slice(b"BRAMBLE TV\n  ");
    base[126] = 1;
    let sum = base.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    base[127] = 0u8.wrapping_sub(sum);
    let mut ext = vec![0u8; 128];
    ext[0] = 2;
    ext[1] = 3;
    ext[3] = 0x40;
    let blocks = [0x26u8, 0x09, 0x07, 0x07, 0x3D, 0x1E, 0xC0, 0x41, 0x04, 0x00];
    ext[4..4 + blocks.len()].copy_from_slice(&blocks);
    ext[2] = (4 + blocks.len()) as u8;
    let sum = ext.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    ext[127] = 0u8.wrapping_sub(sum);
    vec![base, ext]
}

#[test]
fn edid_lists_the_monitors_audio() {
    let blocks = edid_fixture();
    assert!(blocks.iter().all(|b| edid::valid(b)));
    assert_eq!(edid::extensions(&blocks[0]), 1);
    let refs: Vec<&[u8]> = blocks.iter().map(|b| b.as_slice()).collect();
    let a = edid::parse(&refs).unwrap();
    assert_eq!(a.name, "BRAMBLE TV");
    assert!(a.basic);
    assert_eq!(a.lpcm.len(), 1);
    assert_eq!(a.lpcm[0], edid::Lpcm { channels: 2, rates: vec![32_000, 44_100, 48_000], bits: vec![16, 20, 24] });
    assert_eq!(a.other, vec![7]);
    assert_eq!(edid::format_name(7), "DTS");
    assert!(edid::parse(&[&[0u8; 128]]).is_none());
}

#[test]
fn dma_ring_links_back_to_the_start() {
    let r = bcmdma::ring(0xC010_0000, 0xC020_0000, 4, 0x1000, 0x7E20_C018, bcmdma::DREQ_PWM);
    assert_eq!(r.len(), 4);
    assert_eq!(r[3].next, 0xC010_0000);
    assert_eq!(r[1].next, 0xC010_0040);
    assert_eq!(r[2].source, 0xC020_2000);
    assert!(r.iter().all(|b| b.dest == 0x7E20_C018 && b.len == 0x1000 && b.ti >> 16 & 0x1F == 5 && b.ti & bcmdma::TI_DEST_DREQ != 0 && b.ti & bcmdma::TI_SRC_INC != 0));
    assert_eq!(r[0].words()[5], 0xC010_0020);
    assert_eq!(bcmdma::index_of(0xC010_0040, 0xC010_0000, 4), Some(2));
    assert_eq!(bcmdma::index_of(0xC010_0044, 0xC010_0000, 4), None);
    assert_eq!(bcmdma::index_of(0xC010_0080, 0xC010_0000, 4), None);
    assert_eq!(bcmdma::index_of(0, 0xC010_0000, 4), None);
    assert_eq!(bcmdma::permap(17), 17 << 16);
}

#[test]
fn pwm_plan_fits_the_clock() {
    let p = pwmfmt::plan(pwmfmt::PLLD_HZ / pwmfmt::PLLD_DIVISOR, 48_000, pwmfmt::OVERSAMPLE);
    assert_eq!((p.clock, p.range), (100_000_000, 521));
    assert!((p.actual / 48_000.0 - 1.0).abs() < 0.001, "{}", p.actual);
    let p = pwmfmt::plan(pwmfmt::PLLD_HZ / pwmfmt::PLLD_DIVISOR, 44_100, pwmfmt::OVERSAMPLE);
    assert_eq!(p.range, 567);
    assert!((p.actual / 44_100.0 - 1.0).abs() < 0.001, "{}", p.actual);
    assert!(pwmfmt::bits(521) > 9.0 && pwmfmt::bits(521) < 9.1);
}

#[test]
fn pwm_shaper_keeps_the_tone_and_pushes_noise_up() {
    let range = 521;
    let os = pwmfmt::OVERSAMPLE as usize;
    let mut s = pwmfmt::Shaper::new(range, os as u32);
    let input: Vec<i16> = sine(1000.0, 48_000, 9600, 0.5).iter().flat_map(|f| [f[0], f[1]]).collect();
    let mut out = vec![0u32; input.len() / 2 * 2 * os];
    assert_eq!(s.fill(&input, &mut out), 9600);
    assert!(out.iter().all(|&v| v <= range));
    let mid = range as f32 / 2.0;
    let span = mid - 4.0;
    let left: Vec<f32> = out.iter().step_by(2).map(|&v| (v as f32 - mid) / span).collect();
    let rate = 48_000.0 * os as f64;
    let level = goertzel(&left[4000..], rate, 1000.0);
    assert!((level - 0.5).abs() < 0.01, "level {level}");
    let n = 19_200;
    let seg = &left[4000..4000 + n];
    let mut noise = 0.0f64;
    for bin in 2..=2000usize {
        if bin == 100 {
            continue;
        }
        let w = 2.0 * std::f64::consts::PI * bin as f64 / n as f64;
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (j, &v) in seg.iter().enumerate() {
            let a = w * j as f64;
            re += v as f64 * a.cos();
            im -= v as f64 * a.sin();
        }
        noise += 2.0 * (re * re + im * im) / (n as f64 * n as f64);
    }
    let snr = 10.0 * (0.125 / noise).log10();
    assert!(snr > 60.0, "in-band SNR {snr} dB");
    let right: Vec<u32> = out.iter().skip(1).step_by(2).copied().collect();
    assert_eq!(right.len(), left.len());
    let mut quiet = vec![0u32; 2 * os * 10];
    assert_eq!(s.fill(&[0i16; 20], &mut quiet), 10);
    assert!(quiet[2 * os..].iter().all(|&v| (v as f32 - mid).abs() < 6.0));
}

fn qemu_like_config() -> Vec<u8> {
    let mut c = vec![9, 2, 0, 0, 2, 1, 0, 0x80, 50];
    c.extend_from_slice(&[9, 4, 0, 0, 0, 1, 1, 0, 0]);
    c.extend_from_slice(&[9, 0x24, 1, 0, 1, 43, 0, 1, 1]);
    c.extend_from_slice(&[12, 0x24, 2, 1, 1, 1, 0, 2, 3, 0, 0, 0]);
    c.extend_from_slice(&[10, 0x24, 6, 2, 1, 1, 3, 0, 0, 0]);
    c.extend_from_slice(&[9, 0x24, 3, 3, 1, 3, 0, 2, 0]);
    c.extend_from_slice(&[9, 4, 1, 0, 0, 1, 2, 0, 0]);
    c.extend_from_slice(&[9, 4, 1, 1, 1, 1, 2, 0, 0]);
    c.extend_from_slice(&[7, 0x24, 1, 1, 1, 1, 0]);
    c.extend_from_slice(&[11, 0x24, 2, 1, 2, 2, 16, 1, 0x80, 0xBB, 0]);
    c.extend_from_slice(&[9, 5, 1, 0x0D, 0xC0, 0, 1, 0, 0]);
    c.extend_from_slice(&[7, 0x25, 1, 0, 0, 0, 0]);
    let n = c.len() as u16;
    c[2..4].copy_from_slice(&n.to_le_bytes());
    c
}

#[test]
fn uac1_parse_finds_the_stereo_16_bit_output() {
    let a = uac::parse(&qemu_like_config()).unwrap();
    assert_eq!(a.control, Some(0));
    assert!(!a.version2);
    let (f, rate) = a.choose().unwrap();
    assert_eq!(rate, 48_000);
    assert_eq!((f.interface, f.alt, f.endpoint, f.mps, f.interval, f.channels, f.bytes, f.bits), (1, 1, 1, 192, 1, 2, 2, 16));
    assert_eq!(f.sync, 3);
    assert!(!f.freq_control);
    assert!(!f.rates.many());
    let u = a.unit_for(f.terminal).unwrap();
    assert_eq!((u.id, u.master & 3), (2, 3));
    assert_eq!(uac::packet_bytes(44_100, 2, 2, 1000), 180);
    assert_eq!(uac::packet_bytes(48_000, 2, 2, 8000), 24);
}

#[test]
fn uac1_prefers_16_bit_stereo_and_reads_rate_ranges() {
    let mut c = qemu_like_config();
    c.truncate(c.len() - 34);
    c.extend_from_slice(&[7, 0x24, 1, 1, 1, 1, 0]);
    c.extend_from_slice(&[14, 0x24, 2, 1, 2, 3, 24, 0, 0x44, 0xAC, 0, 0x00, 0x77, 1]);
    c.extend_from_slice(&[9, 5, 1, 0x09, 0x26, 1, 1, 0, 0]);
    c.extend_from_slice(&[7, 0x25, 1, 1, 0, 0, 0]);
    c.extend_from_slice(&[9, 4, 1, 2, 1, 1, 2, 0, 0]);
    c.extend_from_slice(&[7, 0x24, 1, 1, 1, 1, 0]);
    c.extend_from_slice(&[17, 0x24, 2, 1, 2, 2, 16, 3, 0x22, 0x56, 0, 0x44, 0xAC, 0, 0x80, 0xBB, 0]);
    c.extend_from_slice(&[9, 5, 2, 0x09, 0xC4, 0, 1, 0, 0]);
    c.extend_from_slice(&[7, 0x25, 1, 1, 0, 0, 0]);
    let a = uac::parse(&c).unwrap();
    assert_eq!(a.formats.len(), 2);
    assert_eq!(a.formats[0].rates, uac::Rates::Range(44_100, 96_000));
    let (f, rate) = a.choose().unwrap();
    assert_eq!((f.alt, f.endpoint, f.bytes, rate), (2, 2, 2, 48_000));
    assert!(f.freq_control && f.rates.many());
    assert_eq!(f.sync, 2);
    let (f, rate) = a.choose_within(188, 1000).unwrap();
    assert_eq!((f.alt, rate), (2, 44_100));
    let (f, rate) = a.choose_within(100, 1000).unwrap();
    assert_eq!((f.alt, rate), (2, 22_050));
    assert!(a.choose_within(50, 1000).is_none());
    assert!(uac::parse(&c[..9]).is_none());
}

fn wav_file(rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let bytes = samples.len() * 2;
    let mut out = Vec::with_capacity(44 + bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + bytes as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(bytes as u32).to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}
