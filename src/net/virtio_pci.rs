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

use crate::pci::{self, Config, Function, Message, Mmio, Pci};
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
        if !(0x34..=0xFC).contains(&ptr) || ptr & 3 != 0 {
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

/// What the interrupt setup looks like from the device's side, read back after
/// the table was written, for the boot line. This is the permanent half of the
/// MSI-X diagnosis: not a debug print that comes and goes with a patch, but the
/// three numbers that say whether the messages this driver believes it programmed
/// are the messages the function will actually send.
#[derive(Clone, Copy, Debug)]
pub struct MsiReadback {
    /// The function's MSI-X message-control word as it reads now: bit 15 enable,
    /// bit 14 function mask (6.8.2). Read-only bits included, because the
    /// entry count lives in the same dword.
    pub control: u16,
    /// Table entries that read back with the address and data they were given,
    /// out of the entries the driver wrote.
    pub entries: usize,
    /// The entries the driver wrote.
    pub written: usize,
    /// The config-change vector written and the value that came back (4.1.5.1.2),
    /// `None` when there was no register to write.
    pub config: Option<(u32, u32)>,
}

impl MsiReadback {
    /// The tail of the boot line. `NO_VECTOR` back for the config entry means the
    /// device refused it, which the line says in the same words as the number.
    pub fn text(&self) -> String {
        let mut s = alloc::format!(
            "read back ctrl {:#06x}, table {}/{}",
            self.control,
            self.entries,
            self.written
        );
        if let Some((w, r)) = self.config {
            // NO_VECTOR back means the device refused the config vector;
            // a read-back equal to what was written is an accept; anything
            // else is reported as the value that came back.
            if r == 0xFFFF {
                let text = alloc::format!(", config vector {w} refused");
                s.push_str(&text);
            } else if w == r {
                let text = alloc::format!(", config vector {w}");
                s.push_str(&text);
            } else {
                let text = alloc::format!(", config vector {w} read back {r:#06x}");
                s.push_str(&text);
            }
        }
        if self.control & pci::MSIX_ENABLE == 0 {
            s.push_str(", MSI-X NOT ENABLED");
        }
        s
    }
}

/// Switch the MSI-X capability on without touching the function mask, and say
/// what the control word reads afterwards. 6.8.2 asks for the capability to be
/// enabled before the table is programmed, and the public surface of pci.rs only
/// sets the bit as the last act of writing an entry, so the order is not
/// reachable from a driver today. Same bracketed read-modify-write pci.rs uses
/// internally, over its public `Guard` and `Config`; it belongs beside the rest
/// of the capability and will move there the moment one is offered.
pub(crate) fn enable_msix_capability(f: &Function, cfg: &mut dyn Config) -> Option<u16> {
    let msix = f.caps.msix?;
    let at = u16::from(msix.offset) + 2;
    let mut guard = pci::Guard::acquire(cfg);
    let control = guard.config().read16(f.bus, f.dev, f.func, at);
    guard.config().write16(f.bus, f.dev, f.func, at, control | pci::MSIX_ENABLE);
    Some(guard.config().read16(f.bus, f.dev, f.func, at))
}

/// Program the MSI-X table for the queues: one vector per queue, the
/// config-change vector last (4.1.5.1.2), each message from `message_for`
/// (which returns `None` when the queue cannot be given an interrupt of
/// its own). The table is mapped from the function's own MSI-X BAR, so no
/// window needs to be passed in. Returns the entry index of every queue,
/// in queue order, and what the function says about them afterwards.
fn msix_vectors(
    f: &Function,
    cfg: &mut dyn Config,
    queues: usize,
    message_for: &impl Fn(u32) -> Option<Message>,
) -> Option<(Vec<u32>, MsiReadback)> {
    let msix = f.caps.msix?;
    // Map the table BAR the MSI-X structure names; pci.rs sizes it.
    let (table_addr, _size) = f.msix_table()?;
    // The window is the BAR: `Msix::entry` adds the table's offset itself.
    let mut table = pci::Reg((table_addr - u64::from(msix.table_offset)) as usize);
    // The table must hold a vector per queue plus the config-change one.
    let queues = queues.min((msix.entries.saturating_sub(1) / 2) as usize).max(1);
    let need = 2 * queues + 1;
    let mut messages = Vec::with_capacity(need);
    for q in 0..need {
        messages.push(message_for(q as u32)?);
    }
    // The list carries the config-change vector as its last entry, so the driver
    // can name it: 4.1.5.1.2 makes a config interrupt without one behave as if the
    // device had no MSI-X at all, and 4.1.5.3 says the driver must say which
    // vector it wants rather than leave the reset value of NO_VECTOR.
    //
    // The order here is the one 6.8.2 asks for: mask the function, enable the
    // capability, then write the table, and let `program_msix_entries` lift the
    // mask in its own bracketed write at the end. Masking first is what makes the
    // window in which the entries are half-written unable to produce a message at
    // all - the reset state of a vector control word is masked, but firmware has
    // been in this table before us, and on the Wyse that is the normal case
    // rather than the exception.
    if !f.set_msix_function_mask(cfg, true) {
        return None;
    }
    enable_msix_capability(f, cfg)?;
    let programmed = f.program_msix_entries(cfg, &mut table, 0, &messages);
    // Read the control word back whatever happened, so a failed attach still says
    // what state the capability is in on the line that reports the failure.
    let control = cfg.read16(f.bus, f.dev, f.func, u16::from(msix.offset) + 2);
    if !programmed {
        // Put the function back the way it was found. INTx is already off by now,
        // so a function left function-masked would be deaf in both directions,
        // and the fallback line would be a lie.
        f.set_msix_function_mask(cfg, false);
        return None;
    }
    // What the table says now, entry by entry: an address or data word that did
    // not land is a table BAR that is not the one the capability names, which is
    // how the first xHCI-over-PCI run lost its interrupts - the window was opened
    // at the table rather than the BAR, so every write went 0x3000 too far.
    let mut entries = 0;
    for (n, m) in messages.iter().enumerate() {
        let at = msix.entry(n);
        let address = u64::from(table.read32(at)) | (u64::from(table.read32(at + 4)) << 32);
        if address == m.address && table.read32(at + 8) == m.data {
            entries += 1;
        }
    }
    let readback = MsiReadback { control, entries, written: messages.len(), config: None };
    // An entry count short of the messages means the window is not the table this
    // capability points at. Saying so is better than attaching a card whose
    // interrupts go nowhere.
    if entries != messages.len() {
        crate::println!("net: virtio-net {:02x}:{:02x}.{} MSI-X table read back {}/{} entries", f.bus, f.dev, f.func, entries, messages.len());
    }
    Some(((0..need as u32).collect(), readback))
}

/// What `attach` hands back: the ready device, and — when the transport exposes
/// them — the ISR register (the no-MSI-X fallback) and the MSI-X readback for
/// the boot line. Ungated so the alias stays in scope wherever `attach` is
/// compiled, host test build included.
type Attach = (Box<dyn super::Device>, Option<Isr>, Option<MsiReadback>);

/// Bring the first virtio-net PCI function up as a network device.
/// `message_for` pairs each queue index with the message (core and vector)
/// its interrupt goes to — the last index, after the last queue, is the
/// config-change vector (4.1.5.1.2). `cores` bounds how many pairs to stand
/// up. Without MSI-X the driver reports it and falls back to one pair on
/// the ISR-read path (4.1.4.5), returned as the second item, with nothing to
/// read back as the third.
pub fn attach(
    devices: &Pci,
    cfg: &mut dyn Config,
    cores: usize,
    message_for: &impl Fn(u32) -> Option<Message>,
) -> Result<Attach, Refusal> {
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
        Some((v, rb)) => {
            // 4.1.5.1.2: the last entry is the device's own, and it has to be named
            // in the common config before DRIVER_OK or the configuration interrupt
            // goes where nothing is listening. Done here rather than in `complete`,
            // because the transport is still in hand - and the answer belongs on the
            // boot line, which is the front end's business.
            let config = v.last().copied().and_then(|vec| virtio::set_config_vector(&t, vec));
            (v.len() / 2, Some((v, MsiReadback { config, ..rb })))
        }
        None => {
            if f.caps.msix.is_some() {
                crate::println!("net: virtio-net-pci without MSI-X: one pair, ISR path (4.1.4.5)");
            }
            (1, None)
        }
    };
    // Split into the list `complete` wants and the numbers the caller prints.
    let (vectors, readback) = match &vectors {
        Some((v, rb)) => (Some(v.clone()), Some(*rb)),
        None => (None, None),
    };
    let Some(dev) = virtio::complete(Box::new(t), &n, String::from("eth0"), pairs, vectors.as_deref()) else {
        return Err(Refusal::Queues);
    };
    let isr = if vectors.is_none() && isr != 0 { Some(Isr { base: isr }) } else { None };
    Ok((dev, isr, readback))
}
// ---------------------------------------------------------------------------
// The kernel side: what `net::init_pci` calls.
//
// Above this line the front end is a function of its arguments, which is what
// lets tools/pcifront-host run it against fake config space. Below it is the
// part that needs a machine: the table `pci::init` scanned, the vectors
// `irq::x86` hands out, and the handler each queue's vector runs.
//
// Costs, named. Receive is interrupt-driven, and the interrupt is the only
// thing that moves a frame: the handler takes four atomics and sends one kick,
// and the rings are harvested by the core that runs the stack's poll, which the
// kick wakes. Nothing polls a ring on a timer. The vectors go to
// `irq::x86::pick_core`, which weights core 0 at two messages against every
// other core, so on a board with work elsewhere this driver's interrupts do not
// land on core 0. A pass of `net::poll` with nothing pending costs one used-index
// read per queue, which is the whole idle load.
//
// The handler does not enter the stack. Taking the stack's lock from an interrupt
// would put an allocation and a routing decision on the interrupt path, and the
// frames would still have to wait for the run loop; so it records that a queue
// has work, wakes the run loop, and leaves. The device's own suppression (the
// used-event index, 2.6.7.1) is what keeps this to one interrupt per batch: the
// driver republishes the index as it refills, so a device with nowhere to write
// stops raising rather than the driver masking.
// ---------------------------------------------------------------------------

