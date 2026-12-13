use std::collections::HashMap;

use crate::bcm2712::{self as hw, Block, Bus, Setup, Stepping};
use crate::{edid, fdt, iec958};

#[derive(Default)]
struct Fake {
    regs: HashMap<(Block, usize), u32>,
    writes: Vec<(Block, usize, u32)>,
    slot_stuck: bool,
    edid: Vec<u8>,
    segment: usize,
    pointer: usize,
    ddc_log: Vec<(u32, u32, u32, u32, u32)>,
    no_device: bool,
    waited_us: u64,
}

impl Bus for Fake {
    fn read(&mut self, b: Block, off: usize) -> u32 {
        *self.regs.get(&(b, off)).unwrap_or(&0)
    }

    fn write(&mut self, b: Block, off: usize, v: u32) {
        self.writes.push((b, off, v));
        self.regs.insert((b, off), v);
        match (b, off) {
            (Block::Hdmi, hw::RAM_PACKET_CONFIG) if !self.slot_stuck => {
                self.regs.insert((Block::Hdmi, hw::RAM_PACKET_STATUS), v & 0xFFFF);
            }
            (Block::Ddc, hw::DDC_ENABLE) => self.ddc(v),
            _ => {}
        }
    }

    fn delay_us(&mut self, us: u32) {
        self.waited_us += us as u64;
    }
}

impl Fake {
    fn ddc(&mut self, v: u32) {
        if v & hw::DDC_GO == 0 {
            return;
        }
        let chip = self.read(Block::Ddc, hw::DDC_CHIP);
        let kind = self.read(Block::Ddc, hw::DDC_CONTROL);
        let count = self.read(Block::Ddc, hw::DDC_COUNT);
        let tx = self.read(Block::Ddc, hw::DDC_TX);
        self.ddc_log.push((chip, kind, count, v & !hw::DDC_GO, if kind & 3 == hw::DDC_WRITE { tx & 0xFF } else { 0 }));
        let mut status = v | hw::DDC_DONE;
        let segments = self.edid.len().div_ceil(256);
        match (chip, kind & 3) {
            _ if self.no_device => status |= hw::DDC_NACK,
            (0x60, 0) => {
                self.segment = (tx & 0xFF) as usize;
                if self.segment >= segments {
                    status |= hw::DDC_NACK;
                }
            }
            (0xA0, 0) => self.pointer = (tx & 0xFF) as usize,
            (0xA1, 1) => {
                for i in 0..8 {
                    let mut w = 0u32;
                    for k in 0..4 {
                        let at = self.segment * 256 + (self.pointer + 4 * i + k) % 256;
                        w |= (*self.edid.get(at).unwrap_or(&0xFF) as u32) << (8 * k);
                    }
                    self.regs.insert((Block::Ddc, hw::DDC_RX + 4 * i), w);
                }
                self.pointer = (self.pointer + count as usize) % 256;
            }
            _ => status |= hw::DDC_NACK,
        }
        self.regs.insert((Block::Ddc, hw::DDC_ENABLE), status);
    }
}

fn setup(port: usize, rate: u32, stepping: Stepping) -> Setup {
    Setup { port, rate, tmds_hz: 148_500_000, clock_hz: hw::AUDIO_CLOCK_HZ, stepping, b_code: iec958::PREAMBLE_B }
}

fn infoframe_writes() -> Vec<(Block, usize, u32)> {
    let f = iec958::infoframe(2);
    let w = [f[0] as u32 | (f[1] as u32) << 8 | (f[2] as u32) << 16, u32::from_le_bytes([f[3], f[4], f[5], f[6]]), f[7] as u32 | (f[8] as u32) << 8 | (f[9] as u32) << 16, u32::from_le_bytes([f[10], f[11], f[12], f[13]]), 0, 0, 0, 0, 0];
    w.iter().enumerate().map(|(i, &v)| (Block::Packet, 0x90 + 4 * i, v)).collect()
}

