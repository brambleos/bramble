//! The host test suite for the RTL8111 driver core.
//!
//! FakeRegs models the 16 KiB BAR0 space as a byte array, logs every write,
//! and emulates the one read-only field the hardware has: the TCR XID bits
//! survive a TCR write. FakeDma is a bump allocator over a 1 MiB block with
//! identity virt/phys mapping, so descriptor and buffer addresses line up
//! with `mem` offsets.

use super::rtl8111::chip;
use super::rtl8111::desc;
use super::rtl8111::irq;
use super::rtl8111::regs;
use super::rtl8111::ring::TxRing;
use super::rtl8111::{Dma, Nic, Regs};

const BAR: usize = 16384;

pub struct FakeRegs {
    mem: [u8; BAR],
    /// The read-only XID field; a TCR write cannot change it.
    pub xid: u32,
    pub writes: Vec<(u16, u8, u32)>,
}

impl FakeRegs {
    pub fn new(xid: u32) -> Self {
        Self { mem: [0; BAR], xid, writes: Vec::new() }
    }

    /// Raw write, bypassing the XID emulation (test harness use).
    pub fn raw(&mut self, off: u16, bytes: &[u8]) {
        self.mem[off as usize..off as usize + bytes.len()].copy_from_slice(bytes);
    }

    /// How many writes of any width went to `off`.
    pub fn writes_to(&self, off: u16) -> u32 {
        self.writes.iter().filter(|(o, _, _)| *o == off).count() as u32
    }

    pub fn get8(&self, off: u16) -> u8 {
        self.mem[off as usize]
    }

    pub fn get16(&self, off: u16) -> u16 {
        u16::from_le_bytes([self.mem[off as usize], self.mem[off as usize + 1]])
    }

    pub fn get32(&self, off: u16) -> u32 {
        u32::from_le_bytes([
            self.mem[off as usize],
            self.mem[off as usize + 1],
            self.mem[off as usize + 2],
            self.mem[off as usize + 3],
        ])
    }
}

impl Regs for FakeRegs {
    fn read8(&self, off: u16) -> u8 {
        self.mem[off as usize]
    }

    fn read16(&self, off: u16) -> u16 {
        self.get16(off)
    }

    fn read32(&self, off: u16) -> u32 {
        if off == regs::TCR {
            self.get32(off) | self.xid & regs::TCR_XID
        } else {
            self.get32(off)
        }
    }

    fn write8(&mut self, off: u16, v: u8) {
        self.mem[off as usize] = v;
        self.writes.push((off, 1, u32::from(v)));
    }

    fn write16(&mut self, off: u16, mut v: u16) {
        if off == regs::ISR {
            // The ISR clears its bits on a one-write (8168B Table 6).
            v = self.get16(off) & !v;
        }
        self.raw(off, &v.to_le_bytes());
        self.writes.push((off, 2, u32::from(v)));
    }

    fn write32(&mut self, off: u16, v: u32) {
        let v = if off == regs::TCR {
            v & !regs::TCR_XID | self.xid & regs::TCR_XID
        } else {
            v
        };
        self.raw(off, &v.to_le_bytes());
        self.writes.push((off, 4, v));
    }
}

pub struct FakeDma {
    pub mem: Vec<u8>,
    next: usize,
    pub allocs: Vec<(usize, usize)>,
}

impl FakeDma {
    pub fn new(size: usize) -> Self {
        Self { mem: vec![0; size], next: 0, allocs: Vec::new() }
    }
}

impl Dma for FakeDma {
    fn alloc(&mut self, bytes: usize, align: usize) -> (usize, usize) {
        let start = (self.next + align - 1) & !(align - 1);
        self.next = start + bytes;
        self.allocs.push((bytes, align));
        (start, start)
    }

    fn read(&mut self, virt: usize, out: &mut [u8]) {
        out.copy_from_slice(&self.mem[virt..virt + out.len()]);
    }

    fn write(&mut self, virt: usize, in_: &[u8]) {
        self.mem[virt..virt + in_.len()].copy_from_slice(in_);
    }

    fn fence(&mut self) {}
}

