//! virtio-net over PCI (OASIS VIRTIO 1.2, 4.1): find the function, walk the
//! vendor capabilities (4.1.4.1), map the common, notify and device-config
//! BARs, negotiate features (4.1.4.3, VIRTIO_F_VERSION_1 required), stand
//! up one queue pair per core with per-queue MSI-X (4.1.5.1.2) and hand
//! the device to the network stack. Pair n's rx and tx vectors go to core
//! n, so each core completes its own pair; without MSI-X the driver
//! reports it and falls back to one pair on the ISR-read path (4.1.4.5).
//!
//! No message ever defaults to a core: the per-queue vectors come from the
//! caller's `message_for` closure, which pairs each queue with the core
//! (and vector) the interrupt layer will service it on.

#![allow(dead_code)]

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

use crate::pci::{self, Config, Function, Message, Pci};
use crate::net::virtio::{self, Layout, Reg, Transport, Width};

/// Red Hat's QEMU/virtio vendor id (4.1.4.1).
pub const VENDOR: u16 = 0x1AF4;
/// virtio-net PCI device ids: modern (1.0 only) and transitional.
pub const DEVICE_MODERN: u16 = 0x1041;
pub const DEVICE_TRANSITIONAL: u16 = 0x1000;
pub const CLASS_NETWORK: u8 = 0x02;
pub const SUBCLASS_ETHERNET: u8 = 0x00;

/// The four vendor capabilities (4.1.4.1), by cfg_type 1..=4: common,
/// notify, ISR, device-specific config.
pub const COMMON: usize = 0;
pub const NOTIFY: usize = 1;
pub const ISR: usize = 2;
pub const DEVICE: usize = 3;

/// One vendor capability, decoded (4.1.4.1): the BAR it names and the
/// window inside it. For the notify BAR, `length` is the bytes a single
/// write covers and `multiplier` the stride between queues (0 meaning 4,
/// per 4.1.4.3); for the rest, `length` is the size of the structure.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cap {
    pub bar: u8,
    pub offset: u32,
    pub length: u32,
    pub multiplier: u32,
}

/// The virtio structures the capability chain named (4.1.4.1): common,
/// notify and device config are mandatory; the ISR is optional, present
/// only when the device exposes one (a device with MSI-X need not).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Caps {
    pub common: Cap,
    pub notify: Cap,
    pub isr: Option<Cap>,
    pub device: Cap,
}

/// Why the capability walk (or its validation) refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WalkError {
    /// The capability pointer left the 256-byte config space.
    Pointer(u16),
    /// A capability's length does not fit its entry or the space.
    Len(u16, u8),
    /// The named window ran out of its BAR.
    BarRange(u8, u32, u32),
    /// A BAR the capability names is absent, not memory, or unassigned.
    Bar(u8),
    /// One of the four structures never showed up in the chain.
    Missing(u8),
}

/// Walk the capability list from 0x34 (4.1.4) and return the four virtio
/// structures, common, notify, ISR and device config, in that order. The
/// virtio structures are vendor-specific capabilities (id 0x09) in the
/// standard PCI capability list, decoded as struct virtio_pci_cap: the
/// first dword holds vndr, next, len and cfg_type, the second holds bar
/// and id, then the 32-bit offset and length, and a final dword with the
/// notification multiplier for the notify entry. Bounded: pointers stay in
/// config space, lengths are sane, and the walk stops after 48 hops. Only
/// the first instance of each cfg_type is kept, as the spec suggests.
pub fn walk(f: &Function, cfg: &dyn Config) -> Result<Caps, WalkError> {
    let mut found: [Option<Cap>; 4] = [None; 4];
    // The capability list pointer is the single byte at config offset 0x34
    // (PCI 6.0 6.4.3); it names the first capability, which sits at a
    // dword-aligned offset in the second half of the header.
    let mut ptr = (cfg.read32(f.bus, f.dev, f.func, 0x34) & 0xFF) as u16 & 0xFC;
    let mut steps = 0;
    while ptr != 0 && steps < 48 {
        steps += 1;
        // Capabilities are dword-aligned on the hardware we target; a
        // pointer outside that, or past the end of config space, is a
        // broken chain.
        if ptr < 0x34 || ptr > 0xFC || ptr & 3 != 0 {
            return Err(WalkError::Pointer(ptr));
        }
        let d0 = cfg.read32(f.bus, f.dev, f.func, ptr);
        let vndr = (d0 & 0xFF) as u8;
        let next = ((d0 >> 8) & 0xFF) as u8;
        let len = ((d0 >> 16) & 0xFF) as u8;
        let cfg_type = ((d0 >> 24) & 0xFF) as u8;
        if vndr == 0x09 {
            // The base virtio_pci_cap is 16 bytes; the notify entry adds a
            // 32-bit multiplier, so it must be at least 20 long.
            let min = if cfg_type == 2 { 20 } else { 16 };
            if len < min || len > 64 || (ptr as usize) + (min as usize) > 0x100 {
                return Err(WalkError::Len(ptr, len));
            }
            if let Some(slot) = (1u8..=4).contains(&cfg_type).then_some(cfg_type as usize - 1) {
                let d1 = cfg.read32(f.bus, f.dev, f.func, ptr + 4);
                let bar = (d1 & 0xFF) as u8;
                if bar > 5 {
                    return Err(WalkError::Bar(bar));
                }
                let offset = cfg.read32(f.bus, f.dev, f.func, ptr + 8);
                let length = cfg.read32(f.bus, f.dev, f.func, ptr + 12);
                let multiplier = if cfg_type == 2 {
                    cfg.read32(f.bus, f.dev, f.func, ptr + 16) & 0xFFFF
                } else {
                    0
                };
                let Some(b) = f.bars.get(bar as usize).filter(|b| b.memory() && b.assigned()) else {
                    return Err(WalkError::Bar(bar));
                };
                if length == 0 || u64::from(offset) + u64::from(length) > b.size {
                    return Err(WalkError::BarRange(bar, offset, length));
                }
                if found[slot].is_none() {
                    found[slot] = Some(Cap { bar, offset, length, multiplier });
                }
            }
        }
        ptr = next as u16;
    }
    let common = found[COMMON].ok_or(WalkError::Missing(1))?;
    let notify = found[NOTIFY].ok_or(WalkError::Missing(2))?;
    let device = found[DEVICE].ok_or(WalkError::Missing(4))?;
    let isr = found[ISR];
    Ok(Caps { common, notify, isr, device })
}