#[cfg(target_os = "none")]
use crate::irq::x86::Handler;
#[cfg(target_os = "none")]
use crate::pci::Claim;
#[cfg(target_os = "none")]
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Per-NIC state the interrupt path touches: what arrived, and the bit that says
/// a queue holds frames the run loop has not taken. Bounded at four, more
/// Ethernet controllers than any board in the plan carries; the fifth function is
/// left alone and says so at boot.
/// The DMA pool the rings and buffers come out of, in the kernel image's own
/// `bss`, page aligned because the descriptors must be and because the allocator
/// hands out page-aligned runs. 2 MiB, the same size the Pi's pool is: two queue
/// pairs of 256 descriptors with 1600-byte buffers is a little over 1 MiB, and a
/// device with four pairs would want the rest.
///
/// It is not zeroed for free. The image is loaded by a boot path that copies the
/// file's bytes and does not clear what the file does not carry, so `attach_all`
/// writes the zeros itself: 2 MiB of stores, about a millisecond on Goldmont, once
/// per boot, and afterwards `dma::usage()` says what the cards took out of it.
#[cfg(target_os = "none")]
#[repr(C, align(4096))]
struct Pool(core::cell::UnsafeCell<[u8; crate::dma::POOL_SIZE as usize]>);

/// All zero, so all of it in `.bss`: nothing in the file on the stick. Written
/// through the cell by one core at a time - `install_pool` before any card is
/// attached, `dma::alloc` afterwards, which takes its own lock.
#[cfg(target_os = "none")]
static DMA_POOL: Pool = Pool(core::cell::UnsafeCell::new([0; crate::dma::POOL_SIZE as usize]));

#[cfg(target_os = "none")]
unsafe impl Sync for Pool {}