/// Write a 16-byte descriptor into the fake DMA at `virt`.
fn put_desc(dma: &mut FakeDma, virt: usize, w: [u32; 4]) {
    for (i, x) in w.iter().enumerate() {
        dma.mem[virt + i * 4..virt + i * 4 + 4].copy_from_slice(&x.to_le_bytes());
    }
}

/// Read a 16-byte descriptor from the fake DMA.
fn get_desc(dma: &FakeDma, virt: usize) -> [u32; 4] {
    let mut w = [0u32; 4];
    for (i, x) in w.iter_mut().enumerate() {
        *x = u32::from_le_bytes(dma.mem[virt + i * 4..virt + i * 4 + 4].try_into().unwrap());
    }
    w
}


// --- Identification --------------------------------------------------------

#[test]
fn xid_table_decodes() {
    let cases: [(u32, chip::Rev); 15] = [
        (regs::XID_8168C, chip::Rev::R8168C),
        (regs::XID_8168CP, chip::Rev::R8168CP),
        (regs::XID_8168D, chip::Rev::R8168D),
        (regs::XID_8168DP, chip::Rev::R8168DP),
        (regs::XID_8168E, chip::Rev::R8168E),
        (regs::XID_8168E_VL, chip::Rev::R8168E_VL),
        (regs::XID_8168F, chip::Rev::R8168F),
        (regs::XID_8168G, chip::Rev::R8168G),
        (regs::XID_8168EP, chip::Rev::R8168EP),
        (regs::XID_8168GU, chip::Rev::R8168GU),
        (regs::XID_8168H, chip::Rev::R8168H),
        (regs::XID_8168FP, chip::Rev::R8168FP),
        (regs::XID_8411, chip::Rev::R8411),
        (regs::XID_8411B, chip::Rev::R8411B),
        (0x1110_0000, chip::Rev::Other(0x1110_0000)),
    ];
    for (xid, want) in cases {
        assert_eq!(chip::Rev::from_xid(xid), want, "xid {xid:#x}");
    }
}

#[test]
fn cplus_rx_bit_by_revision() {
    let macstat = [
        chip::Rev::R8168C,
        chip::Rev::R8168CP,
        chip::Rev::R8168D,
        chip::Rev::R8168DP,
        chip::Rev::R8168E,
        chip::Rev::R8168E_VL,
        chip::Rev::R8168F,
        chip::Rev::R8411,
    ];
    for r in macstat {
        assert_eq!(r.cplus_rx_bit(), regs::CPLUS_MACSTAT_DIS, "{r:?}");
    }
    for r in [chip::Rev::R8168G, chip::Rev::R8168H, chip::Rev::R8411B] {
        assert_eq!(r.cplus_rx_bit(), regs::CPLUS_RX, "{r:?}");
    }
}

#[test]
fn jumbo_bit_by_revision() {
    assert_eq!(chip::Rev::R8168E.jumbo_bit1(), regs::CFG4_JUMBO1_8168E);
    assert_eq!(chip::Rev::R8168G.jumbo_bit1(), regs::CFG4_JUMBO1);
}

// --- Descriptor golden values ----------------------------------------------

#[test]
fn tx_desc_golden() {
    // OWN | EOR | FS | LS | length 1514, no VLAN, address 0x1234_5678_9ABC_DEF0.
    let d = desc::tx_desc(1514, true, 0x1234_5678_9ABC_DEF0);
    assert_eq!(
        d[0],
        desc::OWN | desc::EOR | desc::FS | desc::LS | 1514,
        "word0 flags and length"
    );
    assert_eq!(d[1], 0, "word1: no VLAN");
    assert_eq!(d[2], 0x9ABC_DEF0, "low 32 of the address");
    assert_eq!(d[3], 0x1234_5678, "high 32 of the address");
    assert!(desc::owned(d[0]));
}

#[test]
fn tx_desc_no_eor() {
    let d = desc::tx_desc(64, false, 0x0000_0000_0000_1000);
    assert_eq!(d[0], desc::OWN | desc::FS | desc::LS | 64);
}