/// What the attach refused, for the boot log.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    /// No virtio-net function in the scan.
    NotFound,
    /// The vendor capability chain is malformed or points out of range.
    Walk(WalkError),
    /// A named BAR could not be mapped.
    Bar,
    /// Feature negotiation failed (no VERSION_1, or FEATURES_OK not held).
    Features,
    /// MSI-X table programming failed.
    Msix,
    /// Queue setup failed (size, allocation, or vector refused).
    Queues,
}

/// The interrupt path a device fell back to when it runs without MSI-X:
/// one pair, and the ISR status register the interrupt handler reads to
/// see what fired (4.1.4.5). `base` is the address of that register, in
/// the BAR the ISR capability named, so the handler needs no transport.
pub struct Isr {
    pub base: usize,
}

impl Isr {
    /// Read the ISR status register; the read clears it (4.1.4.5).
    pub fn read(&self) -> u32 {
        // It is a single byte, so read the byte, not a dword, and leave
        // whatever sits next to it alone.
        unsafe { read_volatile(self.base as *const u8) as u32 }
    }
}

/// The PCI transport: the common config in its BAR (4.1.4.3), the device
/// config in its own BAR (4.1.4.1 type 4), the notify address 4.1.4.4
/// names (notify_base + queue_notify_off * the capability multiplier), and
/// the ISR register (4.1.4.5), a further BAR when the device has one.
pub struct PciTransport {
    pub common: usize,
    pub device: usize,
    pub notify_base: usize,
    pub notify_mult: usize,
    pub isr: usize,
}

impl Transport for PciTransport {
    fn read_w(&self, r: &Reg) -> u32 {
        let a = self.common + r.off;
        unsafe {
            match r.w {
                Width::B => read_volatile(a as *const u8) as u32,
                Width::H => read_volatile(a as *const u16) as u32,
                _ => read_volatile(a as *const u32),
            }
        }
    }
    fn write_w(&self, r: &Reg, v: u32) {
        let a = self.common + r.off;
        unsafe {
            match r.w {
                Width::B => write_volatile(a as *mut u8, v as u8),
                Width::H => write_volatile(a as *mut u16, v as u16),
                _ => write_volatile(a as *mut u32, v),
            }
        }
    }
    fn read64(&self, off: usize) -> u64 {
        // 64-bit fields are two 32-bit halves, low first (4.1.3.1).
        let a = self.common + off;
        let lo = unsafe { read_volatile(a as *const u32) } as u64;
        let hi = unsafe { read_volatile((a + 4) as *const u32) } as u64;
        lo | (hi << 32)
    }
    fn write64(&self, off: usize, v: u64) {
        let a = self.common + off;
        unsafe {
            write_volatile(a as *mut u32, v as u32);
            write_volatile((a + 4) as *mut u32, (v >> 32) as u32);
        }
    }
    fn cfg_read(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.device + off) as *const u32) }
    }
    fn cfg_read16(&self, off: usize) -> u16 {
        unsafe { read_volatile((self.device + off) as *const u16) as u16 }
    }
    fn notify(&self, off: usize, index: u32) {
        // One queue's notify slot is the multiplier wide (4.1.4.4): a
        // 32-bit write when it is >= 4, a 16-bit write when it is 2.
        let a = self.notify_base + off * self.notify_mult;
        unsafe {
            if self.notify_mult >= 4 {
                write_volatile(a as *mut u32, index);
            } else {
                write_volatile(a as *mut u16, index as u16);
            }
        }
    }
    fn isr(&self) -> u32 {
        if self.isr == 0 {
            0
        } else {
            // the read clears it (4.1.4.5)
            unsafe { read_volatile(self.isr as *const u8) as u32 }
        }
    }
    fn layout(&self) -> Layout {
        Layout::pci()
    }
}

