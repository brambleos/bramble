//! Host checks for the Wyse eMMC path: the PCI front end over a fake config
//! space, the eMMC and SD init sequences over a fake controller, the EXT_CSD
//! decoding, and the 96-bit ADMA2 descriptor encoding.
//!
//! Pure values first; the controller checks share one fake and take the
//! guard in turn.

use crate::fake;
use crate::pci::{self, COMMAND_BUS_MASTER, COMMAND_INTX_DISABLE, COMMAND_IO, COMMAND_MEMORY, Config, Message, Pci};
use crate::sd;

// A simulated config space: one function per slot, registers as dwords, a
// BAR that answers the size mask its device implements, and a command register
// that takes the bits a device really takes.

const CAPS_BIT: u32 = 1 << 4; // status bit 4: a capability list is present
const WR_COMMAND: u32 = 0x0000_04EF;

#[derive(Clone)]
struct Dev {
    d: [u32; 64],
    wr: [u32; 64],
}

impl Dev {
    fn new(vendor: u16, device: u16, class: u32) -> Dev {
        let mut d = Dev { d: [0; 64], wr: [0; 64] };
        d.reg(0x00, (device as u32) << 16 | vendor as u32, 0);
        d.reg(0x08, class << 8, 0);
        d.reg(0x0C, 0x0000_0000, 0x0000_00FF); // header type 0
        d
    }

    fn reg(&mut self, off: u16, value: u32, writable: u32) -> &mut Dev {
        let at = off as usize / 4;
        self.d[at] = value;
        self.wr[at] = writable;
        self
    }

    fn status(&mut self, s: u32) -> &mut Dev {
        self.d[1] = s << 16 | self.d[1] & 0xFFFF;
        self.wr[1] = WR_COMMAND;
        self
    }

    fn bar(&mut self, slot: usize, size: u64, addr: u64, wide: bool) -> &mut Dev {
        let type_bits = u32::from(wide) << 2;
        self.reg(0x10 + slot as u16 * 4, (addr as u32 & !(size as u32 - 1) & !0xF) | type_bits, (!(size - 1)) as u32 & !0xF);
        if wide {
            self.reg(0x10 + slot as u16 * 4 + 4, (addr >> 32) as u32, (!(size - 1) >> 32) as u32);
        }
        self
    }

    /// An MSI capability: 64-bit capable, one vector, no masking.
    fn msi(&mut self, at: u8) -> &mut Dev {
        self.status(CAPS_BIT);
        self.reg(0x34, at as u32, 0);
        // The control word takes writes: the enable bit and the message count.
        self.reg(at as u16, pci::CAPABILITY_MSI as u32, (1u32 << 16) | 0xFFFF);
        self.reg(at as u16 + 4, 0xFEB0_0000, 0xFFFF_FFFF); // message address base
        self.reg(at as u16 + 8, 0, 0xFFFF_FFFF); // the message data word
        self
    }
}

struct Sim {
    devs: Vec<Option<Dev>>, // by device number, function 0
}

impl Sim {
    fn new() -> Sim {
        Sim { devs: vec![None; 32] }
    }

    fn put(&mut self, dev: u8, d: Dev) {
        self.devs[dev as usize] = Some(d);
    }

    fn command(&self, dev: u8) -> u16 {
        (self.devs[dev as usize].as_ref().unwrap().d[1] & 0xFFFF) as u16
    }

    fn dword(&self, dev: u8, off: u16) -> u32 {
        self.devs[dev as usize].as_ref().unwrap().d[off as usize / 4]
    }
}

impl Config for Sim {
    fn read32(&self, _bus: u8, dev: u8, func: u8, off: u16) -> u32 {
        if func != 0 {
            return 0xFFFF_FFFF;
        }
        match &self.devs[dev as usize] {
            Some(d) => d.d[off as usize / 4],
            None => 0xFFFF_FFFF,
        }
    }

    fn write32(&mut self, _bus: u8, dev: u8, func: u8, off: u16, value: u32) {
        if func != 0 {
            return;
        }
        if let Some(d) = &mut self.devs[dev as usize] {
            let at = off as usize / 4;
            d.d[at] = d.d[at] & !d.wr[at] | value & d.wr[at];
        }
    }
}