#[test]
fn rx_desc_golden() {
    // A 1600-byte buffer, not the last slot.
    let d = desc::rx_desc(1600, false, 0x0000_0000_ABCD_0000);
    assert_eq!(d[0], desc::OWN | 1600, "OWN plus the buffer size");
    assert_eq!(d[1], 0);
    assert_eq!(d[2], 0xABCD_0000);
    assert_eq!(d[3], 0);
    // The last slot carries EOR.
    let d = desc::rx_desc(1600, true, 0);
    assert_eq!(d[0], desc::OWN | desc::EOR | 1600);
}

#[test]
fn rearm_preserves_eor() {
    // Status word: OWN cleared, EOR set, length 1518, no errors.
    let status = desc::EOR | desc::LS | 1518;
    let armed = desc::rearm(status, true, 1600);
    assert_eq!(armed, desc::OWN | desc::EOR | 1600, "re-armed with size, EOR kept");
    let armed = desc::rearm(desc::LS | 64, true, 1600);
    assert_eq!(armed, desc::OWN | 1600, "no EOR, size restored");
}

#[test]
fn rx_info_decodes() {
    let w = desc::LS | desc::FS | 1518
        | (1u32 << 19) // CRC error
        | (2u32 << 17); // PID = 10 (UDP/IP)
    let i = desc::rx_info(w);
    assert_eq!(i.len, 1518);
    assert!(i.last && i.first);
    assert!(i.crc && i.bad());
    assert_eq!(i.pid, 2);
    assert!(!i.runt && !i.watchdog);

    let w = (1u32 << 21) | (1u32 << 20) | (1u32 << 27) | 100;
    let i = desc::rx_info(w);
    assert!(i.error && i.runt && i.mar);
    assert!(i.bad());
}

// --- Software reset state machine -------------------------------------------

#[test]
fn reset_machine_completes() {
    let mut f = FakeRegs::new(regs::XID_8168E);
    let mut rst = chip::Reset::new();
    assert!(rst.idle());

    // Armed: the fake keeps the RST bit set, so the wait must hold.
    match rst.start(&mut f, 0) {
        chip::Step::Wait => {}
        other => panic!("expected Wait after arming, got {other:?}"),
    }
    assert_eq!(f.get8(regs::CMD), regs::CMD_RST, "RST written to the CMD byte");
    assert_eq!(rst.step(&mut f, 5_000), chip::Step::Wait, "still resetting");

    // The chip clears the bit; the machine finishes.
    f.raw(regs::CMD, &[0]);
    assert_eq!(rst.step(&mut f, 6_000), chip::Step::Done(0));
    assert!(rst.idle(), "disarmed after completion");
}

#[test]
fn reset_machine_times_out() {
    let mut f = FakeRegs::new(0);
    let mut rst = chip::Reset::new();
    let _ = rst.start(&mut f, 0);
    assert_eq!(rst.step(&mut f, 9_999), chip::Step::Wait);
    assert_eq!(rst.step(&mut f, 10_001), chip::Step::TimedOut);
}

// --- PHYAR protocol ---------------------------------------------------------

#[test]
fn phyar_read_protocol() {
    let mut f = FakeRegs::new(0);
    // BMSR = LINK | AN_COMPLETE (0x0004 | 0x0020).
    let mut op = chip::PhyOp::read(&mut f, super::rtl8111::PHY_BMSR);
    let v = f.get32(regs::PHYAR);
    assert_eq!(v, 1 << 16, "read request: reg address, flag clear");
    assert_eq!(op.step(&mut f, 0), chip::Step::Wait, "flag not set yet");
    f.raw(regs::PHYAR, &0x8000_0024u32.to_le_bytes());
    assert_eq!(op.step(&mut f, 100), chip::Step::Done(0x0024));
}

#[test]
fn phyar_write_protocol() {
    let mut f = FakeRegs::new(0);
    let val = super::rtl8111::BMCR_AN_ENABLE | super::rtl8111::BMCR_AN_RESTART;
    let mut op = chip::PhyOp::write(&mut f, super::rtl8111::PHY_BMCR, val);
    assert_eq!(f.get32(regs::PHYAR), 0x8000_1200, "write request: flag set");
    assert_eq!(op.step(&mut f, 0), chip::Step::Wait, "flag still set");
    f.raw(regs::PHYAR, &0x0000_1200u32.to_le_bytes());
    assert_eq!(op.step(&mut f, 100), chip::Step::Done(0));
}

