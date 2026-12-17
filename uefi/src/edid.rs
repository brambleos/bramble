//! EDID base-block parse: the panel's preferred resolution, from the first
//! detailed timing descriptor. Pure code with no EFI dependency, so a host
//! test can run it against real descriptors (tools/edid-host-test).

/// The preferred size from an EDID base block. The first detailed timing
/// descriptor starts at offset 54; in its 18 bytes the pixel dimensions sit
/// split across nibbles:
/// - horizontal active = byte 2 (low 8 bits) | byte 4 high nibble << 8;
/// - vertical active = byte 5 (low 8 bits) | byte 7 high nibble << 8
///   (byte 6 is vertical blanking, not active).
/// None unless the block is long enough and carries the EDID header.
pub fn preferred(block: &[u8]) -> Option<(u32, u32)> {
    if block.len() < 72 {
        return None;
    }
    if block[..8] != [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00] {
        return None;
    }
    let d = &block[54..72];
    let w = (d[2] as u32) | ((d[4] >> 4) as u32) << 8;
    let h = (d[5] as u32) | ((d[7] >> 4) as u32) << 8;
    (w > 0 && h > 0).then_some((w, h))
}

/// The compositing cap the loader applies: the CPU composite on the Wyse's
/// four Goldmont cores is measured at 1920x1080 (docs/wyse-desktop.md
/// section 3), and every added pixel is blit work on those cores every
/// frame. A larger panel runs a GOP mode the monitor itself scales.
pub fn within_cap((w, h): (u32, u32)) -> bool {
    w <= 1920 && h <= 1200
}

/// The optional screen request the loader reads from the boot partition
/// (`\bramble-screen`, one line `WxH`): the QEMU tests pin 1920x1080 that
/// way, because the no-EDID pick takes the *largest* mode within the cap
/// and the firmware's list also carries 1920x1200. A user who knows a
/// panel's true preferred size the EDID protocols do not expose can pin
/// it the same way. None unless the first line is exactly `WxH` (decimal,
/// a case-insensitive `x`, no zero side, no extra characters).
pub fn screen_request(raw: &[u8]) -> Option<(u32, u32)> {
    let line = raw.split(|&b| b == b'\n' || b == b'\r').next()?;
    let line = line.trim_ascii();
    let x = line.iter().position(|&c| c == b'x' || c == b'X')?;
    let w: u32 = core::str::from_utf8(&line[..x]).ok()?.parse().ok()?;
    let h: u32 = core::str::from_utf8(&line[x + 1..]).ok()?.parse().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(dtd: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 128];
        b[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        b[54..54 + dtd.len()].copy_from_slice(dtd);
        b
    }

    #[test]
    fn full_hd() {
        // A real 1920x1080 RBx2 descriptor (pixel clock 148.5 MHz).
        let dtd = [0x02, 0x3A, 0x80, 0x18, 0x71, 0x38, 0x2D, 0x40, 0x58, 0x2C, 0x45, 0x00, 0x56, 0x50, 0x21, 0x00, 0x00, 0x1E];
        assert_eq!(preferred(&block(&dtd)), Some((1920, 1080)));
        assert!(within_cap((1920, 1080)));
    }

    #[test]
    fn wxga() {
        // 1280x800: hactive 0x500 = byte2 0x00, byte4 high nibble 0x5;
        // vactive 0x320 = byte5 0x20, byte7 high nibble 0x3.
        let dtd = [0x21, 0x0C, 0x00, 0x20, 0x58, 0x20, 0x04, 0x32, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(preferred(&block(&dtd)), Some((1280, 800)));
    }

    #[test]
    fn four_k_over_cap() {
        // 3840x2160: hactive 0xF00, vactive 0x870. The parse reports the
        // panel's true size; the cap refuses it.
        let dtd = [0x00, 0x00, 0x00, 0x20, 0xF0, 0x70, 0x08, 0x87, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(preferred(&block(&dtd)), Some((3840, 2160)));
        assert!(!within_cap((3840, 2160)));
    }

    #[test]
    fn bad_blocks() {
        assert_eq!(preferred(&[0u8; 64]), None); // too short
        let mut b = block(&[0u8; 18]);
        b[0] = 0x01; // header broken
        assert_eq!(preferred(&b), None);
    }

    #[test]
    fn screen_request_parses() {
        assert_eq!(screen_request(b"1920x1080"), Some((1920, 1080)));
        assert_eq!(screen_request(b"1920x1080\n"), Some((1920, 1080)));
        assert_eq!(screen_request(b" 1280X800 \r\nsecond line ignored"), Some((1280, 800)));
        // Bad lines: no separator, non-decimal, a zero side, trailing junk.
        assert_eq!(screen_request(b"1920 1080"), None);
        assert_eq!(screen_request(b"abx1080"), None);
        assert_eq!(screen_request(b"0x1080"), None);
        assert_eq!(screen_request(b"1920x1080 junk"), None);
        assert_eq!(screen_request(&[]), None);
        // The request itself is not the cap: it is checked against the
        // offered modes and within_cap at the use site.
        assert_eq!(screen_request(b"4096x2160"), Some((4096, 2160)));
    }
}