#[test]
fn start_sequence_48k_hdmi0_d0() {
    let mut f = Fake::default();
    f.regs.insert((Block::Hdmi, hw::RAM_PACKET_CONFIG), 0x0001_0004);
    hw::start(&mut f, &setup(0, 48_000, Stepping::D0)).unwrap();
    let mut want = vec![
        (Block::Hd, 0x010, 0x0000_8207),
        (Block::Hd, 0x020, 0x0008_CA00),
        (Block::Hd, 0x010, 0x0000_3028),
        (Block::Hd, 0x018, 0x0002_0900),
        (Block::Hd, 0x014, 0x0808_0E1C),
        (Block::Hdmi, 0x0A8, 0x0C00_0003),
        (Block::Hdmi, 0x0A4, 0x0000_0010),
        (Block::Hdmi, 0x0C0, 0x2100_2003),
        (Block::Hdmi, 0x0D0, 0x0100_1800),
        (Block::Hdmi, 0x0D4, 148_500),
        (Block::Hdmi, 0x0D8, 148_500),
        (Block::Hdmi, 0x0C4, 0x0001_0004),
    ];
    want.extend(infoframe_writes());
    want.push((Block::Hdmi, 0x0C4, 0x0001_0014));
    assert_eq!(f.writes, want);
    assert_eq!(f.regs[&(Block::Hdmi, hw::RAM_PACKET_STATUS)] & 0x14, 0x14);
}

#[test]
fn start_sequence_44k1_hdmi1_c0() {
    let mut f = Fake::default();
    f.regs.insert((Block::Hdmi, hw::RAM_PACKET_CONFIG), 0x0001_0014);
    hw::start(&mut f, &setup(1, 44_100, Stepping::C0)).unwrap();
    let mut want = vec![
        (Block::Hd, 0x030, 0x0000_8207),
        (Block::Hd, 0x040, 0x01D4_C030),
        (Block::Hd, 0x030, 0x0000_3028),
        (Block::Hd, 0x038, 0x0002_0800),
        (Block::Hd, 0x034, 0x1010_1C1C),
        (Block::Hdmi, 0x0A8, 0x0C00_0003),
        (Block::Hdmi, 0x0A4, 0x0000_0010),
        (Block::Hdmi, 0x0C0, 0x2100_2003),
        (Block::Hdmi, 0x0D0, 0x0100_1880),
        (Block::Hdmi, 0x0D4, 165_000),
        (Block::Hdmi, 0x0D8, 165_000),
        (Block::Hdmi, 0x0C4, 0x0001_0004),
    ];
    want.extend(infoframe_writes());
    want.push((Block::Hdmi, 0x0C4, 0x0001_0014));
    assert_eq!(f.writes, want);
}

#[test]
fn infoframe_slot_failures_name_themselves() {
    let mut f = Fake { slot_stuck: true, ..Default::default() };
    f.regs.insert((Block::Hdmi, hw::RAM_PACKET_CONFIG), 0x0001_0000);
    assert_eq!(hw::start(&mut f, &setup(0, 48_000, Stepping::D0)), Err(hw::Fault::SlotIdle));
    assert!(f.waited_us >= 100_000 && f.waited_us < 110_000);
    let mut f = Fake { slot_stuck: true, ..Default::default() };
    f.regs.insert((Block::Hdmi, hw::RAM_PACKET_STATUS), 0x10);
    assert_eq!(hw::start(&mut f, &setup(0, 48_000, Stepping::D0)), Err(hw::Fault::SlotBusy));
    assert!(hw::Fault::SlotIdle.text().contains("RAM_PACKET_STATUS bit 4"));
    let mut f = Fake::default();
    assert_eq!(hw::start(&mut f, &setup(0, 12_345, Stepping::D0)), Err(hw::Fault::Rate));
    assert!(f.writes.is_empty());
}

#[test]
fn infoframe_layout_and_checksum() {
    let f = iec958::infoframe(2);
    let w = hw::infoframe_words(&f);
    assert_eq!(w[0], 0x000A_0184);
    assert_eq!(w[1] & 0xFF00, 0x0100);
    let sum = f.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    assert_eq!(sum, 0);
    assert!(w[4..].iter().all(|&x| x == 0));
    assert_eq!(hw::slot_offset(hw::AUDIO_SLOT), 0x90);
}