#[test]
fn phyar_timeout() {
    let mut f = FakeRegs::new(0);
    let mut op = chip::PhyOp::write(&mut f, super::rtl8111::PHY_BMCR, 0);
    assert_eq!(op.step(&mut f, 0), chip::Step::Wait);
    assert_eq!(op.step(&mut f, 2_501), chip::Step::TimedOut);
}

// --- Full init, 8168E -------------------------------------------------------

fn bring_up(xid: u32, mac: [u8; 6]) -> (FakeRegs, FakeDma, Nic) {
    let mut f = FakeRegs::new(xid);
    let mut d = FakeDma::new(1 << 20);
    let mut nic = Nic::new(&f, &mut d, mac, "rtl8111").expect("rings allocate");
    let mut now: u64 = 0;
    for _ in 0..128 {
        // Emulate the hardware: RST self-clears on the next tick; a PHYAR
        // write completes (flag clears); a PHYAR read request completes with
        // AN done and link up.
        if f.get8(regs::CMD) & regs::CMD_RST != 0 {
            f.raw(regs::CMD, &[0x00]);
        }
        let p = f.get32(regs::PHYAR);
        if p & regs::PHYAR_BUSY != 0 {
            f.raw(regs::PHYAR, &(p & !regs::PHYAR_BUSY).to_le_bytes());
        } else if p >> 16 != 0 {
            f.raw(regs::PHYAR, &(regs::PHYAR_BUSY | (1 << 2) | (1 << 5) | (1 << 16)).to_le_bytes());
        }
        f.raw(regs::PHY_STATUS, &[0x01 | 0x02 | 0x10]); // FDX | LINK | 1000
        if nic.init(&mut f, &mut d, now) {
            break;
        }
        now += 1_000;
    }
    assert!(now < 128_000, "init must finish within the bounded waits");
    (f, d, nic)
}

#[test]
fn init_8168e_programs_the_chip() {
    let mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    let (f, d, nic) = bring_up(regs::XID_8168E, mac);
    assert_eq!(nic.rev, chip::Rev::R8168E);
    assert!(nic.link_up, "link from GMediaStat");
    assert_eq!(nic.link.mbps, 1000);
    assert!(nic.link.full);

    let cplus = f.get16(regs::CPLUS);
    assert_eq!(
        cplus,
        regs::CPLUS_TX | regs::CPLUS_MRW | regs::CPLUS_RXCSUM | regs::CPLUS_MACSTAT_DIS,
        "C+CR key for 8168E"
    );
    assert_eq!(f.get8(regs::EECMD), regs::EEM_OFF, "9346 locked again");
    // The station address: two dword-only writes at 0x0000 and 0x0004 (8168B Table 1).
    assert_eq!(
        f.get32(regs::IDR0),
        u32::from(mac[0]) | u32::from(mac[1]) << 8 | u32::from(mac[2]) << 16 | u32::from(mac[3]) << 24,
        "MAC lo dword"
    );
    assert_eq!(
        f.get32(regs::IDR4),
        u32::from(mac[4]) | u32::from(mac[5]) << 8,
        "MAC hi dword"
    );
    assert_eq!(f.get32(regs::RDSAR_HI), (nic.rx.phys >> 32) as u32);
    assert_eq!(f.get32(regs::RDSAR), (nic.rx.phys & 0xFFFF_FFFF) as u32);
    assert_eq!(f.get32(regs::TNPDS + 4), (nic.tx.phys >> 32) as u32);
    assert_eq!(f.get32(regs::TNPDS), (nic.tx.phys & 0xFFFF_FFFF) as u32);
    assert_eq!(f.get8(regs::MTPS), regs::MTPS_1522);
    assert_eq!(f.get16(regs::RMS), 2048);
    assert_eq!(
        f.get32(regs::TCR),
        regs::TCR_IFG_STD | regs::TCR_MXDMA_2048 | regs::XID_8168E,
        "Tx config + XID survives"
    );
    assert_eq!(
        f.get32(regs::RCR),
        regs::RCR_RXFTH_NONE | regs::RCR_MXDMA_UNLIM | regs::RCR_ACCEPT_STD
    );
    assert_eq!(f.get8(regs::CMD), regs::CMD_RUN, "engines on");
    assert_eq!(f.get16(regs::IMR), chip::DEFAULT_IMR);
    assert_eq!(f.get16(regs::ISR), 0, "stale ISR cleared");
    assert_eq!(f.get32(regs::TIMER_INT), 0, "mitigation timer off at init");
    assert_eq!(f.get8(regs::CFG1), regs::CFG1_DRVLOAD, "driver-load flag last");
    // The RX ring was pre-armed: every descriptor is owned by the NIC.
    for i in 0..nic.rx.len() {
        let w = get_desc(&d, nic.rx.desc_virt(i));
        assert!(desc::owned(w[0]), "rx slot {i} armed");
        assert_eq!(w[0] & 0x3FFF, 1600, "buffer size in the descriptor");
    }
    let last = get_desc(&d, nic.rx.desc_virt(nic.rx.len() - 1))[0];
    assert_ne!(last & desc::EOR, 0, "EOR on the last RX slot");
}

