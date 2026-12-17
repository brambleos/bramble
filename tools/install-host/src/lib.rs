//! Host-side test crate for the install layout, in the pattern of
//! `tools/update-host`: the pure `src/install/layout.rs` is pulled in by path
//! and exercised with the ordinary host toolchain. The two `crate::` names the
//! module reads are provided here as minimal stand-ins - the partition GUID
//! constants and a byte-filler for the random-GUID seed - so the module
//! compiles without dragging in the block and entropy machinery it does not
//! use.

#![allow(dead_code)]
extern crate alloc;

#[path = "../../../src/install/layout.rs"]
pub mod layout;

// The command-line parsing, moved to its own module so it needs nothing but the
// copied-payload names it is handed and is tested here against the same words a
// user's shell would run.
#[path = "../../../src/install/cmd.rs"]
pub mod cmd;

// The erase's verdict: the refusal a disk earns from its state, and whether a
// confirmation names it. Pure, so it is tested against the facts alone.
#[path = "../../../src/install/verdict.rs"]
pub mod verdict;

// The GUID constants the layout takes from `crate::fs::part`. The same
// derivation `src/fs/part.rs` uses: the canonical text form, with the first
// three groups byte-swapped into the little-endian order a GPT stores them.
pub mod fs {
    pub mod part {
        const fn guid(s: &[u8; 36]) -> [u8; 16] {
            const fn hex(c: u8) -> u8 {
                match c {
                    b'0'..=b'9' => c - b'0',
                    b'a'..=b'f' => c - b'a' + 10,
                    _ => c - b'A' + 10,
                }
            }
            let mut raw = [0u8; 16];
            let mut i = 0;
            let mut j = 0;
            while i < 36 {
                if s[i] == b'-' {
                    i += 1;
                    continue;
                }
                raw[j] = hex(s[i]) << 4 | hex(s[i + 1]);
                i += 2;
                j += 1;
            }
            [raw[3], raw[2], raw[1], raw[0], raw[5], raw[4], raw[7], raw[6], raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15]]
        }
        pub const EFI: [u8; 16] = guid(b"C12A7328-F81F-11D2-BA4B-00A0C93EC93B");
        pub const BASIC: [u8; 16] = guid(b"EBD0A0A2-B9E5-4433-87C0-68B6B72699C7");
    }
}

// `crate::random::fill`: layout uses it only in `random_guids`, which the tests
// do not call (they pass fixed GUIDs). A deterministic fill is enough here.
pub mod random {
    pub fn fill(buf: &mut [u8]) {
        for b in buf.iter_mut() {
            *b = 0x5a;
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_cmd;

#[cfg(test)]
mod tests_verdict;
