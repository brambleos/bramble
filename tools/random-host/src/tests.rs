use super::chacha;
use std::time::Instant;

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn key(bytes: &[u8]) -> [u32; 8] {
    chacha::key_words(bytes.try_into().unwrap())
}

fn nonce96(n: &[u8]) -> (u32, u64) {
    let w = |i: usize| u32::from_le_bytes(n[4 * i..4 * i + 4].try_into().unwrap());
    (w(0), w(1) as u64 | (w(2) as u64) << 32)
}

fn rfc(k: &[u8], n: &[u8], counter: u32, len: usize) -> Vec<u8> {
    let (high, nonce) = nonce96(n);
    let mut out = vec![0u8; len];
    chacha::stream(&key(k), counter as u64 | (high as u64) << 32, nonce, &mut out);
    out
}

#[test]
fn rfc8439_block_2_3_2() {
    let k: Vec<u8> = (0u8..32).collect();
    let out = rfc(&k, &hex("000000090000004a00000000"), 1, 64);
    assert_eq!(out, hex("10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4ed2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e"));
}

#[test]
fn rfc8439_sunscreen_2_4_2() {
    let k: Vec<u8> = (0u8..32).collect();
    let out = rfc(&k, &hex("000000000000004a00000000"), 1, 114);
    let want = hex(
        "224f51f3401bd9e12fde276fb8631ded8c131f823d2c06e27e4fcaec9ef3cf788a3b0aa372600a92b57974cded2b9334794cba40c63e34cdea212c4cf07d41b769a6749f3f630f4122cafe28ec4dc47e26d4346d70b98c73f3e9c53ac40c5945398b6eda1a832c89c167eacd901d7e2bf363",
    );
    assert_eq!(out, want);
}

#[test]
fn rfc8439_appendix_a1() {
    let zero = [0u8; 32];
    let mut k3 = [0u8; 32];
    k3[31] = 1;
    let mut k4 = [0u8; 32];
    k4[1] = 0xff;
    let cases: [(&[u8], &str, u32, &str); 5] = [
        (&zero, "000000000000000000000000", 0, "76b8e0ada0f13d90405d6ae55386bd28bdd219b8a08ded1aa836efcc8b770dc7da41597c5157488d7724e03fb8d84a376a43b8f41518a11cc387b669b2ee6586"),
        (&zero, "000000000000000000000000", 1, "9f07e7be5551387a98ba977c732d080dcb0f29a048e3656912c6533e32ee7aed29b721769ce64e43d57133b074d839d531ed1f28510afb45ace10a1f4b794d6f"),
        (&k3, "000000000000000000000000", 1, "3aeb5224ecf849929b9d828db1ced4dd832025e8018b8160b82284f3c949aa5a8eca00bbb4a73bdad192b5c42f73f2fd4e273644c8b36125a64addeb006c13a0"),
        (&k4, "000000000000000000000000", 2, "72d54dfbf12ec44b362692df94137f328fea8da73990265ec1bbbea1ae9af0ca13b25aa26cb4a648cb9b9d1be65b2c0924a66c54d545ec1b7374f4872e99f096"),
        (&zero, "000000000000000000000002", 0, "c2c64d378cd536374ae204b9ef933fcd1a8b2288b3dfa49672ab765b54ee27c78a970e0e955c14f3a88e741b97c286f75f8fc299e8148362fa198a39531bed6d"),
    ];
    for (k, n, c, want) in cases {
        assert_eq!(rfc(k, &hex(n), c, 64), hex(want));
    }
}

#[test]
fn every_length_matches_one_long_stream() {
    let k = key(&[7u8; 32]);
    let mut long = vec![0u8; 4096];
    chacha::stream(&k, 0, 3, &mut long);
    for len in [1usize, 63, 64, 65, 255, 256, 257, 1000] {
        let mut part = vec![0u8; len];
        chacha::stream(&k, 0, 3, &mut part);
        assert_eq!(part, long[..len]);
    }
    let mut later = vec![0u8; 128];
    chacha::stream(&k, 5, 3, &mut later);
    assert_eq!(later, long[320..448]);
}

/// The SSE2 core against the plain one, on the machine where SSE2 is always on.
/// The RFC vectors above go through `stream`, which could in principle hide a
/// mistake in the four-block chunking: this compares the two wide cores directly
/// over whole 256-byte chunks, across the 32-bit counter carry, at a thousand
/// nonces, and on a key with high bits set in every word.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[test]
fn sse2_wide_matches_the_plain_core() {
    let mut sse = [0u8; chacha::WIDE];
    let mut plain = [0u8; chacha::WIDE];
    for round in 0..1000u64 {
        let mut kb = [0u8; 32];
        for (i, b) in kb.iter_mut().enumerate() {
            *b = (round.wrapping_mul(31).wrapping_add(i as u64 * 131)) as u8;
        }
        let k = key(&kb);
        for counter in [0u64, 1, 2, 0xFFFF_FFFE, 0xFFFF_FFFF, 0x1_0000_0000, u64::MAX] {
            chacha::sse2_wide(&k, counter, round, &mut sse);
            chacha::wide_scalar(&k, counter, round, &mut plain);
            assert_eq!(sse, plain, "chunk at counter {counter:#x} nonce {round:#x}");
        }
    }
}