/// Hand the pool to `crate::dma`, once, before any ring is asked for. Without
/// this the allocator there returns `None` for everything, and the front end's
/// refusal - "queues could not be set up" - is the only hint anyone gets.
#[cfg(target_os = "none")]
fn install_pool() {
    use core::sync::atomic::{AtomicBool, Ordering};
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::AcqRel) {
        return;
    }
    let base = DMA_POOL.0.get();
    // `base` points at the whole array, and write_bytes counts in units of the
    // pointee: passing it uncast zeroed POOL_SIZE copies of the 2 MiB pool, ran
    // through the rest of the kernel image and wiped the live page tables (every
    // boot reset right after the sata line, 13 Dec). Cast to bytes first.
    unsafe { core::ptr::write_bytes(base.cast::<u8>(), 0, crate::dma::POOL_SIZE as usize) };
    // Physical equals virtual here, and the kernel's identity map covers its own
    // image, so the address the linker gave is the address the card must be given.
    crate::dma::set_pool(base as u64, base as u64 + crate::dma::POOL_SIZE);
}

#[cfg(target_os = "none")]
mod nic_state {
    use super::*;

    pub const NICS: usize = 4;

    /// Interrupts taken per NIC, and the count of NICs attached: the one number
    /// the boot line and the shell both want.
    static IRQ: [AtomicU64; NICS] = [const { AtomicU64::new(0) }; NICS];
    /// Bit per queue index that ever fired: a device with four pairs that only
    /// raised queue 0 says so here.
    static QUEUES: [AtomicU32; NICS] = [const { AtomicU32::new(0) }; NICS];
    /// The cores that ran each NIC's handler, as a mask, which is the number that
    /// separates "the vector was never written" from "it was written and the core
    /// it names never took it".
    static CORES: [AtomicU32; NICS] = [const { AtomicU32::new(0) }; NICS];
    /// One bit per NIC: a frame is waiting that no one has taken.
    static PENDING: AtomicU64 = AtomicU64::new(0);
    /// Queues whose interrupt acknowledge is installed, per NIC. Sixteen is far
    /// more than any device here announces; anything past it simply is not
    /// armed, and the interrupt still counts - which is what a zero in the queue
    /// mask would have said the honest way.
    pub const QUEUES_PER_NIC: usize = 16;
    static SIG0: [AtomicUsize; NICS * QUEUES_PER_NIC] = [const { AtomicUsize::new(0) }; NICS * QUEUES_PER_NIC];
    static SIG1: [AtomicUsize; NICS * QUEUES_PER_NIC] = [const { AtomicUsize::new(0) }; NICS * QUEUES_PER_NIC];
    static SIG2: [AtomicUsize; NICS * QUEUES_PER_NIC] = [const { AtomicUsize::new(0) }; NICS * QUEUES_PER_NIC];
    static SIG3: [AtomicUsize; NICS * QUEUES_PER_NIC] = [const { AtomicUsize::new(0) }; NICS * QUEUES_PER_NIC];

    /// When the oldest message that no drain pass has served yet arrived, per NIC,
    /// zero when nothing is waiting. Only the first message of a burst stamps it, so
    /// the number the sample line prints is how long a frame sat between the device
    /// saying "there is one" and the pass that took it - the difference between a
    /// receive path that is interrupt-driven and one that is really timer-driven.
    static WAITED_AT: [AtomicU64; NICS] = [const { AtomicU64::new(0) }; NICS];

    /// Received frames by EtherType, plus the ones the device reported shorter
    /// than its own header. Lives here because it is the only answer to "the card
    /// took eight frames and the client saw none of them": it says whether the
    /// frames stopped at the driver, arrived as something unexpected, or reached
    /// the stack and were dropped above it. Five counters, one add per frame.
    static ET: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

    /// Slots filled by `attach_all`.
    static COUNT: AtomicUsize = AtomicUsize::new(0);

    pub fn claim_slot() -> Option<usize> {
        let n = COUNT.load(Ordering::Acquire);
        (n < NICS).then(|| {
            COUNT.store(n + 1, Ordering::Release);
            n
        })
    }

    /// Record an interrupt, and say whether this is the first one since the run
    /// loop was last kicked - which is the only case worth an IPI for.
    pub fn note(nic: usize, queue: u32, core: usize) -> bool {
        if let (Some(irq), Some(q), Some(c)) = (IRQ.get(nic), QUEUES.get(nic), CORES.get(nic)) {
            irq.fetch_add(1, Ordering::Relaxed);
            q.fetch_or(1u32 << queue.min(31), Ordering::Relaxed);
            c.fetch_or(1u32 << core.min(31), Ordering::Relaxed);
        }
        PENDING.fetch_or(1u64 << nic.min(63), Ordering::Relaxed) & (1u64 << nic.min(63)) == 0
    }

    /// Record when the message that first flagged this NIC pending arrived.
    pub fn stamp(nic: usize, now: u64) {
        if let Some(a) = WAITED_AT.get(nic) {
            a.store(now, Ordering::Relaxed);
        }
    }

    /// Take the waiting timestamp, if a message is unserved.
    pub fn waited(nic: usize) -> Option<u64> {
        match WAITED_AT.get(nic) {
            Some(a) => match a.swap(0, Ordering::Relaxed) {
                0 => None,
                at => Some(at),
            },
            None => None,
        }
    }

    pub fn pending(nic: usize) -> bool {
        PENDING.load(Ordering::Relaxed) >> nic.min(63) & 1 != 0
    }

    pub fn clear(nic: usize) {
        PENDING.fetch_and(!(1u64 << nic.min(63)), Ordering::Relaxed);
        if let Some(a) = WAITED_AT.get(nic) {
            a.store(0, Ordering::Relaxed);
        }
    }

    /// Interrupts, the queue mask and the core mask of one NIC.
    pub fn read(nic: usize) -> (u64, u32, u32) {
        match (IRQ.get(nic), QUEUES.get(nic), CORES.get(nic)) {
            (Some(a), Some(b), Some(c)) => (a.load(Ordering::Relaxed), b.load(Ordering::Relaxed), c.load(Ordering::Relaxed)),
            _ => (0, 0, 0),
        }
    }

    pub fn count() -> usize {
        COUNT.load(Ordering::Acquire)
    }

