//! The capability walker and the feature negotiation, against a fake
//! config space and the fake device's register file.

use super::fake;
use super::net::virtio;
use super::net::virtio_pci;
use super::pci::{self, Bar, BarKind, Config, Function, Msix, Pci};
use super::net::virtio_pci::Cap;

/// A 256-byte config space; the `Config` impl ignores the bus/device/function.
pub struct CfgSpace {
    pub bytes: [u8; 256],
}

impl CfgSpace {
    fn new() -> Self {
        Self { bytes: [0; 256] }
    }

    pub fn dword(&mut self, at: u16, v: u32) {
        self.bytes[at as usize..at as usize + 4].copy_from_slice(&v.to_le_bytes());
    }

    pub fn dword_at(&self, at: u16) -> u32 {
        u32::from_le_bytes(self.bytes[at as usize..at as usize + 4].try_into().unwrap())
    }
}

impl Config for CfgSpace {
    fn read32(&self, _bus: u8, _dev: u8, _func: u8, at: u16) -> u32 {
        self.dword_at(at)
    }

    fn write32(&mut self, _bus: u8, _dev: u8, _func: u8, at: u16, v: u32) {
        self.dword(at, v)
    }
}

/// One virtio vendor capability (struct virtio_pci_cap, 4.1.4.1) in the
/// standard PCI capability list: the first dword is id/next/len/cfg_type
/// one byte each, the next is bar/id, then the 32-bit offset and length,
/// and the notify entry adds the 32-bit multiplier.
fn virtio_cap(cfg: &mut CfgSpace, off: u16, next: u32, cfg_type: u8, bar: u8, offset: u32, length: u32, mult: u32) {
    let len = if cfg_type == 2 { 20u32 } else { 16 };
    cfg.dword(off, 0x09 | (next << 8) | (len << 16) | (u32::from(cfg_type) << 24));
    cfg.dword(off + 4, u32::from(bar));
    cfg.dword(off + 8, offset);
    cfg.dword(off + 12, length);
    if cfg_type == 2 {
        cfg.dword(off + 16, mult);
    }
}

/// The full chain: common (0x40), notify (0x50, 20 bytes so the next starts
/// at 0x64), isr (0x64) and device (0x70).
fn virtio_caps(cfg: &mut CfgSpace, common_size: u32) {
    cfg.dword(0x34, 0x40);
    virtio_cap(cfg, 0x40, 0x50, 1, 0, 0, common_size, 0);
    virtio_cap(cfg, 0x50, 0x64, 2, 1, 0, 4, 4);
    virtio_cap(cfg, 0x64, 0x7c, 3, 0, 0x80, 0x80, 0);
    virtio_cap(cfg, 0x7c, 0, 4, 2, 0, 0x100, 0);
}

/// A virtio-net function: common in bar 0, notify in bar 1, device in bar
/// 2, the MSI-X table in bar 3.
fn function(cfg: &CfgSpace, common_bar_size: u64, common_bar_kind: BarKind) -> Function {
    let _ = cfg;
    Function {
        bus: 0,
        dev: 3,
        func: 0,
        vendor: 0x1AF4,
        device: 0x1041,
        class: 0x02,
        subclass: 0x00,
        prog: 0,
        revision: 0,
        header: 0,
        irq_line: 0,
        irq_pin: 1,
        secondary: 0,
        subordinate: 0,
        caps: pci::Caps {
            msi: None,
            msix: Some(Msix {
                offset: 0x90,
                entries: 16,
                table_bar: 3,
                table_offset: 0,
                pending_bar: 3,
                pending_offset: 0x400,
            }),
            pci_express: None,
            power: None,
        },
        bars: [
            Bar { kind: common_bar_kind, addr: 0x4_0000_0000, size: common_bar_size },
            Bar { kind: BarKind::Mem32, addr: 0x4_0000_1000, size: 0x4000 },
            Bar { kind: BarKind::Mem32, addr: 0x4_0000_5000, size: 0x100 },
            Bar { kind: BarKind::Mem64, addr: 0x4_0000_6000, size: 0x200 },
            Bar { kind: BarKind::Absent, addr: 0, size: 0 },
            Bar { kind: BarKind::Absent, addr: 0, size: 0 },
        ],
    }
}