#[test]
fn stop_and_status_sequences() {
    let mut f = Fake::default();
    f.regs.insert((Block::Hdmi, hw::RAM_PACKET_CONFIG), 0x0001_0014);
    hw::stop(&mut f, 0);
    assert_eq!(f.writes, vec![(Block::Hd, 0x10, 0x8006), (Block::Hdmi, 0xC4, 0x0001_0004), (Block::Hd, 0x10, 1), (Block::Hd, 0x10, 2), (Block::Hd, 0x10, 0x200)]);
    let mut f = Fake::default();
    f.regs.insert((Block::Hd, 0x30), 0x3028 | hw::MAI_ERRORE | hw::MAI_DLATE | hw::MAI_EMPTY);
    let ctl = hw::clear_status(&mut f, 1);
    assert_eq!(ctl & hw::MAI_STICKY, hw::MAI_ERRORE | hw::MAI_DLATE);
    assert_eq!(f.writes, vec![(Block::Hd, 0x30, 0x3028 | hw::MAI_ERRORE | hw::MAI_DLATE)]);
    let mut f = Fake::default();
    f.regs.insert((Block::Dvp, hw::DVP_CLOCK_GATE), 0x18);
    assert!(hw::audio_clock_on(&mut f, 0));
    assert_eq!(f.writes, vec![(Block::Dvp, 0x08, 0x10)]);
    assert!(!hw::audio_clock_on(&mut f, 0));
    assert!(f.writes.iter().all(|w| !(w.0 == Block::Dvp && w.1 == 0x04)));
}

#[test]
fn sample_clock_dividers() {
    assert_eq!(hw::mai_smp(108_000_000, 48_000), Some(0x0008_CA00));
    assert_eq!(hw::mai_smp(108_000_000, 44_100), Some(0x01D4_C030));
    assert_eq!(hw::mai_smp(108_000_000, 32_000), Some(0x000D_2F00));
    assert_eq!(hw::mai_fmt(48_000), Some(0x0002_0900));
    assert_eq!(hw::mai_fmt(44_100), Some(0x0002_0800));
    assert_eq!(hw::mai_fmt(12_345), None);
    let v = hw::mai_smp(108_000_000, 96_000).unwrap();
    let (n, m) = ((v >> 8) as u64, (v & 0xFF) as u64 + 1);
    assert_eq!(n * 96_000, 108_000_000 * m);
}

#[test]
fn cts_maths_and_clock_readback() {
    assert_eq!(hw::cts(148_500_000, iec958::acr_n(48_000), 48_000), 148_500);
    assert_eq!(hw::cts(148_500_000, iec958::acr_n(44_100), 44_100), 165_000);
    assert_eq!(hw::cts(74_250_000, iec958::acr_n(48_000), 48_000), 74_250);
    assert_eq!(hw::cts(594_000_000, iec958::acr_n(48_000), 48_000), 594_000);
    assert_eq!(hw::crp_cfg(6144), 0x0100_1800);
    assert_eq!(hw::crp_cfg(6272), 0x0100_1880);
    let rm = (2_970_000_000u64 * (1 << 21) / 54_000_000) as u32;
    assert_eq!(hw::tmds_from_pll(rm | 1 << 31, 2 | 1 << 10), Some(148_500_000));
    assert_eq!(hw::tmds_from_pll(rm, 0), None);
    assert_eq!(hw::tmds_from_pll(0, 2), None);
    assert_eq!(hw::snap_clock(148_480_000), 148_500_000);
    assert_eq!(hw::snap_clock(148_360_000), 148_351_648);
    assert_eq!(hw::snap_clock(100_000_000), 100_000_000);
    assert!(hw::plausible_clock(148_500_000) && !hw::plausible_clock(5_000_000) && !hw::plausible_clock(2_000_000_000));
    assert_eq!(hw::clock_for_size(1920, 1080), Some(148_500_000));
    let mut base = [0u8; 128];
    base[54] = 0x02;
    base[55] = 0x3A;
    assert_eq!(hw::dtd_clock(&base), Some(148_500_000));
}

#[test]
fn stepping_thresholds() {
    assert_eq!(hw::stepping_of(0x53), Some(Stepping::C0));
    assert_eq!(hw::stepping_of(0x1254), Some(Stepping::D0));
    assert_eq!(hw::stepping_of(0x40), None);
    assert_eq!(hw::mai_thr(Stepping::C0), 0x1010_1C1C);
    assert_eq!(hw::mai_thr(Stepping::D0), 0x0808_0E1C);
}

const HDMI0_CELL: u32 = 0x41FA_000A;
const HDMI1_CELL: u32 = 0x41FA_0011;

