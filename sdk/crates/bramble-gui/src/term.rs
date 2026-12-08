use crate::sys;

pub const TIOCGWINSZ: u64 = 0x5413;
pub const TCGETS: u64 = 0x5401;
pub const TCSETS: u64 = 0x5402;

pub fn size() -> (usize, usize) {
    let mut out = [0u8; 8];
    if sys::ioctl(1, TIOCGWINSZ, out.as_mut_ptr() as u64) == 0 {
        let rows = u16::from_le_bytes([out[0], out[1]]) as usize;
        let cols = u16::from_le_bytes([out[2], out[3]]) as usize;
        if rows > 0 && cols > 0 {
            return (cols, rows);
        }
    }
    (80, 24)
}

pub fn termios() -> Option<[u8; 36]> {
    let mut out = [0u8; 36];
    (sys::ioctl(0, TCGETS, out.as_mut_ptr() as u64) == 0).then_some(out)
}

pub fn raw() -> Option<[u8; 36]> {
    let saved = termios()?;
    let mut raw = saved;
    let mut flags = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    flags &= !(0x1 | 0x2 | 0x8 | 0x20 | 0x40 | 0x80 | 0x100 | 0x400);
    raw[0..4].copy_from_slice(&flags.to_le_bytes());
    let mut local = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);
    local &= !(0x1 | 0x2 | 0x8 | 0x40 | 0x8000);
    raw[12..16].copy_from_slice(&local.to_le_bytes());
    raw[17 + 6] = 1;
    raw[17 + 5] = 0;
    (sys::ioctl(0, TCSETS, raw.as_ptr() as u64) == 0).then_some(saved)
}

pub fn restore(saved: &[u8; 36]) {
    sys::ioctl(0, TCSETS, saved.as_ptr() as u64);
}

pub fn write(text: &str) {
    sys::write_all(1, text.as_bytes());
}

pub fn enter_alt_screen() {
    write("\x1b[?1049h\x1b[?25l");
}

pub fn leave_alt_screen() {
    write("\x1b[?25h\x1b[?1049l");
}

pub fn hide_cursor() {
    write("\x1b[?25l");
}

pub fn show_cursor() {
    write("\x1b[?25h");
}

pub fn move_to(col: usize, row: usize) {
    let mut buf = [0u8; 24];
    let mut n = 0;
    n += put(&mut buf[n..], b"\x1b[");
    n += number(&mut buf[n..], row + 1);
    n += put(&mut buf[n..], b";");
    n += number(&mut buf[n..], col + 1);
    n += put(&mut buf[n..], b"H");
    sys::write_all(1, &buf[..n]);
}

pub fn clear_screen() {
    write("\x1b[2J");
}

pub fn clear_line() {
    write("\x1b[2K");
}

pub fn color(index: u8, background: bool) -> [u8; 11] {
    let mut out = [0u8; 11];
    out[..5].copy_from_slice(b"\x1b[38;");
    if background {
        out[3] = b'4';
    }
    out[5] = b'5';
    out[6] = b';';
    let (a, b, c) = (index / 100, index / 10 % 10, index % 10);
    let mut n = 7;
    if a > 0 {
        out[n] = b'0' + a;
        n += 1;
    }
    if a > 0 || b > 0 {
        out[n] = b'0' + b;
        n += 1;
    }
    out[n] = b'0' + c;
    n += 1;
    out[n] = b'm';
    n += 1;
    let mut tail = [0u8; 11];
    tail[..n].copy_from_slice(&out[..n]);
    tail
}

fn put(buf: &mut [u8], text: &[u8]) -> usize {
    let n = text.len().min(buf.len());
    buf[..n].copy_from_slice(&text[..n]);
    n
}

fn number(buf: &mut [u8], mut v: usize) -> usize {
    let mut digits = [0u8; 20];
    let mut n = 0;
    loop {
        digits[n] = b'0' + (v % 10) as u8;
        v /= 10;
        n += 1;
        if v == 0 {
            break;
        }
    }
    let take = n.min(buf.len());
    for i in 0..take {
        buf[i] = digits[n - 1 - i];
    }
    take
}