#[test]
fn walk_finds_common_notify_isr_device() {
    let mut cfg = CfgSpace::new();
    virtio_caps(&mut cfg, 0x80);
    let f = function(&cfg, 0x100, BarKind::Mem32);
    let caps = virtio_pci::walk(&f, &cfg).unwrap();
    assert_eq!(caps.common, Cap { bar: 0, offset: 0, length: 0x80, multiplier: 0 });
    assert_eq!(caps.notify, Cap { bar: 1, offset: 0, length: 4, multiplier: 4 });
    assert_eq!(caps.isr, Some(Cap { bar: 0, offset: 0x80, length: 0x80, multiplier: 0 }));
    assert_eq!(caps.device, Cap { bar: 2, offset: 0, length: 0x100, multiplier: 0 });
}

#[test]
fn walk_rejects_a_pointer_outside_the_space() {
    let mut cfg = CfgSpace::new();
    virtio_caps(&mut cfg, 0x80);
    let f = function(&cfg, 0x100, BarKind::Mem32);
    // The first capability below the valid window (below 0x34).
    cfg.dword(0x34, 0x30);
    assert_eq!(virtio_pci::walk(&f, &cfg).unwrap_err(), virtio_pci::WalkError::Pointer(0x30));
    // A next pointer past the end of config space.
    virtio_caps(&mut cfg, 0x80);
    cfg.dword(0x40, 0x09 | (0xFD << 8) | (16 << 16) | (1 << 24));
    assert_eq!(virtio_pci::walk(&f, &cfg).unwrap_err(), virtio_pci::WalkError::Pointer(0xFD));
}

#[test]
fn walk_rejects_a_bad_length() {
    let mut cfg = CfgSpace::new();
    virtio_caps(&mut cfg, 0x80);
    // The common capability is too short for its 16-byte base.
    cfg.dword(0x40, 0x09 | (0x50 << 8) | (5 << 16) | (1 << 24));
    let f = function(&cfg, 0x100, BarKind::Mem32);
    assert_eq!(virtio_pci::walk(&f, &cfg).unwrap_err(), virtio_pci::WalkError::Len(0x40, 5));
}

#[test]
fn walk_rejects_a_window_past_its_bar() {
    let mut cfg = CfgSpace::new();
    virtio_caps(&mut cfg, 0x80);
    let f = function(&cfg, 0x60, BarKind::Mem32); // the bar is smaller than the window
    assert_eq!(
        virtio_pci::walk(&f, &cfg).unwrap_err(),
        virtio_pci::WalkError::BarRange(0, 0, 0x80)
    );
}

#[test]
fn walk_rejects_an_io_bar() {
    let mut cfg = CfgSpace::new();
    virtio_caps(&mut cfg, 0x80);
    let f = function(&cfg, 0x100, BarKind::Io);
    assert_eq!(virtio_pci::walk(&f, &cfg).unwrap_err(), virtio_pci::WalkError::Bar(0));
}

#[test]
fn walk_rejects_a_missing_structure() {
    let mut cfg = CfgSpace::new();
    virtio_caps(&mut cfg, 0x80);
    // The isr's next points to the end, so the device capability is skipped.
    cfg.dword(0x64, 0x09 | (0 << 8) | (16 << 16) | (3 << 24));
    let f = function(&cfg, 0x100, BarKind::Mem32);
    assert_eq!(virtio_pci::walk(&f, &cfg).unwrap_err(), virtio_pci::WalkError::Missing(4));
}

#[test]
fn negotiation_takes_version_1_mq_and_ctrl_vq() {
    let (t, st) = fake::device(2, 2);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    assert!(n.version_1 && n.mac && n.status && n.ctrl_vq && n.mq);
    let s = st.lock().unwrap();
    assert_eq!(s.drv_feats_lo, 0x0043_0020); // MAC | STATUS | CTRL_VQ | MQ
    assert_eq!(s.drv_feats_hi, 1); // VIRTIO_F_VERSION_1
    assert_eq!(s.status, 0x0B); // ACKNOWLEDGE | DRIVER | FEATURES_OK
}

#[test]
fn negotiation_fails_without_version_1() {
    let (t, st) = fake::device(2, 2);
    st.lock().unwrap().dev_feats_hi = 0;
    assert!(virtio::negotiate(t.as_ref()).is_none());
}

#[test]
fn negotiation_fails_when_features_ok_is_not_held() {
    let (t, st) = fake::device(2, 2);
    st.lock().unwrap().refuse_features_ok = true;
    assert!(virtio::negotiate(t.as_ref()).is_none());
}