/// The function the Wyse 5070's eMMC controller is: 8086:31cc, class
/// 08/05/01, a 4 KiB 64-bit BAR0 and one MSI vector.
fn emmc_function() -> Dev {
    let mut d = Dev::new(0x8086, 0x31CC, 0x08_05_01);
    d.bar(0, 4096, 0xFEBF_0000, true);
    d.msi(0x40);
    d
}

fn scan(sim: &mut Sim) -> Pci {
    let mut table = Pci::default();
    table.scan(sim, 0, 0);
    table
}

// The PCI front end.

/// The table has to outlive the function `find_host` returns, which the
/// kernel gets for free from its own `'static` table and the checks make so
/// by leaking.
fn table(sim: &mut Sim) -> &'static Pci {
    Box::leak(Box::new(scan(sim)))
}

#[test]
fn find_host_picks_the_emmc_over_the_reader() {
    let _guard = fake::GUARD.lock().unwrap();
    let mut sim = Sim::new();
    // The SD reader scans before the eMMC and a SATA controller is along.
    sim.put(0x02, Dev::new(0x8086, 0x31D0, 0x08_05_00));
    sim.put(0x03, Dev::new(0x8086, 0x282A, 0x01_06_01));
    sim.put(0x1C, emmc_function());
    let f = sd::find_host(table(&mut sim)).expect("the eMMC function");
    assert_eq!((f.vendor, f.device), (0x8086, 0x31CC), "the eMMC wins over the reader");
}

#[test]
fn find_host_falls_back_to_the_class_for_the_qemu_function() {
    let _guard = fake::GUARD.lock().unwrap();
    let mut sim = Sim::new();
    // QEMU's `sdhci-pci`: 1b36:0007, class 08/08/01 - no vendor match, so the
    // class walk has to find it.
    sim.put(0x03, Dev::new(0x1B36, 0x0007, 0x08_08_01));
    let f = sd::find_host(table(&mut sim)).expect("the QEMU function");
    assert_eq!((f.vendor, f.device), (0x1B36, 0x0007));
}

#[test]
fn find_host_refuses_a_bus_without_a_sd_host() {
    let _guard = fake::GUARD.lock().unwrap();
    let mut sim = Sim::new();
    sim.put(0x03, Dev::new(0x8086, 0x282A, 0x01_06_01)); // SATA only
    assert!(sd::find_host(table(&mut sim)).is_none());
}

#[test]
fn the_function_sizes_bar0_and_programs_the_msi() {
    let _guard = fake::GUARD.lock().unwrap();
    let mut sim = Sim::new();
    sim.put(0x1C, emmc_function());
    let table = scan(&mut sim);
    let f = table.find(0x08, 0x05, 0x01).expect("the eMMC function");
    // BAR0 sized the standard way: 4 KiB where firmware put it.
    assert_eq!(f.bars[0].span(), 4096);
    assert_eq!(f.memory_bar(0), Some(0xFEBF_0000));

    // The enable sequence the kernel's claim path runs, over the same
    // machine-half functions: memory decode and bus master on, INTx
    // silenced, and the MSI message in the capability.
    let msg = Message::to_core(2, 0x40);
    f.enable(&mut sim, true, false, true);
    f.disable_intx(&mut sim);
    assert!(f.program_msi(&mut sim, msg, 1), "the message programs");

    let command = sim.command(0x1C);
    assert_ne!(command & COMMAND_MEMORY, 0);
    assert_ne!(command & COMMAND_BUS_MASTER, 0);
    assert_ne!(command & COMMAND_INTX_DISABLE, 0);
    assert_eq!(command & COMMAND_IO, 0);

    // The MSI message landed in the capability: address and vector, enabled.
    assert_eq!(sim.dword(0x1C, 0x44), msg.address as u32);
    // The data word sits above the address, and above its upper half where
    // the capability is 64-bit (PCI 3.0 6.8.1): 0x48 here.
    assert_eq!(sim.dword(0x1C, 0x48) & 0xFFFF, msg.data);
    // The control word is the high half of the capability's first dword.
    assert_ne!(sim.dword(0x1C, 0x40) >> 16 & pci::MSI_ENABLE as u32, 0);
}

