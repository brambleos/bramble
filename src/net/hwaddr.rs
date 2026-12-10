pub type Mac = [u8; 6];

pub const FALLBACK: Mac = [0x02, 0x42, 0x72, 0x61, 0x6d, 0x02];

pub fn usable(mac: &Mac) -> bool {
    mac[0] & 1 == 0 && mac.iter().any(|&b| b != 0) && mac.iter().any(|&b| b != 0xFF)
}

pub fn from_words(low: u32, high: u32) -> Mac {
    let l = low.to_le_bytes();
    let h = high.to_le_bytes();
    [l[0], l[1], l[2], l[3], h[0], h[1]]
}

pub fn to_words(mac: &Mac) -> (u32, u32) {
    (u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]), u16::from_le_bytes([mac[4], mac[5]]) as u32)
}

pub fn from_serial(serial: u64, port: u8) -> Option<Mac> {
    let s = serial.to_be_bytes();
    (serial & 0xFF_FFFF != 0).then_some([0xB8 | 0x02, 0x27, 0xEB_u8.wrapping_add(port), s[5], s[6], s[7]])
}