#[test]
fn pair_count_is_the_minimum_of_offer_and_cores() {
    assert_eq!(virtio::pair_count(0, 4), 1);
    assert_eq!(virtio::pair_count(2, 4), 2);
    assert_eq!(virtio::pair_count(4, 2), 2);
    assert_eq!(virtio::pair_count(8, 0), 1);
}

/// attach() on a bus without a virtio-net function.
#[test]
fn attach_reports_not_found() {
    let mut cfg = CfgSpace::new();
    let list = core::array::from_fn(|i| {
        let mut f = function(&cfg, 0x100, BarKind::Mem32);
        if i == 0 {
            f.vendor = 0x10DE; // a network card with the wrong vendor: not ours
        }
        f
    });
    let devices = Pci { list, count: 1, overflow: false };
    let err = match virtio_pci::attach(&devices, &mut cfg, 2, &|_| None) {
        Ok(_) => panic!("attach should be refused without a virtio-net function"),
        Err(e) => e,
    };
    assert_eq!(err, virtio_pci::Refusal::NotFound);
}

/// 4.1.5.1.2: the device has to be told which of its MSI-X entries carries a
/// configuration change, and the write has to be read back - a device left at the
/// reset value of `NO_VECTOR` sends configuration changes as though MSI-X were not
/// enabled, and this front end has already switched INTx off, so the change is
/// lost rather than delayed. `signal_addrs` and `arm` cover the queue half of the
/// same contract; this is the device half.
#[test]
fn the_config_vector_is_written_and_read_back() {
    let (t, st) = fake::device(2, 2);
    // A device that takes the entry echoes it.
    assert_eq!(virtio::set_config_vector(t.as_ref(), 5), Some((5, 5)));
    let common = st.lock().unwrap().common;
    assert_eq!(u16::from_le_bytes([common[0x10], common[0x11]]), 5, "the write should reach offset 0x10");
    // A device that refuses it answers NO_VECTOR, which the caller has to see.
    st.lock().unwrap().no_vector = true;
    assert_eq!(virtio::set_config_vector(t.as_ref(), 6), Some((6, 0xFFFF)));
    // The virt board's MMIO window has no such register at all, and the driver
    // must not report a vector it never wrote.
    let m = unsafe { crate::mmio::Mmio::new(0) };
    let mmio = virtio::MmioTransport { m, legacy: false };
    assert_eq!(virtio::set_config_vector(&mmio, 1), None);
}

/// 6.8.2: enabling the MSI-X capability is a write to the message-control word at
/// the capability's offset plus two, which is the *upper* half of a dword whose
/// lower half is the capability id and its next pointer. A 32-bit write there
/// would rewrite the capability chain, and one that forgot to merge would drop the
/// read-only table-size field that shares the word. So: half-word access,
/// read-modify-write, neighbours intact.
#[test]
fn enabling_msix_leaves_the_capability_chain_alone() {
    let mut cfg = CfgSpace::new();
    virtio_caps(&mut cfg, 0x80);
    // The MSI-X capability at 0x90: id 0x11, next 0, control 0x4003 (function
    // masked, four entries), and the table offset / BIR dword behind it.
    cfg.dword(0x90, 0x4003_0011);
    cfg.dword(0x94, 0x0000_3003);
    let f = function(&cfg, 0x100, BarKind::Mem32);
    let after = virtio_pci::enable_msix_capability(&f, &mut cfg).expect("the function has MSI-X");
    assert_eq!(after, 0xC003, "enable set, function mask left where it was, entry count preserved");
    let dword = cfg.dword_at(0x90);
    assert_eq!(dword & 0xFFFF, 0x0011, "capability id and next pointer must survive a control write");
    assert_eq!(dword >> 16, 0xC003);
    assert_eq!(cfg.dword_at(0x94), 0x0000_3003, "the table offset / BIR dword is not ours to touch");
}

/// The idle wake decision: `pending` is the flag the interrupt path sets,
/// so it answers now (the interrupt already caused the wake); a quiet
/// device with nothing pending asks for no timer at all, because a virtio
/// ring has no deadline it meets by polling - the used descriptor is
/// announced by the interrupt, and a quiet one is one the stack has fully
/// drained.
#[test]
fn idle_wake_is_event_driven() {
    let now = 1_000_000;
    assert_eq!(virtio::wake(true, true, now), now, "pending wins");
    assert_eq!(virtio::wake(true, false, now), now, "pending beats quiet");
    assert_eq!(virtio::wake(false, false, now), now, "moderation behind a mask keeps coming back");
    assert_eq!(virtio::wake(false, true, now), u64::MAX, "quiet with nothing pending asks for nothing");
}
