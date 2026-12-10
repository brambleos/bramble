pub const REASON: &str = "turned off by gpu3d=off in cmdline.txt";

pub fn off(cmdline: &[u8]) -> bool {
    cmdline.split(|&c| c == b' ' || c == b'\t' || c == b'\n' || c == b'\r' || c == 0).rfind(|w| w.starts_with(b"gpu3d=")).is_some_and(|w| matches!(&w[6..], b"off" | b"0" | b"no"))
}