#[test]
fn dma_cell_and_control_values() {
    let c0 = hw::dma_cell(HDMI0_CELL);
    let c1 = hw::dma_cell(HDMI1_CELL);
    assert_eq!((c0.dreq, c1.dreq), (10, 17));
    assert_eq!(c0.ti(false), 0x0000_9404);
    assert_eq!(c0.ti(true), 0x0000_9405);
    assert_eq!(c1.ti(false), 0x0000_A204);
    assert_eq!(c1.ti(true), 0x0000_A205);
    assert_eq!(c0.srci(0x2000_0000), 0x0000_5300);
    assert_eq!(c0.srci(0x1_2000_0000), 0x0000_5301);
    assert_eq!(c0.desti(0x10_7C72_001C), 0x0000_0310);
    assert_eq!(c0.cs(), 0x00FA_0301);
}

#[test]
fn dma_ring_chains_and_wraps() {
    let cell = hw::dma_cell(HDMI0_CELL);
    let (cbs, buf, period) = (0x0200_0000u64, 0x0200_1000u64, 7680u32);
    let ring = hw::ring(cbs, buf, 4, period, 0x10_7C72_001C, &cell);
    assert_eq!(ring.len(), 4);
    for (i, cb) in ring.iter().enumerate() {
        let src = buf + i as u64 * period as u64;
        let next = cbs + 32 * ((i as u64 + 1) % 4);
        assert_eq!(*cb, [0x9405, src as u32, 0x5300, 0x7C72_001C, 0x0310, period, (next >> 5) as u32, 0]);
    }
    assert_eq!(ring[3][6] << 5, cbs as u32);
    assert_eq!(hw::playing((cbs >> 5) as u32, cbs, 4), Some(0));
    assert_eq!(hw::playing(((cbs + 96) >> 5) as u32, cbs, 4), Some(3));
    assert_eq!(hw::playing(((cbs + 128) >> 5) as u32, cbs, 4), None);
    assert_eq!(hw::playing(0, cbs, 4), None);
    assert_eq!(hw::position((buf + 100) as u32, 0x5300, buf, 4 * period as usize), Some(100));
    assert_eq!(hw::position((buf - 4) as u32, 0x5300, buf, 4 * period as usize), None);
    assert!(period % 16 == 0 && buf % 16 == 0 && cbs % 32 == 0);
}

#[test]
fn dma_start_ack_and_stop() {
    let cell = hw::dma_cell(HDMI0_CELL);
    let mut f = Fake::default();
    hw::dma_start(&mut f, 0x0200_0000, &cell);
    assert_eq!(f.writes, vec![(Block::Dma, hw::DMA_CB, 0x0010_0000), (Block::Dma, hw::DMA_CS, 0x00FA_0301)]);
    f.writes.clear();
    f.regs.insert((Block::Dma, hw::DMA_CS), 0x00FA_0305);
    hw::dma_ack(&mut f, &cell);
    assert_eq!(f.writes, vec![(Block::Dma, hw::DMA_CS, 0x00FA_0305)]);
    f.writes.clear();
    f.regs.insert((Block::Dma, hw::DMA_CS), 0x00FA_0301);
    assert!(hw::dma_stop(&mut f));
    assert_eq!(f.writes, vec![(Block::Dma, hw::DMA_CS, 0x00FA_0300), (Block::Dma, hw::DMA_CS, 0x300), (Block::Dma, hw::DMA_DEBUG, 1 << 23)]);
    let mut idle = Fake::default();
    assert!(hw::dma_stop(&mut idle));
    assert!(idle.writes.is_empty());
}

#[test]
fn dma_channel_choice_skips_firmware_channel() {
    assert_eq!(hw::channel_of(0x07C0, |_| false), Some(10));
    assert_eq!(hw::channel_of(0x0FC0, |_| false), Some(10));
    assert_eq!(hw::channel_of(0x07C0, |c| c == 10), Some(9));
    assert_eq!(hw::channel_of(0x0800, |_| false), None);
    assert_eq!(hw::channel_of(0x003F, |_| false), None);
}

struct Dtb {
    structs: Vec<u8>,
    strings: Vec<u8>,
}