// The init sequences over a fake controller.

/// Install the fake card and run the host check's init, all under the guard
/// so no other check sees the controller.
fn bring_up(sd: bool) {
    fake::install(fake::Fake::new(sd));
    sd::init();
}

/// The commands of the init sequence, in order, from the second CMD0: the SD
/// probe's CMD0, CMD8 and CMD55 come before it.
fn init_commands() -> Vec<(u8, u32)> {
    let cmds = fake::cmds();
    let start = cmds.iter().rposition(|&(i, _)| i == 0).expect("a CMD0");
    cmds[start..]
        .iter()
        .copied()
        .filter(|&(i, _)| matches!(i, 0 | 1 | 2 | 3 | 6 | 7 | 8 | 9))
        .collect()
}

#[test]
fn the_emmc_init_sequence_follows_jesd84() {
    let _guard = fake::GUARD.lock().unwrap();
    bring_up(false);
    // The sequence the task pins, with the argument encodings JESD84-B51
    // prints: CMD1 with the sector-mode OCR (A.6.1 step 4: 0xC0FF8080 for a
    // device over 2 GB), CMD3 with the host-chosen RCA (A.6.1 step 17),
    // CMD6 SWITCH writing BUS_WIDTH 8-bit (A.6.3 step 35: 0x03B70200) and
    // HS_TIMING High Speed (A.6.2 step 23: 0x03B90100), in that order.
    let cmds = init_commands();
    let order: Vec<u8> = cmds.iter().map(|&(i, _)| i).collect();
    assert_eq!(order, vec![0, 1, 2, 3, 9, 7, 8, 6, 6]);
    assert_eq!(cmds[1].1, 0xC0FF_8080, "CMD1 takes the sector-mode OCR");
    assert_eq!(cmds[3].1, 0x5070_0000, "CMD3 carries the host-assigned RCA");
    assert_eq!(cmds[7].1, 0x03B7_0200, "CMD6 writes BUS_WIDTH 8-bit");
    assert_eq!(cmds[8].1, 0x03B9_0100, "CMD6 writes HS_TIMING High Speed");
    let probes = fake::cmds().iter().filter(|&&(i, _)| i == 55).count();
    assert_eq!(probes, 1, "one silent CMD55 ends the SD probe: core 0 must not wait out the power-up time");
    let dev = crate::block::take().expect("the eMMC registered");
    assert_eq!(dev.blocks(), 100_000, "SEC_COUNT at EXT_CSD 212-215 is the capacity");
    assert_eq!(dev.block_size(), 512);
}

#[test]
fn the_sd_path_still_uses_acmd41_and_not_cmd1() {
    let _guard = fake::GUARD.lock().unwrap();
    bring_up(true);
    let cmds = fake::cmds();
    // The SD probe: CMD0, CMD8, then ACMD41 behind CMD55 - and no CMD1 at any
    // point, which is the eMMC's command.
    assert!(!cmds.iter().any(|&(i, _)| i == 1), "the SD path must not issue CMD1");
    let pos = cmds.iter().position(|&(i, _)| i == 55).expect("CMD55 before ACMD41");
    assert_eq!(cmds[pos + 1], (41, 0x5030_0000), "ACMD41 with the 3.3 V, high-capacity OCR");
    let order: Vec<u8> = cmds.iter().map(|&(i, _)| i).take_while(|&i| i != 2).collect();
    assert_eq!(order, vec![0, 8, 55, 41]);
}

// The data path: writes prove the DMA, reads come back, and the block queue
// runs a transfer posted from the calling core.