    /// Where each queue's interrupt is acknowledged, four words per queue: the
    /// available ring's flags, its `used_event`, the used ring's `idx`, and a
    /// one when the three are real. The handler has a `(nic, queue)` cookie and a
    /// function pointer, and the driver is behind the stack's lock, so this table
    /// is the only route from the message to the device's own memory.
    pub fn set_sig(nic: usize, queue: usize, addrs: (usize, usize, usize)) {
        let i = nic * QUEUES_PER_NIC + queue;
        if let (Some(a), Some(b), Some(c), Some(v)) = (SIG0.get(i), SIG1.get(i), SIG2.get(i), SIG3.get(i)) {
            a.store(addrs.0, Ordering::Relaxed);
            b.store(addrs.1, Ordering::Relaxed);
            c.store(addrs.2, Ordering::Relaxed);
            v.store(1, Ordering::Relaxed);
        }
    }

    /// Sort one received frame into the EtherType buckets and say what it was.
    pub fn frame_kind(frame: &[u8]) -> usize {
        let et = if frame.len() >= 14 { u16::from_be_bytes([frame[12], frame[13]]) } else { 0 };
        let n = match et {
            0x0800 => 0,
            0x86dd => 1,
            0x0806 => 2,
            _ if frame.len() < 14 => 4,
            _ => 3,
        };
        if let Some(c) = ET.get(n) {
            c.fetch_add(1, Ordering::Relaxed);
        }
        n
    }

    /// The EtherType buckets, in order: IPv4, IPv6, ARP, other, too short.
    pub fn et_counts() -> [u64; 5] {
        let mut out = [0u64; 5];
        for (slot, c) in out.iter_mut().zip(ET.iter()) {
            *slot = c.load(Ordering::Relaxed);
        }
        out
    }

    pub fn sig(nic: usize, queue: usize) -> Option<(usize, usize, usize)> {
        let i = nic * QUEUES_PER_NIC + queue;
        match (SIG0.get(i), SIG1.get(i), SIG2.get(i), SIG3.get(i)) {
            (Some(a), Some(b), Some(c), Some(v)) if v.load(Ordering::Relaxed) == 1 => {
                Some((a.load(Ordering::Relaxed), b.load(Ordering::Relaxed), c.load(Ordering::Relaxed)))
            }
            _ => None,
        }
    }
}

/// What a vector's cookie carries: the attached NIC and the queue whose ring the
/// message reports. Both fit in the `usize` that travels through a function
/// pointer, and the handler needs nothing else.
#[cfg(target_os = "none")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueId {
    pub nic: usize,
    pub queue: u32,
}

#[cfg(target_os = "none")]
impl QueueId {
    pub const fn pack(self) -> usize {
        self.nic << 8 | self.queue as usize
    }

    pub const fn unpack(v: usize) -> QueueId {
        QueueId { nic: (v >> 8) & 0xFF, queue: (v & 0xFF) as u32 }
    }
}

/// How often the sample line is printed, in microseconds, and its tick equivalent.
///
/// Ten seconds, and the line goes to the log rather than the console: see
/// [`PciNic::sample`], where the reason is that a Wyse console is a 16550 written
/// one byte at a time at roughly 87 us a byte, so a 273-byte line is about 24 ms of
/// core 0 - and at one line per ten seconds that is a quarter of a percent of the
/// boot core spent transcribing a number nobody is watching, forever, on an idle
/// machine.
#[cfg(target_os = "none")]
const SAMPLE_US: u64 = 10_000_000;


/// `SAMPLE_US` in timer ticks, once, rather than on every sample.
#[cfg(target_os = "none")]
static SAMPLE_TICKS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// TCP segments printed with their window, by the front end, in each direction, per
/// boot. Zero turns the trace off. It is bounded because a boot that misbehaves
/// must not fill a serial console, and it exists because a transfer that times out
/// is a flow-control question before it is a driver question: the two numbers that
/// settle which - the advertised window and the payload the peer actually sent -
/// are in the headers, and nothing else on this box can see them.
#[cfg(target_os = "none")]
const FLOW_TRACE: usize = 40;

#[cfg(target_os = "none")]
impl PciNic {
    /// One line every `SAMPLE_US` of polled time saying what the interrupt path did
    /// in that window: the number of messages, the frames that came with them, and
    /// which cores answered. It exists because "is this card interrupt-driven or is
    /// something polling it" is otherwise unfalsifiable from a serial console, and
    /// it is the measurement the plan asks for. Cost: one print per window and one
    /// wake scheduled for it - at ten seconds, a rounding error against a link that
    /// carries a megabit.
    /// One `flow` line per TCP segment, in or out, from the header the card just
    /// handled. Nothing outside the driver sees both directions of every segment.
    fn flow_line(&mut self, dir: &str, f: &[u8]) {
        let spent = if dir == "rx" { self.flow_rx } else { self.flow_tx };
        if spent >= FLOW_TRACE || f.len() < 34 || u16::from_be_bytes([f[12], f[13]]) != 0x0800 {
            return;
        }
        let ihl = (f[14] & 0x0f) as usize * 4;
        if ihl < 20 || f[23] != 6 || f.len() < 14 + ihl + 20 {
            return;
        }
        let l4 = 14 + ihl;
        let off = (f[l4 + 12] >> 4) as usize * 4;
        if off < 20 {
            return;
        }
        let ip_len = u16::from_be_bytes([f[16], f[17]]) as usize;
        let payload = ip_len.saturating_sub(ihl + off);
        let (sp, dp) = (
            u16::from_be_bytes([f[l4], f[l4 + 1]]),
            u16::from_be_bytes([f[l4 + 2], f[l4 + 3]]),
        );
        let (seq, ack) = (
            u32::from_be_bytes([f[l4 + 4], f[l4 + 5], f[l4 + 6], f[l4 + 7]]),
            u32::from_be_bytes([f[l4 + 8], f[l4 + 9], f[l4 + 10], f[l4 + 11]]),
        );
        let (flags, win) = (f[l4 + 13], u16::from_be_bytes([f[l4 + 14], f[l4 + 15]]));
        if dir == "rx" {
            self.flow_rx += 1;
        } else {
            self.flow_tx += 1;
        }
        crate::println!(
            "net: {} {} tcp {}->{} f{:02x} win {} len {} seq {} ack {}",
            self.name, dir, sp, dp, flags, win, payload, seq, ack
        );
    }