impl Dtb {
    fn new() -> Self {
        Self { structs: Vec::new(), strings: Vec::new() }
    }
    fn word(&mut self, v: u32) {
        self.structs.extend_from_slice(&v.to_be_bytes());
    }
    fn begin(&mut self, name: &str) -> &mut Self {
        self.word(1);
        self.structs.extend_from_slice(name.as_bytes());
        self.structs.push(0);
        while self.structs.len() % 4 != 0 {
            self.structs.push(0);
        }
        self
    }
    fn end(&mut self) -> &mut Self {
        self.word(2);
        self
    }
    fn prop(&mut self, name: &str, value: &[u8]) -> &mut Self {
        let off = self.strings.len() as u32;
        self.strings.extend_from_slice(name.as_bytes());
        self.strings.push(0);
        self.word(3);
        self.word(value.len() as u32);
        self.word(off);
        self.structs.extend_from_slice(value);
        while self.structs.len() % 4 != 0 {
            self.structs.push(0);
        }
        self
    }
    fn cells(&mut self, name: &str, v: &[u32]) -> &mut Self {
        let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_be_bytes()).collect();
        self.prop(name, &bytes)
    }
    fn strs(&mut self, name: &str, v: &[&str]) -> &mut Self {
        let mut bytes = Vec::new();
        for s in v {
            bytes.extend_from_slice(s.as_bytes());
            bytes.push(0);
        }
        self.prop(name, &bytes)
    }
    fn finish(&mut self) -> Vec<u8> {
        self.word(9);
        let off_struct = 40 + 16;
        let off_strings = off_struct + self.structs.len();
        let total = off_strings + self.strings.len();
        let mut out = Vec::new();
        for v in [0xd00d_feed, total as u32, off_struct as u32, off_strings as u32, 40, 17, 16, 0, self.strings.len() as u32, self.structs.len() as u32] {
            out.extend_from_slice(&u32::to_be_bytes(v));
        }
        out.extend_from_slice(&[0; 16]);
        out.extend_from_slice(&self.structs);
        out.extend_from_slice(&self.strings);
        out
    }
}

fn pi5_tree() -> Vec<u8> {
    let mut d = Dtb::new();
    d.begin("").cells("#address-cells", &[2]).cells("#size-cells", &[2]);
    d.begin("axi").cells("#address-cells", &[2]).cells("#size-cells", &[2]).prop("ranges", &[]);
    d.begin("gic").strs("compatible", &["arm,gic-400"]).cells("#interrupt-cells", &[3]).cells("phandle", &[1]).end();
    d.begin("dma@10600")
        .strs("compatible", &["brcm,bcm2712-dma"])
        .cells("reg", &[0x10, 0x0001_0600, 0, 0x600])
        .cells("phandle", &[5])
        .cells("interrupt-parent", &[1])
        .cells("interrupts", &(0..6).flat_map(|i| [0, 86 + i, 4]).collect::<Vec<u32>>())
        .strs("interrupt-names", &["dma6", "dma7", "dma8", "dma9", "dma10", "dma11"])
        .cells("brcm,dma-channel-mask", &[0x07C0])
        .end();
    d.begin("hvs@7c580000").strs("compatible", &["brcm,bcm2712-hvs"]).cells("reg", &[0x10, 0x7C58_0000, 0, 0x1000]).end();
    d.begin("soc").strs("compatible", &["simple-bus"]).cells("#address-cells", &[1]).cells("#size-cells", &[1]).cells("ranges", &[0, 0x10, 0, 0x8000_0000]);
    for (i, (hdmi, hd_data, cell, ddc)) in [(0x7C70_1400u32, 0x7C72_0000u32, HDMI0_CELL, 7u32), (0x7C70_6400, 0x7C72_0000, HDMI1_CELL, 9)].iter().enumerate() {
        d.begin(&format!("hdmi@{hdmi:x}"))
            .strs("compatible", &[&format!("brcm,bcm2712-hdmi{i}")])
            .strs("status", &["disabled"])
            .cells("reg", &[*hdmi, 0x300, hdmi - 0x400, 0x200, hdmi + 0x900, 0x300, hdmi + 0xC00, 0x80, hdmi + 0x2400, 0x200, *hd_data, 0x100])
            .strs("reg-names", &["hdmi", "dvp", "phy", "rm", "packet", "hd"])
            .cells("dmas", &[5, *cell])
            .strs("dma-names", &["audio-rx"])
            .cells("ddc", &[*ddc])
            .end();
    }
    d.begin("i2c@7d508200").strs("compatible", &["brcm,brcmstb-i2c"]).cells("reg", &[0x7D50_8200, 0x58]).cells("phandle", &[7]).end();
    d.begin("i2c@7d508280").strs("compatible", &["brcm,brcmstb-i2c"]).cells("reg", &[0x7D50_8280, 0x58]).cells("phandle", &[9]).strs("status", &["disabled"]).end();
    d.begin("clock").strs("compatible", &["brcm,brcm2711-dvp"]).cells("reg", &[0x7C70_0000, 0x10]).cells("clocks", &[8]).end();
    d.end();
    d.begin("clk-108M").strs("compatible", &["fixed-clock"]).cells("clock-frequency", &[108_000_000]).cells("phandle", &[8]).end();
    d.end();
    d.end();
    d.finish()
}