#[test]
fn the_emmc_moves_data_by_adma2_and_through_the_queue() {
    let _guard = fake::GUARD.lock().unwrap();
    bring_up(false);
    let mut dev = crate::block::take().expect("the eMMC registered");
    let mut data = vec![0u8; 4 * 512];
    for (i, byte) in data.iter_mut().enumerate() {
        *byte = i as u8;
    }
    dev.write(200, &data).expect("the write lands");
    let mut back = vec![0u8; 4 * 512];
    dev.read(200, &mut back).expect("the read lands");
    assert_eq!(back, data, "what went in comes back");
    // 64-bit ADMA2 was the mode in force (HC 4.20 §2.2.11, DMA Select 11b).
    assert_eq!(fake::dword(0x28) >> 3 & 3, 3);

    // A page-aligned buffer, so the queued read runs by DMA and not the
    // bounce fallback.
    let layout = std::alloc::Layout::from_size_align(4 * 512, 4096).unwrap();
    let buf = unsafe { std::alloc::alloc_zeroed(layout) };
    assert!(!buf.is_null());
    assert!(dev.queue(7, &[(200, 4, buf as usize)], false), "the queue takes the read");
    let mut done = 0;
    for _ in 0..1000 {
        dev.progress(&mut |req, ok| {
            done += 1;
            assert_eq!(req, 7);
            assert!(ok);
        });
        if done != 0 {
            break;
        }
    }
    assert_eq!(done, 1, "the queued read completes");
    let queued = unsafe { std::slice::from_raw_parts(buf as *const u8, 4 * 512) };
    assert_eq!(queued, data.as_slice(), "the queued read brought the same bytes");
    unsafe { std::alloc::dealloc(buf, layout) };
}

// The queue itself: posted order, the merge of adjacent runs, an error in
// the middle, and the lost interrupt. The fake here runs deferred: the
// device takes a transfer and only moves the bytes when `fake::tick` gives
// it time, the shape of the real block. The contract these checks pin is
// the one the calling cores depend on: one transfer in flight at a time,
// requests done in posted order, completion visible from the next service
// call whether or not the interrupt arrived, and an error failing its
// request alone, not the queue.

/// A page-aligned region, the shape of the buffer the kernel hands the
/// card so the ADMA2 descriptors can name it. The backing allocation
/// outlives the region, so the region is a valid part of a real
/// allocation.
struct Paged {
    backing: Vec<u8>,
    ptr: usize,
    len: usize,
}

impl Paged {
    fn new(fill: u8, blocks: u64) -> Self {
        let len = (blocks as usize) * 512;
        let size = (len + 4095) / 4096 * 4096 + 4096;
        let backing = vec![fill; size];
        let base = backing.as_ptr() as usize;
        let ptr = (base + 4095) & !4095;
        Self { backing, ptr, len }
    }

    fn as_ptr(&self) -> usize {
        self.ptr
    }

    fn bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.ptr as *const u8, self.len) }
    }

    fn as_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.ptr as *mut u8, self.len) }
    }
}

/// The card, up and in the queue's shape: the DMA proven by a first write
/// the way the kernel proves it at boot, then the fake deferred. An
/// unproven card takes its first queued write by the fallback, which is
/// not the path these checks mean to run.
/// The lock comes back with the card: every test uses the same fake one.
fn queue_env(fire_irq: bool) -> (Box<dyn crate::block::Device>, std::sync::MutexGuard<'static, ()>) {
    let guard = fake::GUARD.lock().unwrap();
    fake::install(fake::Fake::new(false));
    crate::sd::init();
    let mut dev = crate::block::take().expect("the eMMC card registered");
    let proof = Paged::new(0xAB, 1);
    dev.write(100, proof.bytes()).expect("the proof write");
    fake::with_fake(|f| {
        f.deferred = true;
        f.fire_irq = fire_irq;
    });
    (dev, guard)
}

/// Drive the queue until `want` requests have completed in total, or the
/// bound is spent: a lost request must fail the check, not hang it.
fn drive(dev: &mut Box<dyn crate::block::Device>, done: &mut Vec<(u64, bool)>, want: usize, bound: usize) {
    for _ in 0..bound {
        if done.len() == want {
            break;
        }
        fake::tick();
        dev.progress(&mut |req, ok| done.push((req, ok)));
    }
}