    /// One window of the interrupt-path instrument: messages, frames, drains, and
    /// the latencies, in a line.
    ///
    /// Two rules keep this from being part of the load it measures. It is skipped
    /// when the window moved nothing at all - no message, no frame, nothing behind
    /// a mask - because on an idle link that line is a hundred-odd bytes of "no
    /// change" and the interesting thing about an idle machine is that it stays
    /// idle. And the first line goes to the console and every one after it to the
    /// log: a booted machine's boot-time evidence is worth printing once, while a
    /// recurring console line costs a polled 16550 about 87 us per byte, which at
    /// 273 bytes and ten seconds is about 24 ms of core 0 per report, every ten
    /// seconds, forever.
    fn sample(&mut self, now: u64) {
        if SAMPLE_US == 0 || now < self.next_sample {
            return;
        }
        self.next_sample = now.saturating_add(SAMPLE_TICKS.load(Ordering::Relaxed).max(1));
        let (irq, _, cores) = nic_state::read(self.slot);
        let et = nic_state::et_counts();
        let (irqs, frames) = (irq - self.last_irq, self.last_frames - self.frames);
        let masked = virtio::masked_behind();
        let masked_behind = masked - self.last_masked;
        let d = virtio::drain();
        let (passes, short_passes) = (
            self.passes.max(d.passes) - self.last_passes,
            self.short_passes.max(d.short) - self.last_short_passes,
        );
        self.last_irq = irq;
        self.frames = self.last_frames;
        self.last_masked = masked;
        self.passes = d.passes;
        self.short_passes = d.short;
        self.last_passes = self.passes;
        self.last_short_passes = self.short_passes;
        let pass_max = self.pass_max_w.max(d.frames_max);
        self.pass_max_w = 0;
        let line = alloc::format!(
            "net: {} {} irq(s), {} frame(s) in {} s (total {} irq, {} frame, {} behind mask), cores {:#x}, v4 {} v6 {} arp {} other {} short {}, pass {} max {} short {} pend {} buf {}, irq->pass n{} avg{:.1} max{:.1}ms, ack n{} avg{:.1} max{:.1}ms, gap n{} avg{:.1} max{:.1}ms big {} out-win {} peer-win {}",
            self.name,
            irqs,
            frames,
            SAMPLE_US / 1_000_000,
            irq,
            self.frames,
            masked_behind,
            cores,
            et[0],
            et[1],
            et[2],
            et[3],
            et[4],
            passes,
            pass_max,
            short_passes,
            d.pending_max,
            d.posted_min,
            self.lag_n,
            us(self.lag_sum, self.lag_n),
            us(self.lag_max, 1),
            self.ack_n,
            us(self.ack_sum, self.ack_n),
            us(self.ack_max, 1),
            self.gap_n,
            us(self.gap_sum, self.gap_n),
            us(self.gap_max, 1),
            self.gap_big,
            self.win_min,
            self.win_peer_min,
        );
        let moved = irqs != 0 || frames != 0 || masked_behind != 0 || passes != 0 || short_passes != 0;
        if moved {
            self.samples += 1;
            // Every sample line to the kernel log. The first one used to go to
            // the console as boot evidence; on a polled 16550 a line like this
            // costs the boot core a few milliseconds of transcription, and the
            // log keeps it just as well while an idle link prints nothing at
            // all, which is the report an idle link has to make.
            crate::console::log_line(&line);
        }
        self.lag_n = 0;
        self.lag_sum = 0;
        self.lag_max = 0;
        self.ack_n = 0;
        self.ack_sum = 0;
        self.ack_max = 0;
        self.gap_n = 0;
        self.gap_sum = 0;
        self.gap_max = 0;
        self.gap_big = 0;
        self.win_min = 0xFFFF;
        self.win_peer_min = 0xFFFF;
    }
}

/// Ticks as milliseconds, averaged over `n` samples where that is meaningful.
#[cfg(target_os = "none")]
fn us(ticks: u64, n: u64) -> f64 {
    let per = ticks.checked_div(n).unwrap_or(0);
    crate::timer::ticks_to_us(per) as f64 / 1000.0
}

/// Which core to kick when a frame arrives: the one that ran `poll` last, which
/// is the one that will run it next. `usize::MAX` until the first poll, where the
/// handler falls back to `wake_main` and the message goes to core 0 - correct but
/// for the wrong core, and it costs one line in the log to see which it was.
#[cfg(target_os = "none")]
static KICK: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Where the ISR status register of a device without MSI-X lives, so the handler
/// can clear it: the read clears (4.1.4.5), and nothing else may read it.
#[cfg(target_os = "none")]
static SHARED_ISR: [AtomicUsize; nic_state::NICS] = [const { AtomicUsize::new(0) }; nic_state::NICS];

/// The handler every vector programmed here points at. It runs on the core the
/// message names with that core's interrupts masked, so it cannot be reentered and
/// must not be slow. Four things: for a device sharing one INTx line, read the ISR
/// to see whether it was ours and to acknowledge it; count the interrupt against
/// the queue and the core; say that a frame is waiting; wake the run loop.
#[cfg(target_os = "none")]
pub fn on_interrupt(cookie: usize) {
    let id = QueueId::unpack(cookie);
    let isr = SHARED_ISR.get(id.nic).map(|a| a.load(Ordering::Relaxed)).unwrap_or(0);
    if isr != 0 {
        // One byte read, which is the acknowledgement. A spurious one - config
        // change, bit 2 - still counts, because the answer to it is the poll the
        // wake causes.
        if unsafe { core::ptr::read_volatile(isr as *const u8) } & 0x1 == 0 {
            return;
        }
    }
    // Acknowledge the queue before anything else, so a message that is on its way
    // cannot be attributed to a buffer nobody has taken: see `virtio::arm`. Only
    // receive queues need it - a transmit completion has no event to re-arm, and
    // the ring is reclaimed on the next poll anyway.
    if let Some(addrs) = (id.queue & 1 == 0).then_some(()).and_then(|()| nic_state::sig(id.nic, id.queue as usize)) {
        virtio::arm(addrs);
    }
    // Only the first frame of a burst kicks: the bit says whether the run loop was
    // already told, and an interrupt that finds it told has nothing to add. The
    // core woken is the one that drains the rings, not whoever happens to be
    // core 0.
    let first = nic_state::note(id.nic, id.queue, crate::cpu::core_id());
    if first {
        // One TSC read in the handler, and it is the only way to answer whether the
        // drain is prompt: everything above the driver can count frames, but only
        // this says how long the oldest unserved message waited for a pass.
        nic_state::stamp(id.nic, crate::timer::now());
    }
    if first {
        match KICK.load(Ordering::Relaxed) {
            usize::MAX => crate::irq::wake_main(),
            core => {
                let _ = crate::irq::x86::wake(core);
            }
        }
    }
}