#[test]
fn tree_finds_disabled_hdmi_and_translates() {
    let blob = pi5_tree();
    let t = fdt::Tree::parse(&blob).unwrap();
    let h0 = t.compatible("brcm,bcm2712-hdmi0");
    assert_eq!(h0.len(), 1);
    let h0 = h0[0];
    assert!(!t.enabled(h0));
    assert_eq!(t.reg_named(h0, "hdmi"), Some((0x10_7C70_1400, 0x300)));
    assert_eq!(t.reg_named(h0, "hd"), Some((0x10_7C72_0000, 0x100)));
    assert_eq!(t.reg_named(h0, "packet"), Some((0x10_7C70_3800, 0x200)));
    assert_eq!(t.reg_named(h0, "rm"), Some((0x10_7C70_2000, 0x80)));
    let h1 = t.compatible("brcm,bcm2712-hdmi1")[0];
    assert_eq!(t.reg_named(h1, "hdmi"), Some((0x10_7C70_6400, 0x300)));
    let ddc = t.by_phandle(t.u32_of(h1, "ddc").unwrap()).unwrap();
    assert_eq!(t.regs(ddc), vec![(0x10_7D50_8280, 0x58)]);
    let dvp = t.compatible("brcm,brcm2711-dvp")[0];
    assert_eq!(t.regs(dvp)[0].0, 0x10_7C70_0000);
    let clk = t.by_phandle(t.u32_of(dvp, "clocks").unwrap()).unwrap();
    assert_eq!(t.u32_of(clk, "clock-frequency"), Some(108_000_000));
    let hvs = t.compatible("brcm,bcm2712-hvs")[0];
    assert_eq!(t.regs(hvs)[0].0, 0x10_7C58_0000);
}

#[test]
fn dreq_and_dma_irq_from_tree() {
    let blob = pi5_tree();
    let t = fdt::Tree::parse(&blob).unwrap();
    for (name, dreq, data) in [("brcm,bcm2712-hdmi0", 10, 0x10_7C72_001Cu64), ("brcm,bcm2712-hdmi1", 17, 0x10_7C72_003C)] {
        let h = t.compatible(name)[0];
        let dmas = t.u32s(h, "dmas");
        assert_eq!(dmas.len(), 2);
        let ctl = t.by_phandle(dmas[0]).unwrap();
        assert!(t.is_compatible(ctl, "brcm,bcm2712-dma"));
        assert_eq!(hw::dma_cell(dmas[1]).dreq, dreq);
        let port = if dreq == 10 { 0 } else { 1 };
        assert_eq!(t.reg_named(h, "hd").unwrap().0 + hw::MAI_DATA[port] as u64, data);
        let (base, _) = t.regs(ctl)[0];
        assert_eq!(base, 0x10_0001_0600);
        let ch = hw::channel_of(t.u32_of(ctl, "brcm,dma-channel-mask").unwrap(), |_| false).unwrap();
        assert_eq!((base & !0xFFF) + ch as u64 * 0x100, 0x10_0001_0A00);
        assert_eq!(t.irq_named(ctl, &format!("dma{ch}")), Some(32 + 90));
        assert_eq!(t.irq_named(ctl, "dma6"), Some(32 + 86));
    }
}