/// Whatever the wide core is, it must agree with one block at a time: the ARM
/// build has this as its only cross-check, and it is the one that matters, since
/// `fill_block` and `fill` are what the kernel actually calls.
#[test]
fn the_wide_chunk_is_four_blocks() {
    let k = key(&[0xA5u8; 32]);
    for counter in [0u64, 1, 0xFFFF_FFFF, 0x1_0000_0000, u64::MAX - 3, u64::MAX] {
        let mut wide = [0u8; chacha::WIDE];
        chacha::stream(&k, counter, 0x0123_4567_89ab_cdef, &mut wide);
        for i in 0..4usize {
            let mut one = [0u8; 64];
            chacha::stream(&k, counter.wrapping_add(i as u64), 0x0123_4567_89ab_cdef, &mut one);
            assert_eq!(one, wide[i * 64..(i + 1) * 64], "block {i} at counter {counter:#x}");
        }
    }
}

fn old_getrandom(buf: &mut [u8], t: u64) {
    let mut hash = super::sha512::Sha512::new();
    hash.update(&t.to_le_bytes());
    hash.update(&(buf.as_ptr() as u64).to_le_bytes());
    hash.update(&(buf.len() as u64).to_le_bytes());
    hash.update(&(t as u32).to_le_bytes());
    let seed = hash.finish();
    let mut x = u64::from_le_bytes(seed[..8].try_into().unwrap()) | 1;
    for chunk in buf.chunks_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let bytes = x.to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
}

fn rate(name: &str, size: usize, mut f: impl FnMut(&mut [u8], u64)) {
    let mut buf = vec![0u8; size];
    let total = 256usize << 20;
    let rounds = (total / size).max(1);
    let start = Instant::now();
    for i in 0..rounds {
        f(&mut buf, i as u64);
    }
    let s = start.elapsed().as_secs_f64();
    println!("{name:>8} {size:>8} B reads: {:>8.0} MB/s, {:>7.0} ns a read", (rounds * size) as f64 / s / 1e6, s * 1e9 / rounds as f64);
    std::hint::black_box(&buf);
}

// What one stream of ChaCha20 costs, and what the same core does four blocks at
// a time. The rate() loop above measures the generator's own path - a block to
// seed the stream, then a stream - which for small reads is mostly the seed
// block, so the wide core is measured on its own here too: that is the number
// that says what SSE2 is worth against NEON or the plain loop.
#[cfg(target_arch = "aarch64")]
fn wide_rate(name: &str, size: usize) {
    let k = key(&[9u8; 32]);
    let mut buf = vec![0u8; size];
    let rounds = 20_000_000 / size.max(1);
    let start = Instant::now();
    for i in 0..rounds {
        let ctr = i as u64;
        let mut chunk = 0;
        while chunk + chacha::WIDE <= size {
            chacha::stream(&k, ctr, chunk as u64, &mut buf[chunk..chunk + chacha::WIDE]);
            chunk += chacha::WIDE;
        }
        if chunk < size {
            chacha::stream(&k, ctr, chunk as u64, &mut buf[chunk..]);
        }
    }
    let s = start.elapsed().as_secs_f64();
    println!("{name:>8} {size:>8} B wide: {:>8.0} MB/s", (rounds * size) as f64 / s / 1e6);
    std::hint::black_box(&buf);
}

#[cfg(target_arch = "x86_64")]
fn wide_rate(_name: &str, size: usize) {
    // Both cores, so the x86 run says what SSE2 buys over the plain loop the
    // kernel itself has to run.
    for name in ["sse2", "plain"] {
        let wide: fn(&[u32; 8], u64, u64, &mut [u8; chacha::WIDE]) = if name == "sse2" { chacha::sse2_wide } else { chacha::wide_scalar };
        let k = key(&[9u8; 32]);
        let mut buf = vec![0u8; size];
        let mut block = [0u8; chacha::WIDE];
        let rounds = 20_000_000 / size.max(1);
        let start = Instant::now();
        for i in 0..rounds {
            let ctr = i as u64;
            let mut chunk = 0;
            while chunk + chacha::WIDE <= size {
                wide(&k, ctr, chunk as u64, &mut block);
                buf[chunk..chunk + chacha::WIDE].copy_from_slice(&block);
                chunk += chacha::WIDE;
            }
            if chunk < size {
                chacha::stream(&k, ctr, chunk as u64, &mut buf[chunk..]);
            }
        }
        let s = start.elapsed().as_secs_f64();
        println!("{name:>8} {size:>8} B wide: {:>8.0} MB/s", (rounds * size) as f64 / s / 1e6);
        std::hint::black_box(&buf);
    }
}

#[test]
fn throughput() {
    let k = key(&[9u8; 32]);
    for size in [16usize, 256, 4096, 1 << 20] {
        wide_rate("chacha20", size);
        rate("old", size, old_getrandom);
        rate("chacha20", size, |b, i| {
            let mut block = [0u8; 64];
            chacha::stream(&k, 0, i, &mut block);
            let next = key(block[..32].try_into().unwrap());
            chacha::stream(&next, 1, i, b);
        });
    }
}