// --- TX batching and reclaim ------------------------------------------------

#[test]
fn tx_batch_costs_one_doorbell() {
    let (mut f, mut d, mut nic) = bring_up(regs::XID_8168E, [0; 6]);
    let mut frame = vec![0u8; 1514];
    for (i, b) in frame.iter_mut().enumerate() {
        *b = (i & 0xFF) as u8;
    }
    for _ in 0..5 {
        assert!(nic.transmit(&mut d, &frame), "ring has room");
    }
    assert_eq!(f.writes_to(regs::TP_POLL), 0, "no doorbell before flush");
    assert_eq!(
        eor_slots(&d, &mut nic.tx),
        vec![],
        "a posted frame carries no EOR until its batch is closed - EOR on every descriptor is one transmit and one interrupt per frame"
    );
    assert_eq!(nic.flush(&mut d, &mut f), 5, "the flush reports the batch it closed");
    assert_eq!(f.writes_to(regs::TP_POLL), 1, "one doorbell per batch");
    assert_eq!(
        eor_slots(&d, &mut nic.tx),
        vec![4],
        "EOR marks the last descriptor of the batch, which is what emits the other four"
    );

    // The NIC consumes: clear OWN on the five queued descriptors.
    for i in 0..5 {
        let w = get_desc(&d, nic.tx.desc_virt(i));
        assert_eq!(w[0] & 0xFFFF, 1514, "length in the descriptor");
        put_desc(&mut d, nic.tx.desc_virt(i), [w[0] & !desc::OWN, w[1], w[2], w[3]]);
    }
    assert_eq!(nic.reclaim_tx(&mut d), 5);
    assert!(!nic.tx.full());
}

/// Slots of the TX ring currently carrying EOR.
fn eor_slots(d: &FakeDma, tx: &mut TxRing) -> Vec<usize> {
    (0..tx.len())
        .filter(|i| get_desc(d, tx.desc_virt(*i))[0] & desc::EOR != 0)
        .collect()
}

/// The rule this whole driver exists to get right, and the one a boardless
/// development cycle cannot see: a descriptor in memory is not a transmitted
/// frame. The chip only looks at its transmit ring when TPPoll is written, so a
/// driver that posts descriptors and never rings the doorbell accepts every
/// frame, reclaims every descriptor on the wrap, reports a busy and healthy
/// transmitter, and puts nothing on the wire. The stack therefore has to say
/// where a batch ends (`Device::kick`), and the driver has to answer it.
#[test]
fn a_batch_without_a_doorbell_is_not_a_transmit() {
    let (mut f, mut d, mut nic) = bring_up(regs::XID_8168E, [0; 6]);
    let frame = vec![0xAAu8; 60];
    assert!(nic.transmit(&mut d, &frame));
    assert_eq!(f.writes_to(regs::TP_POLL), 0, "transmit alone must not touch the doorbell");
    assert_eq!(nic.flush(&mut d, &mut f), 1, "one frame was posted");
    assert_eq!(f.writes_to(regs::TP_POLL), 1, "and it went out behind one write");
    assert_eq!(nic.flush(&mut d, &mut f), 0, "an empty batch is not a transmit");
    assert_eq!(f.writes_to(regs::TP_POLL), 1, "so it costs no doorbell either");
}