/// The counters a device's interrupt path feeds, for `net:` boot lines and the
/// shell: interrupts, the queues that raised, and the cores that answered.
#[cfg(target_os = "none")]
pub fn interrupts(nic: usize) -> (u64, u32, u32) {
    nic_state::read(nic)
}

/// The device as the stack sees it: the virtio driver underneath, and the
/// interrupt state on top. The state is what makes receive interrupt-driven with
/// this stack's pull interface - a queue with a frame in it reports itself not
/// quiet and due now, so the run loop's next pass takes it and its idle deadline
/// does not wait for a timer.
#[cfg(target_os = "none")]
pub struct PciNic {
    slot: usize,
    inner: Box<dyn super::Device>,
    /// Kept for the sample line: the stack's own `name` is behind its lock.
    name: String,
    frames: u64,
    last_frames: u64,
    /// Frames taken since the last `poll`, and the pass totals behind the sample
    /// line's `pass`/`max`/`short`/`pend` fields.
    pass_frames: u64,
    passes: u64,
    last_passes: u64,
    short_passes: u64,
    last_short_passes: u64,
    pass_max_w: u64,
    /// Interrupt-to-drain latency, and inbound-data-to-ACK-out latency, accumulated
    /// per sample window: count, total ticks, worst. The first answers "is receive
    /// prompt", the second "when does the window reopen"; together they say whether a
    /// loaded transfer is limited by how fast we take frames or by how long we take
    /// to acknowledge them.
    lag_n: u64,
    lag_sum: u64,
    lag_max: u64,
    ack_n: u64,
    ack_sum: u64,
    ack_max: u64,
    data_at: u64,
    win_min: u16,
    win_peer_min: u16,
    /// The third leg, and the one that decides where the time is: the gap between
    /// consecutive inbound data segments, whole. Two sides of the same number - if the
    /// gaps are long and few, the sender is pacing the transfer after we acknowledged
    /// promptly; if our own advertised window (`win_min` below) has collapsed, it is us
    /// telling the sender to stop. Measured between segments rather than from our ACK,
    /// because an ACK sent mid-burst is answered by the next segment of that burst and
    /// that round trip says nothing about the wall.
    prev_data: u64,
    gap_n: u64,
    gap_sum: u64,
    gap_max: u64,
    gap_big: u64,
    /// The smallest window the peer advertised to us and the smallest we sent, as raw
    /// header fields, since the last sample line. 0xFFFF means wide open; anything
    /// much below it during a download is the receive buffer filling up, which is a
    /// different diagnosis - and a different fix - than a slow drain.
    /// Lines printed by `flow_line`, in each direction.
    flow_rx: usize,
    flow_tx: usize,
    last_irq: u64,
    next_sample: u64,
    /// Sample lines emitted so far, all of them to the kernel log.
    samples: u32,
    /// How many raw frame lines this card has printed.
    trace: u8,
    /// The moderation counter at the last sample line, so the line can say what
    /// this window's bursts cost.
    last_masked: u64,
    /// Vector numbers and the cores they name, one line's worth, gathered at
    /// attach: the driver's own `Device` cannot answer where its interrupts go.
    pub vectors: Vec<(u8, usize)>,
    /// The message kind the interrupt came up as, for the boot line.
    pub kind: &'static str,
}

#[cfg(target_os = "none")]
impl PciNic {
    /// Latency bookkeeping on one frame, by direction, into the sample line: how long
    /// a message waited for the pass that served it, how long a bare acknowledgement
    /// took to leave after data was taken, and how long between consecutive inbound
    /// data segments. Nothing is printed here - a window of a loaded transfer is only
    /// comparable against another window, and the sample line is where those live.
    fn latency(&mut self, dir: &str, frame: &[u8]) {
        if frame.len() < 34 || u16::from_be_bytes([frame[12], frame[13]]) != 0x0800 {
            return;
        }
        let ip = &frame[14..];
        let ihl = (ip[0] & 0xf) as usize * 4;
        if ihl < 20 || ip.len() < ihl + 20 || ip[9] != 6 {
            return;
        }
        let t = &ip[ihl..];
        let thl = (t[12] >> 4) as usize * 4;
        let total = (u16::from_be_bytes([ip[2], ip[3]]) as usize).min(ip.len());
        let payload = total.saturating_sub(ihl + thl);
        let flags = t[13];
        let field = u16::from_be_bytes([t[14], t[15]]);
        if field < self.win_min {
            self.win_min = field;
        }
        let now = crate::timer::now();
        if dir == "rx" {
            if payload > 0 {
                if self.prev_data != 0 {
                    let gap = now.saturating_sub(self.prev_data);
                    self.gap_n += 1;
                    self.gap_sum += gap;
                    if gap > self.gap_max {
                        self.gap_max = gap;
                    }
                    if crate::timer::ticks_to_us(gap) > 20_000 {
                        self.gap_big += 1;
                    }
                }
                self.prev_data = now;
                if self.data_at == 0 {
                    self.data_at = now;
                }
                let field = u16::from_be_bytes([t[14], t[15]]);
                if field < self.win_peer_min {
                    self.win_peer_min = field;
                }
            }
        } else if payload == 0 && flags & 0x18 == 0x10 && self.data_at != 0 {
            // A bare ACK (no SYN/RST/FIN, no data) answering the data we last took.
            let lag = now.saturating_sub(self.data_at);
            self.data_at = 0;
            self.ack_n += 1;
            self.ack_sum += lag;
            self.ack_max = self.ack_max.max(lag);
        }
    }
}