fn test_edid(blocks: usize) -> Vec<u8> {
    let mut base = [0u8; 128];
    base[..8].copy_from_slice(&[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
    base[54..56].copy_from_slice(&14850u16.to_le_bytes());
    base[56] = 0x80;
    base[58] = 0x70;
    base[59] = 0x38;
    base[61] = 0x40;
    base[72..77].copy_from_slice(&[0, 0, 0, 0xFC, 0]);
    base[77..90].copy_from_slice(b"TEST TV\n     ");
    base[126] = (blocks - 1) as u8;
    let mut out = vec![];
    let fix = |b: &mut [u8; 128]| {
        b[127] = 0;
        let s = b.iter().fold(0u8, |a, &x| a.wrapping_add(x));
        b[127] = 0u8.wrapping_sub(s);
    };
    fix(&mut base);
    out.extend_from_slice(&base);
    for i in 1..blocks {
        let mut ext = [0u8; 128];
        ext[0] = 0x02;
        ext[1] = 3;
        ext[2] = 8;
        ext[3] = 0x40;
        ext[4] = 0x23;
        ext[5..8].copy_from_slice(&[0x09, 0x07, 0x07]);
        ext[100] = i as u8;
        fix(&mut ext);
        out.extend_from_slice(&ext);
    }
    out
}

#[test]
fn ddc_reads_edid_in_chunks() {
    let mut f = Fake { edid: test_edid(2), ..Default::default() };
    let blocks = hw::ddc_edid(&mut f, 3).unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(&blocks.concat()[..], &f.edid[..]);
    assert_eq!(f.regs[&(Block::Ddc, hw::DDC_CONTROL_HIGH)], 0x40);
    let block = |offset: u32| vec![(0xA0, 0xD0, 1, 0x50, offset), (0xA1, 0xD1, 32, 0x10, 0), (0xA1, 0xD1, 32, 0x30, 0), (0xA1, 0xD1, 32, 0x30, 0), (0xA1, 0xD1, 32, 0x20, 0)];
    assert_eq!(f.ddc_log, [block(0), block(128)].concat());
    let refs: Vec<&[u8]> = blocks.iter().map(|b| b.as_slice()).collect();
    let a = edid::parse(&refs).unwrap();
    assert_eq!(a.name, "TEST TV");
    assert!(edid::has_audio(&a));
    assert_eq!(a.lpcm[0].rates, vec![32_000, 44_100, 48_000]);
    assert_eq!(hw::dtd_clock(&blocks[0]), Some(148_500_000));
}

#[test]
fn ddc_uses_segment_pointer_past_256_bytes() {
    let mut f = Fake { edid: test_edid(4), ..Default::default() };
    let blocks = hw::ddc_edid(&mut f, 1).unwrap();
    assert_eq!(blocks.len(), 4);
    assert_eq!(blocks[3][100], 3);
    let seg: Vec<_> = f.ddc_log.iter().filter(|l| l.0 == 0x60).collect();
    assert_eq!(seg.len(), 2);
    assert_eq!(*seg[0], (0x60, 0xD0, 1, 0x50, 1));
}

#[test]
fn ddc_failures_name_the_step() {
    let mut f = Fake { edid: test_edid(1), no_device: true, ..Default::default() };
    let e = hw::ddc_edid(&mut f, 2).unwrap_err();
    assert_eq!(e, hw::DdcFault::Nack("offset write"));
    assert!(e.text().contains("offset write"));
    assert_eq!(f.ddc_log.len(), 2);
    let mut bad = test_edid(1);
    bad[10] ^= 1;
    let mut f = Fake { edid: bad, ..Default::default() };
    assert_eq!(hw::ddc_edid(&mut f, 1), Err(hw::DdcFault::Checksum(0)));
}

#[test]
fn block_start_code_matches_packet_config() {
    assert_eq!(iec958::PREAMBLE_B, 8);
    assert_eq!(hw::packet_config(iec958::PREAMBLE_B), 0x2100_2003);
    let mut fr = iec958::Framer::new(48_000, 16);
    let mut out = [0u32; 4];
    fr.fill(&[0x1234, -2, 5, 6], &mut out);
    assert_eq!(out[0] & 0xF, 8);
    assert_eq!(out[1] & 0xF, iec958::PREAMBLE_W);
    assert_eq!(out[2] & 0xF, iec958::PREAMBLE_M);
    assert_eq!(out[0] >> 12 & 0xFFFF, 0x1234);
    assert!(out.iter().all(|&w| iec958::parity_ok(w)));
    assert_eq!(hw::pick_port([true, true]), Some(0));
    assert_eq!(hw::pick_port([false, true]), Some(1));
    assert_eq!(hw::pick_port([false, false]), None);
}