/// Two batches are two doorbells and two EOR stamps, one per boundary. A batch
/// closed at the ring's last slot rather than its own is the bug this replaces:
/// EOR used to be set when the slot index was `count - 1`, which is a wrap and
/// not an end, so all but one frame in every 1024 waited for the ring to come
/// around and collect them.
#[test]
fn each_batch_closes_at_its_own_end() {
    let (mut f, mut d, mut nic) = bring_up(regs::XID_8168E, [0; 6]);
    let frame = vec![0x5Au8; 64];
    for _ in 0..3 {
        assert!(nic.transmit(&mut d, &frame));
    }
    nic.flush(&mut d, &mut f);
    for _ in 0..2 {
        assert!(nic.transmit(&mut d, &frame));
    }
    nic.flush(&mut d, &mut f);
    assert_eq!(f.writes_to(regs::TP_POLL), 2, "one doorbell each");
    assert_eq!(eor_slots(&d, &mut nic.tx), vec![2, 4], "EOR at each boundary, nowhere else");
}

/// The frame and its descriptor live in different blocks, and a test that only
/// looks at the descriptor cannot tell. Posting a frame used to write it at the
/// descriptor's own address, 16 bytes at the head of a 2 KiB block: the slot just
/// written looked correct because the descriptor was stored over the payload, and
/// the following three descriptors held packet bytes until their turn came. With
/// the 128-slot ring that is the whole transmit path written over, one slot at a
/// time, by the frames it is supposed to describe.
#[test]
fn a_frame_lands_in_its_buffer_and_touches_no_other_descriptor() {
    let (mut f, mut d, mut nic) = bring_up(regs::XID_8168E, [0; 6]);
    let frame = vec![0x5Au8; 64];
    let words: Vec<u32> = (0..nic.tx.len())
        .map(|i| get_desc(&d, nic.tx.desc_virt(i))[0])
        .collect();
    assert!(words.iter().all(|w| *w == 0), "an unused ring holds no payload");
    assert!(nic.transmit(&mut d, &frame));
    nic.flush(&mut d, &mut f);
    let after: Vec<u32> = (0..nic.tx.len())
        .map(|i| get_desc(&d, nic.tx.desc_virt(i))[0])
        .collect();
    assert_eq!(
        &after[1..],
        &words[1..],
        "one frame in slot 0 changed slot 0 and nothing else"
    );
    let mut buf = vec![0u8; 64];
    d.read(nic.tx.buf_virt(0), &mut buf);
    assert_eq!(buf, frame, "the bytes went to the buffer the descriptor points at");
    assert_eq!(get_desc(&d, nic.tx.desc_virt(0))[0] & 0xFFFF, 64, "length");
}

#[test]
fn tx_full_refuses() {
    let mut d = FakeDma::new(1 << 20);
    let mut tx = TxRing::new(&mut d, 4, 1600).unwrap();
    let f = [1u8; 10];
    for _ in 0..4 {
        assert!(tx.transmit(&mut d, &f));
    }
    assert!(tx.full());
    assert!(!tx.transmit(&mut d, &f), "full ring refuses");
    assert!(!tx.transmit(&mut d, &vec![0u8; 1601]), "oversized frame refuses");
}

// --- RX inject, order, error drop -------------------------------------------

fn inject(dma: &mut FakeDma, nic: &Nic, slot: usize, frame: &[u8], w0_extra: u32) {
    // (body below)
    dma.mem[nic.rx.buf_virt(slot)..nic.rx.buf_virt(slot) + frame.len()].copy_from_slice(frame);
    let w0 = desc::FS | desc::LS | frame.len() as u32 | w0_extra;
    put_desc(dma, nic.rx.desc_virt(slot), [w0, 0, 0, 0]);
}