#[test]
fn the_queue_completes_in_posted_order_one_at_a_time() {
    let (mut dev, _guard) = queue_env(true);
    assert!(dev.queues(), "the eMMC queues");
    let a = Paged::new(1, 4);
    let b = Paged::new(2, 4);
    let c = Paged::new(3, 4);
    assert!(dev.queue(11, &[(1000, 4, a.as_ptr())], true));
    assert!(fake::with_fake(|f| f.pending.is_some()), "the first transfer is out");
    assert!(dev.queue(12, &[(2000, 4, b.as_ptr())], true));
    assert!(dev.queue(13, &[(3000, 4, c.as_ptr())], true));
    // The device holds one transfer in flight; the rest wait in order.
    let mut done = Vec::new();
    drive(&mut dev, &mut done, 3, 64);
    assert_eq!(done, vec![(11, true), (12, true), (13, true)], "posted order");
    fake::with_fake(|f| {
        // One interrupt per finished transfer, the line the driver rides.
        assert_eq!(f.fired, 3);
        for (lba, want) in [(1000u32, 1u8), (2000, 2), (3000, 3)] {
            let bytes = f.store.get(&lba).expect("the write landed");
            assert_eq!(bytes.len(), 4 * 512);
            assert!(bytes.iter().all(|&b| b == want), "the bytes are the ones posted");
        }
    });
}

#[test]
fn the_queue_merges_adjacent_runs_into_one_transfer() {
    let (mut dev, _guard) = queue_env(false);
    // Two runs, contiguous on disk and in memory: one four-block transfer.
    let mut done = Vec::new();
    let buf = Paged::new(7, 8);
    assert!(dev.queue(21, &[(100, 2, buf.as_ptr()), (102, 2, buf.as_ptr() + 1024)], true));
    let d = fake::data();
    assert_eq!(d.last(), Some(&(25, 100, 4)), "the merge is one transfer");
    drive(&mut dev, &mut done, 1, 64);
    assert_eq!(done, vec![(21, true)]);
    fake::with_fake(|f| {
        let bytes = f.store.get(&100).expect("the merged write landed");
        assert_eq!(bytes.len(), 4 * 512);
        assert!(bytes.iter().all(|&b| b == 7));
    });
    // A gap on disk: the second run starts the next transfer.
    assert!(dev.queue(22, &[(200, 2, buf.as_ptr()), (204, 2, buf.as_ptr() + 1024)], true));
    let d = fake::data();
    assert_eq!(d.last(), Some(&(25, 200, 2)), "a disk gap is not a merge");
    drive(&mut dev, &mut done, 2, 64);
    // A gap in memory, the runs apart by a page: not a merge either.
    let split = Paged::new(9, 16);
    assert!(dev.queue(23, &[(300, 2, split.as_ptr()), (302, 2, split.as_ptr() + 4096)], true));
    let d = fake::data();
    assert_eq!(d.last(), Some(&(25, 300, 2)), "a memory gap is not a merge");
    drive(&mut dev, &mut done, 3, 128);
    assert_eq!(done, vec![(21, true), (22, true), (23, true)]);
    let d = fake::data();
    assert_eq!(d.last(), Some(&(25, 302, 2)), "the second run ran on its own");
}

#[test]
fn an_error_in_the_middle_fails_one_request_not_the_queue() {
    let (mut dev, _guard) = queue_env(false);
    let a = Paged::new(1, 4);
    let b = Paged::new(2, 4);
    let c = Paged::new(3, 4);
    // Every transfer aimed at the first request's block times out, the
    // deferred one as late as the device finishes and the synchronous
    // retries the moment they are issued, so that request spends its
    // whole retry budget and fails. The requests behind it, at other
    // blocks, never see the error and go on.
    fake::with_fake(|f| f.fail_lba = Some(1000));
    assert!(dev.queue(31, &[(1000, 4, a.as_ptr())], true));
    assert!(dev.queue(32, &[(2000, 4, b.as_ptr())], false)); // a read in the middle
    assert!(dev.queue(33, &[(3000, 4, c.as_ptr())], true));
    let mut done = Vec::new();
    drive(&mut dev, &mut done, 3, 64);
    assert_eq!(done, vec![(31, false), (32, true), (33, true)], "one request failed, the queue went on");
    fake::with_fake(|f| {
        assert!(f.store.get(&1000).is_none(), "the failed write left no bytes");
        assert!(f.store.get(&3000).is_some(), "the write behind the error landed");
    });
}