#[cfg(target_os = "none")]
impl super::Device for PciNic {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn mac(&self) -> [u8; 6] {
        self.inner.mac()
    }

    fn link_up(&self) -> bool {
        self.inner.link_up()
    }

    fn transmit(&mut self, frame: &[u8]) -> bool {
        self.latency("tx", frame);
        self.flow_line("tx", frame);
        self.inner.transmit(frame)
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        let frame = self.inner.receive();
        if let Some(f) = frame.as_ref() {
            self.latency("rx", f);
            self.last_frames += 1;
            self.pass_frames += 1;
            let kind = nic_state::frame_kind(f);
            self.flow_line("rx", f);
            // Three lines' worth of raw detail per card, taken by the first frames
            // of the boot, then never again: enough to see an offset or a header
            // length that is wrong by two, not enough to matter on a console.
            if self.trace < 3 {
                self.trace += 1;
                let head: Vec<u8> = f.iter().take(16).copied().collect();
                crate::println!(
                    "net: {} frame {} kind {} len {} head {:02x?}",
                    self.name,
                    self.last_frames,
                    kind,
                    f.len(),
                    head,
                );
            }
        }
        if frame.is_none() {
            // The ring came up empty, which is the point at which the pending bit
            // may go: while the stack still has frames of its own to take, the
            // device is not drained, and a lost wake here would hold the next
            // packet until some other reason to poll turned up.
            nic_state::clear(self.slot);
        }
        frame
    }

    fn poll(&mut self, now: u64) {
        // Pass accounting, before the driver's own turn and before the sample line
        // reads it: how many frames this pass took, and what was left in the ring
        // when it ended. `short` counts the passes that ended over an entry the
        // device had already written, which is the only honest sign that the
        // receive path - and not the sender - is the limit; `pend` is how many were
        // left, and `buf` how many buffers the device still has to write into.
        if self.pass_frames > 0 {
            self.passes += 1;
            if self.pass_frames > self.pass_max_w {
                self.pass_max_w = self.pass_frames;
            }
        }
        self.pass_frames = 0;
        // How long the oldest unserved message waited for this pass. Taken whether or
        // not this pass finds anything, because a message that woke a pass which took
        // nothing is itself the answer to "is the drain prompt".
        if let Some(at) = nic_state::waited(self.slot) {
            // A message stamped on another core can read slightly ahead of this
            // core's `now`; only a positive gap is a latency.
            let lag = now.saturating_sub(at);
            self.lag_n += 1;
            self.lag_sum += lag;
            self.lag_max = self.lag_max.max(lag);
        }
        // Whoever runs this is the core that will take the frames, so it is the
        // core the next interrupt has to wake. Cheap: one store per pass, and the
        // answer only changes if the session migrates.
        KICK.store(crate::cpu::core_id(), Ordering::Relaxed);
        self.inner.poll(now);
        self.sample(now);
    }

    fn next_wake(&self, now: u64) -> u64 {
        // Event-driven, and nothing else.
        //
        // A frame waiting is a reason to come back this instant: the interrupt
        // set the pending flag, and so did any receive moderation left behind a
        // mask - that frame has no message coming for it, and sleeping on it
        // would be a stall dressed up as coalescing.
        //
        // A quiet device with nothing pending asks for no timer at all: there
        // is no deadline to meet, so the stack's real protocol deadlines own
        // the wake instead of a 10 ms poll of a ring that has no message.
        virtio::wake(nic_state::pending(self.slot), self.inner.quiet(now), now)
    }

    fn quiet(&self, now: u64) -> bool {
        !nic_state::pending(self.slot) && self.inner.quiet(now)
    }

    fn speed(&self) -> Option<super::mii::Link> {
        self.inner.speed()
    }
}

/// Attach every virtio-net function the PCI scan found, in scan order, as
/// `eth0`, `eth1`. One line per function that refused, and one per function that
/// came up, with its MAC, its link and where its interrupts went. Returns how
/// many came up.
///
/// `pci::init` has run, so the table is complete and every assigned memory BAR
/// is already mapped uncached; this claims what it takes and writes no mapping of
/// its own. The config sequences each run under one `with_config`, which is the
/// lock held for the length of a table walk and a handful of register writes - no
/// wait inside it, and the vectors are allocated outside it so nothing here can
/// nest the lock it holds.
#[cfg(target_os = "none")]
pub fn attach_all() -> usize {
    install_pool();
    SAMPLE_TICKS.store(crate::timer::us_to_ticks(SAMPLE_US), Ordering::Relaxed);
    let cores = crate::smp::online().max(1);
    let mut up = 0;
    for f in pci::table()
        .iter()
        .filter(|f| f.vendor == VENDOR && matches!(f.device, DEVICE_MODERN | DEVICE_TRANSITIONAL))
    {
        if nic_state::count() >= nic_state::NICS {
            crate::println!("net: more virtio-net functions than the kernel carries, the rest left alone");
            break;
        }
        let Some(claim) = pci::claim(f) else {
            crate::println!("net: virtio {:02x}:{:02x}.{} claimed by another driver", f.bus, f.dev, f.func);
            continue;
        };
        match bring_up(&claim, cores) {
            Ok(dev) => {
                super::register(Box::new(dev));
                up += 1;
            }
            Err(why) => {
                crate::println!("net: virtio-net {:02x}:{:02x}.{} not used: {}", f.bus, f.dev, f.func, why.text());
                pci::release(&claim);
            }
        }
    }
    up
}

/// Why one function was not used, in as many words as the boot line has room for.
#[cfg(target_os = "none")]
#[derive(Clone, Copy)]
enum Skip {
    NoTable,
    Front(Refusal),
}

#[cfg(target_os = "none")]
impl Skip {
    fn text(self) -> &'static str {
        match self {
            Skip::NoTable => "no MSI-X table window",
            Skip::Front(r) => r.text(),
        }
    }
}