#[test]
fn rx_in_order_and_rearmed() {
    let (f, mut d, mut nic) = bring_up(regs::XID_8168E, [0; 6]);
    let _ = f;
    let f0 = vec![0xAAu8; 64];
    let f1 = vec![0xBBu8; 128];
    inject(&mut d, &nic, 0, &f0, 0);
    inject(&mut d, &nic, 1, &f1, 0);

    let mut out = [0u8; 1600];
    let n = nic.receive(&mut d, &mut out).expect("first frame");
    assert_eq!(&out[..n], &f0[..], "exact bytes, in order");
    let n = nic.receive(&mut d, &mut out).expect("second frame");
    assert_eq!(&out[..n], &f1[..]);
    assert!(nic.receive(&mut d, &mut out).is_none(), "ring quiescent");
    // Both buffers re-armed with OWN=1 after copy-out.
    for i in 0..2 {
        assert!(desc::owned(get_desc(&d, nic.rx.desc_virt(i))[0]), "slot {i} re-armed");
    }
}

#[test]
fn rx_error_dropped_and_counted() {
    let (f, mut d, mut nic) = bring_up(regs::XID_8168E, [0; 6]);
    let _ = f;
    let bad = vec![0xCCu8; 64];
    let good = vec![0xDDu8; 96];
    inject(&mut d, &nic, 0, &bad, 1 << 19); // CRC error
    inject(&mut d, &nic, 1, &good, 0);
    let mut out = [0u8; 1600];
    let n = nic.receive(&mut d, &mut out).expect("skips the bad one");
    assert_eq!(&out[..n], &good[..]);
    assert_eq!(nic.rx.errors, 1, "error counted");
}

// --- Interrupt mask/unmask and mitigation ------------------------------------

#[test]
fn irq_mask_in_unmask_out() {
    let mut f = FakeRegs::new(0);
    let mut ir = irq::Irq::new(chip::DEFAULT_IMR);
    assert_eq!(f.get16(regs::IMR), 0, "nothing programmed yet");
    ir.enter(&mut f, regs::INT_RX_OK);
    assert_eq!(f.get16(regs::IMR), 0, "masked in the IRQ");
    assert_eq!(ir.pending(), regs::INT_RX_OK);
    assert_eq!(f.get16(regs::ISR), 0, "acknowledged by writing 1 to clear");
    // Not drained yet: the mask stays.
    ir.exit(&mut f, false);
    assert_eq!(f.get16(regs::IMR), 0);
    ir.exit(&mut f, true);
    assert_eq!(f.get16(regs::IMR), chip::DEFAULT_IMR, "unmasked after drain");
    assert_eq!(ir.pending(), 0);
}

/// The idle wake decision: the steady state (ready, link up, nothing
/// pending) asks for no timer at all, because both things that used to need
/// a rhythm - a frame and a link change - arrive by interrupt on the same
/// line. Only the not-ready pipeline and a link that can come back ask for
/// time, and the link check is once a second, not once a millisecond.
#[test]
fn idle_wake_is_event_driven() {
    let now = 1_000_000;
    // A pending flag is the interrupt's signature: come back at once.
    assert_eq!(super::rtl8111::next_wake(true, true, true, now), now, "pending wins");
    // The reset pipeline advances one bounded step per pass at attach; it is
    // short and boot-only, so a tight loop is cheaper than the machinery.
    assert_eq!(super::rtl8111::next_wake(false, true, false, now), now, "not ready comes back now");
    // Link down: the link can come back with nothing to send, so once a
    // second is the cheapest cadence that still notices - a thousand times
    // cheaper than the per-millisecond check it replaced.
    let down = super::rtl8111::next_wake(true, false, false, now);
    assert_eq!(down, now + 1_000_000, "a down link checks once a second (ticks are us here)");
    // The steady state: the one-wake-a-second safety check, until a card run
    // on the 5070 shows the interrupt path holding over a long idle.
    assert_eq!(super::rtl8111::next_wake(true, true, false, now), now + 1_000_000, "ready and up keeps the 1 s safety check (ticks are us here)");
}

#[test]
fn timer_mitigation_value() {
    assert_eq!(irq::timer_value(1_000), 125_000, "1 ms at 8 ns per tick");
    let mut f = FakeRegs::new(0);
    irq::set_mitigation(&mut f, 800);
    assert_eq!(f.get32(regs::TIMER_INT), 100_000);
}
