use super::dtb;

static VIRT: &[u8] = include_bytes!("../data/virt.dtb");
static LAYOUT: &[u8] = include_bytes!("../data/layout.dtb");

#[test]
fn qemu_virt_devices() {
    assert_eq!(dtb::irq_in(VIRT, 0x0900_0000), Some(33));
    assert_eq!(dtb::irq_in(VIRT, 0x0a00_0000), Some(48));
    assert_eq!(dtb::irq_in(VIRT, 0x0a00_0200), Some(49));
    assert_eq!(dtb::irq_in(VIRT, 0x0900_1000), None);
}

#[test]
fn two_cell_bus_with_ranges() {
    assert_eq!(dtb::irq_in(LAYOUT, 0x10_0110_0000), Some(32 + 0x55));
    assert_eq!(dtb::irq_in(LAYOUT, 0x10_0110_0400), None);
}

#[test]
fn one_cell_bus_is_translated() {
    assert_eq!(dtb::irq_in(LAYOUT, 0xfe20_1000), Some(32 + 121));
    assert_eq!(dtb::irq_in(LAYOUT, 0x7e20_1000), None);
}

#[test]
fn only_gic_lines_are_returned() {
    assert_eq!(dtb::irq_in(LAYOUT, 0x10_0120_0000), None);
    assert_eq!(dtb::irq_in(LAYOUT, 0x10_0130_0000), None);
    assert_eq!(dtb::irq_in(LAYOUT, 0x10_0140_0000), Some(16 + 9));
}

#[test]
fn damaged_blobs_are_refused() {
    assert_eq!(dtb::irq_in(&VIRT[..64], 0x0900_0000), None);
    let mut bad = VIRT.to_vec();
    bad[0] ^= 1;
    assert_eq!(dtb::irq_in(&bad, 0x0900_0000), None);
    for cut in [100, 1000, 4000, VIRT.len() - 1] {
        let _ = dtb::irq_in(&VIRT[..cut], 0x0900_0000);
    }
    let mut noisy = LAYOUT.to_vec();
    for i in (64..noisy.len()).step_by(7) {
        noisy[i] ^= 0x5a;
        let _ = dtb::irq_in(&noisy, 0x10_0110_0000);
    }
}

#[test]
fn kept_copy_answers() {
    let mut words = vec![0u64; LAYOUT.len().div_ceil(8)];
    let base = words.as_mut_ptr() as *mut u8;
    unsafe { core::ptr::copy_nonoverlapping(LAYOUT.as_ptr(), base, LAYOUT.len()) };
    assert_eq!(dtb::irq_for_reg(0x10_0110_0000), None);
    assert_eq!(dtb::init(base as u64 + 4), None);
    assert_eq!(dtb::init(base as u64), Some(LAYOUT.len()));
    words.fill(0);
    assert_eq!(dtb::irq_for_reg(0x10_0110_0000), Some(32 + 0x55));
    assert_eq!(dtb::init(base as u64), None);
}

#[test]
fn nodes_are_found_by_compatible() {
    assert_eq!(dtb::find_in(VIRT, |c| c == b"arm,pl011"), Some((&b"arm,pl011"[..], 0x0900_0000)));
    assert_eq!(dtb::find_in(VIRT, |c| c == b"brcm,bcm2835-rng"), None);
    assert!(dtb::find_in(VIRT, |c| c == b"virtio,mmio").is_some_and(|(_, a)| (0x0a00_0000..0x0a00_4000).contains(&a)));
    assert_eq!(dtb::find_in(&VIRT[..64], |c| c == b"arm,pl011"), None);
}