#[cfg(target_os = "none")]
impl From<Refusal> for Skip {
    fn from(r: Refusal) -> Skip {
        Skip::Front(r)
    }
}

#[cfg(target_os = "none")]
impl Refusal {
    fn text(self) -> &'static str {
        match self {
            Refusal::NotFound => "no virtio-net function",
            Refusal::Walk(_) => "vendor capabilities do not add up",
            Refusal::Bar => "a capability BAR is not mapped",
            Refusal::Features => "feature negotiation failed",
            Refusal::Msix => "MSI-X table could not be programmed",
            Refusal::Queues => "queues could not be set up",
        }
    }
}

/// Bring one claimed function up: the vectors first (each on the core its queue
/// belongs to), then the transport, the negotiation and the rings, then the
/// registration line. A device with no MSI-X is attached with one pair on the
/// shared line and says so; the message capability alone is not enough here,
/// because the whole point of this driver is one vector per queue per core.
#[cfg(target_os = "none")]
fn bring_up(claim: &Claim, cores: usize) -> Result<PciNic, Skip> {
    let f = claim.function;
    let slot = nic_state::claim_slot().ok_or(Skip::NoTable)?;
    // The vectors: queue n of pair n / 2, and the config-change vector after them.
    // `irq::x86::msi` allocates the vector and installs the handler in one step, so
    // a message cannot exist that points at nobody, and it touches no config space,
    // which is what lets the attach below hold the config lock.
    // What the vectors turned out to be, gathered as they are taken. A `RefCell`
    // rather than a `Vec` in the closure's environment because the front end asks
    // for `Fn`: it may call the closure twice for one queue while it probes, and a
    // `FnMut` would be a claim of exclusive access it does not need and could not
    // honour inside a read-modify-write of the table.
    let taken = core::cell::RefCell::new(Vec::new());
    let message_for = |queue: u32| -> Option<pci::Message> {
        // One core per queue, chosen by the interrupt layer, which weights core 0
        // at two messages against every other core and so keeps this driver's
        // traffic off the core that runs the boot and the console.
        let core = crate::irq::x86::pick_core();
        let handler = Handler::Entry(on_interrupt, QueueId { nic: slot, queue }.pack());
        let message = crate::irq::x86::msi(core, handler)?;
        taken.borrow_mut().push((message.vector(), core));
        Some(message)
    };
    let (inner, isr, readback) = match pci::with_config(|cfg| attach(pci::table(), cfg, cores, &message_for)) {
        Ok(pair) => pair,
        Err(why) => {
            // Give back every vector the closure above took: the function is left
            // alone, and a bound handler nobody will ever call is a leak with a
            // side effect.
            for (vector, core) in taken.into_inner().drain(..) {
                crate::irq::x86::free(core, vector);
            }
            return Err(Skip::Front(why));
        }
    };
    // Without MSI-X the driver falls back to the ISR path, and the handler has to
    // read that register to know whether the line was ours.
    if let (Some(isr), Some(cell)) = (&isr, SHARED_ISR.get(slot)) {
        cell.store(isr.base, Ordering::Relaxed);
    }
    let kind = if isr.is_some() { "intx" } else { "msi-x" };
    let vectors = taken.into_inner();
    // Remember where each receive queue is acknowledged, while the driver is still
    // in hand: after `register` it sits behind the stack's lock, and a handler that
    // takes that lock deadlocks the core its vector names.
    for queue in (0..vectors.len()).step_by(2) {
        if let Some(addrs) = inner.signal_addrs(queue) {
            nic_state::set_sig(slot, queue, addrs);
        }
    }
    let mac = inner.mac();
    let link = if inner.link_up() { "link up" } else { "link down" };
    // What the device says about the interrupts just programmed, on the same line
    // as the claim that they were. Permanent on purpose: the patch that moves a
    // table write or a vector index can then be read off a photograph of the
    // console, on a machine with no debugger and no cable in the NIC.
    let readback = match &readback {
        Some(rb) => alloc::format!(", {}", rb.text()),
        None => String::new(),
    };
    // Whether this card's receive queues are moderated, and what that has cost so
    // far, on the same line as everything else about the interrupts: the count is
    // the number that says the coalescing is real, and a boot that found nothing
    // behind a mask says so without a second line.
    let moderation = alloc::format!(", rx {}", virtio::moderation_text());
    let cores_taken = {
        let mut list = String::new();
        for (n, (_, core)) in vectors.iter().enumerate() {
            if n != 0 {
                list.push_str(if n + 1 == vectors.len() { " and " } else { ", " });
            }
            list.push_str(&alloc::format!("{core}"));
        }
        list
    };
    crate::println!(
        "net: {name} {mac} {vendor:#04x}:{device:#04x} at {bus:02x}:{dev:02x}.{func}, {link}, {kind} on core(s) {cores_taken} ({} vector(s){readback}{moderation})",
        vectors.len(),
        name = inner.name(),
        mac = alloc::format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]),
        vendor = f.vendor,
        device = f.device,
        bus = f.bus,
        dev = f.dev,
        func = f.func,
    );
    let name = alloc::string::ToString::to_string(inner.name());
    // The first line is a window, not a starting state: the counters start at
    // attach, so the first print says what ten seconds of live link did.
    let now = crate::timer::now();
    let next_sample = now.saturating_add(crate::timer::us_to_ticks(SAMPLE_US));
    Ok(PciNic {
        slot,
        inner,
        name,
        vectors,
        kind,
        frames: 0,
        last_frames: 0,
        last_irq: 0,
        last_masked: 0,
        pass_frames: 0,
        passes: 0,
        last_passes: 0,
        short_passes: 0,
        last_short_passes: 0,
        pass_max_w: 0,
        lag_n: 0,
        lag_sum: 0,
        lag_max: 0,
        ack_n: 0,
        ack_sum: 0,
        ack_max: 0,
        data_at: 0,
        win_min: 0xFFFF,
        win_peer_min: 0xFFFF,
        prev_data: 0,
        gap_n: 0,
        gap_sum: 0,
        gap_max: 0,
        gap_big: 0,
        flow_rx: 0,
        flow_tx: 0,
        next_sample,
        samples: 0,
        trace: 0,
    })
}