/// The physical bases the capabilities name map to (common, notify,
/// device, and the ISR when the device has one), or `None` if a mandatory
/// one is not assigned. The ISR is 0 when absent, not a failure.
fn bar_bases(f: &Function, caps: &Caps) -> Option<(usize, usize, usize, usize)> {
    let common = f.memory_bar(caps.common.bar as usize)? + caps.common.offset as u64;
    let notify = f.memory_bar(caps.notify.bar as usize)? + caps.notify.offset as u64;
    let device = f.memory_bar(caps.device.bar as usize)? + caps.device.offset as u64;
    let isr = caps
        .isr
        .and_then(|c| f.memory_bar(c.bar as usize).map(|b| (b + c.offset as u64) as usize))
        .unwrap_or(0);
    Some((common as usize, notify as usize, device as usize, isr))
}

/// 5.1.4: max_virtqueue_pairs, the u16 at offset 8 of the device config
/// (after the 6-byte MAC, the 1-byte status and a padding byte).
pub fn max_virtqueue_pairs(t: &dyn Transport) -> u16 {
    t.cfg_read16(8)
}

/// Program the MSI-X table for the queues: one vector per queue, the
/// config-change vector last (4.1.5.1.2), each message from `message_for`
/// (which returns `None` when the queue cannot be given an interrupt of
/// its own). The table is mapped from the function's own MSI-X BAR, so no
/// window needs to be passed in. Returns the entry index of every queue,
/// in queue order.
fn msix_vectors(
    f: &Function,
    cfg: &mut dyn Config,
    queues: usize,
    message_for: &impl Fn(u32) -> Option<Message>,
) -> Option<Vec<u32>> {
    let Some(msix) = f.caps.msix else {
        return None;
    };
    // Map the table BAR the MSI-X structure names; pci.rs sizes it.
    let Some((table_addr, _size)) = f.msix_table() else {
        return None;
    };
    // The window is the BAR: `Msix::entry` adds the table's offset itself.
    let mut table = pci::Reg((table_addr - u64::from(msix.table_offset)) as usize);
    // The table must hold a vector per queue plus the config-change one.
    let queues = queues.min((msix.entries.saturating_sub(1) / 2) as usize).max(1);
    let need = 2 * queues + 1;
    let mut messages = Vec::with_capacity(need);
    for q in 0..need {
        let Some(m) = message_for(q as u32) else {
            return None;
        };
        messages.push(m);
    }
    if f.program_msix_entries(cfg, &mut table, 0, &messages) {
        Some((0..(2 * queues) as u32).collect())
    } else {
        None
    }
}

/// Bring the first virtio-net PCI function up as a network device.
/// `message_for` pairs each queue index with the message (core and vector)
/// its interrupt goes to — the last index, after the last queue, is the
/// config-change vector (4.1.5.1.2). `cores` bounds how many pairs to stand
/// up. Without MSI-X the driver reports it and falls back to one pair on
/// the ISR-read path (4.1.4.5), returned as the second item.
pub fn attach(
    devices: &Pci,
    cfg: &mut dyn Config,
    cores: usize,
    message_for: &impl Fn(u32) -> Option<Message>,
) -> Result<(Box<dyn super::Device>, Option<Isr>), Refusal> {
    let Some(f) = devices.find_where(|f| {
        f.vendor == VENDOR
            && (f.device == DEVICE_MODERN || f.device == DEVICE_TRANSITIONAL)
            && f.class == CLASS_NETWORK
            && f.subclass == SUBCLASS_ETHERNET
    }) else {
        return Err(Refusal::NotFound);
    };
    let caps = walk(f, cfg).map_err(Refusal::Walk)?;
    let (common, notify, device, isr) = bar_bases(f, &caps).ok_or(Refusal::Bar)?;
    f.enable(cfg, true, false, true);
    f.disable_intx(cfg);
    // The stride between the queue addresses the notify BAR serves
    // (4.1.4.4); 0 means 4.
    let mult = caps.notify.multiplier;
    let t = PciTransport {
        common,
        device,
        notify_base: notify,
        notify_mult: if mult == 0 { 4 } else { mult as usize },
        isr,
    };
    let n = virtio::negotiate(&t).ok_or(Refusal::Features)?;
    let max_pairs = if n.mq && n.ctrl_vq { max_virtqueue_pairs(&t) } else { 1 };
    let want = virtio::pair_count(max_pairs, cores);
    let (pairs, vectors) = match msix_vectors(f, cfg, want, message_for) {
        Some(v) => (v.len() / 2, Some(v)),
        None => {
            if f.caps.msix.is_some() {
                crate::println!("net: virtio-net-pci without MSI-X: one pair, ISR path (4.1.4.5)");
            }
            (1, None)
        }
    };
    let Some(dev) = virtio::complete(Box::new(t), &n, String::from("eth0"), pairs, vectors.as_deref()) else {
        return Err(Refusal::Queues);
    };
    let isr = if vectors.is_none() && isr != 0 { Some(Isr { base: isr }) } else { None };
    Ok((dev, isr))
}