#[test]
fn a_lost_interrupt_does_not_lose_the_transfer() {
    let (mut dev, _guard) = queue_env(false);
    let a = Paged::new(5, 4);
    assert!(dev.queue(41, &[(1000, 4, a.as_ptr())], true));
    // The device finishes; the line never comes.
    fake::tick();
    assert_eq!(fake::with_fake(|f| f.fired), 0, "no interrupt was raised");
    // The next service call reads the status and the request completes.
    let mut done = Vec::new();
    drive(&mut dev, &mut done, 1, 4);
    assert_eq!(done, vec![(41, true)]);
    fake::with_fake(|f| {
        let bytes = f.store.get(&1000).expect("the transfer moved its bytes");
        assert!(bytes.iter().all(|&b| b == 5));
    });
}

// EXT_CSD decoding.

#[test]
fn sec_count_reads_bytes_212_to_215() {
    let mut ext = [0u8; 512];
    ext[212] = 0xDE;
    ext[213] = 0xBE;
    ext[214] = 0x01;
    ext[215] = 0x00;
    // JESD84-B51 7.4.2: little endian, in 512-byte units.
    assert_eq!(sd::sec_count(&ext), 0x0001_BEDE);
}

#[test]
fn device_type_picks_the_speed() {
    // JESD84-B51 7.4.59 Table 137: High Speed SDR 52 MHz is bit 1, DDR52
    // bits 2-3, HS200 bits 4-5, HS400 bits 6-7.
    assert_eq!(sd::fast_timings(0x01), (false, false, false, false)); // 26 MHz only
    assert_eq!(sd::fast_timings(0x03), (true, false, false, false)); // 52 MHz SDR
    assert_eq!(sd::fast_timings(0x0B), (true, true, false, false)); // plus DDR52
    assert_eq!(sd::fast_timings(0x2B), (true, true, true, false)); // plus HS200
    assert_eq!(sd::fast_timings(0xEB), (true, true, true, true)); // plus HS400
}

// The ADMA2 descriptor encoding (HC 4.20 §1.13.2, §1.13.3.1).

#[test]
fn a_descriptor_line_is_sixteen_bytes_attr_first() {
    // The 96-bit line for 64-bit addressing: the attribute word with its
    // 16-bit length first, the 64-bit address next, four reserved bytes last.
    let line = sd::desc64_bytes(0x0000_0000_1000_1000, 4096, false);
    assert_eq!(line.len(), 16);
    let attr = u32::from_le_bytes(line[0..4].try_into().unwrap());
    assert_eq!(attr, 4096 << 16 | 2 << 4 | 1); // length, Tran, Valid
    let addr = u64::from_le_bytes(line[4..12].try_into().unwrap());
    assert_eq!(addr, 0x1000_1000);
    assert_eq!(&line[12..], &[0, 0, 0, 0]);
    // The END bit closes the list.
    let attr = u32::from_le_bytes(sd::desc64_bytes(0, 512, true)[0..4].try_into().unwrap());
    assert_ne!(attr & 2, 0);
}

#[test]
fn runs_split_at_pages_and_reach_above_4gib() {
    // A buffer that crosses a page boundary.
    let runs: Vec<_> = sd::Runs::new(0x0000_0FF0, 0x0000_2010).collect();
    assert_eq!(runs, vec![(0x0000_0FF0, 0x0010, false), (0x0000_1000, 0x1000, false), (0x0000_2000, 0x0010, true)]);
    // A buffer above 4 GiB: the 64-bit address carries it, which the 32-bit
    // line cannot (HC 4.20 §2.2.11, DMA Select 11b).
    let runs: Vec<_> = sd::Runs::new(0x1_4000_0000, 0x1_4000_0200).collect();
    assert_eq!(runs, vec![(0x1_4000_0000, 0x200, true)]);
    let line = sd::desc64_bytes(0x1_4000_0000, 0x200, true);
    let addr = u64::from_le_bytes(line[4..12].try_into().unwrap());
    assert_eq!(addr, 0x1_4000_0000);
    assert_eq!(u32::from_le_bytes(line[8..12].try_into().unwrap()), 1, "the upper half of the address");
}
