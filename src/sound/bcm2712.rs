use alloc::vec::Vec;

use super::iec958;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Block {
    Hd,
    Hdmi,
    Packet,
    Dvp,
    Rm,
    Phy,
    Dma,
    Ddc,
    Hvs,
}

pub trait Bus {
    fn read(&mut self, b: Block, off: usize) -> u32;
    fn write(&mut self, b: Block, off: usize, v: u32);
    fn delay_us(&mut self, us: u32);
}

pub const MAI_CTL: [usize; 2] = [0x010, 0x030];
pub const MAI_THR: [usize; 2] = [0x014, 0x034];
pub const MAI_FMT: [usize; 2] = [0x018, 0x038];
pub const MAI_DATA: [usize; 2] = [0x01C, 0x03C];
pub const MAI_SMP: [usize; 2] = [0x020, 0x040];
pub const VID_CTL: [usize; 2] = [0x044, 0x048];
pub const MAI_CHANNEL_MAP: usize = 0x0A4;
pub const MAI_CONFIG: usize = 0x0A8;
pub const AUDIO_PACKET_CONFIG: usize = 0x0C0;
pub const RAM_PACKET_CONFIG: usize = 0x0C4;
pub const RAM_PACKET_STATUS: usize = 0x0CC;
pub const CRP_CFG: usize = 0x0D0;
pub const CTS_0: usize = 0x0D4;
pub const CTS_1: usize = 0x0D8;
pub const SCHEDULER_CONTROL: usize = 0x0E8;
pub const HOTPLUG: usize = 0x1C8;
pub const RM_OFFSET: usize = 0x018;
pub const PLL_VCOCLK_DIV: usize = 0x02C;
pub const DVP_CLOCK_GATE: usize = 0x08;
pub const AUDIO_GATE: [u32; 2] = [1 << 3, 1 << 4];
pub const SLOT_BYTES: usize = 0x24;
pub const AUDIO_SLOT: usize = 4;
pub const SLOT_WORDS: usize = 9;

pub const MAI_RESET: u32 = 1 << 0;
pub const MAI_ERRORF: u32 = 1 << 1;
pub const MAI_ERRORE: u32 = 1 << 2;
pub const MAI_ENABLE: u32 = 1 << 3;
pub const MAI_FLUSH: u32 = 1 << 9;
pub const MAI_EMPTY: u32 = 1 << 10;
pub const MAI_FULL: u32 = 1 << 11;
pub const MAI_WHOLSMP: u32 = 1 << 12;
pub const MAI_CHALIGN: u32 = 1 << 13;
pub const MAI_DLATE: u32 = 1 << 15;
pub const MAI_STICKY: u32 = MAI_DLATE | MAI_ERRORE | MAI_ERRORF;

pub const HOTPLUG_CONNECTED: u32 = 1 << 0;
pub const MODE_HDMI: u32 = 1 << 0;
pub const HDMI_ACTIVE: u32 = 1 << 1;
pub const PACKET_RAM_ON: u32 = 1 << 16;
pub const CRP_EXTERNAL_CTS: u32 = 1 << 24;
pub const MAI_CONFIG_STEREO: u32 = 0x0C00_0003;
pub const CHANNEL_MAP_STEREO: u32 = 0x0000_0010;
pub const PACKET_CONFIG_STEREO: u32 = 0x2100_0003;
pub const B_FRAME_SHIFT: u32 = 10;
pub const FORMAT_PCM: u32 = 2;
pub const POLL_STEP_US: u32 = 100;
pub const PACKET_WAIT_US: u32 = 100_000;

pub const DDC_CHIP: usize = 0x00;
pub const DDC_TX: usize = 0x04;
pub const DDC_COUNT: usize = 0x24;
pub const DDC_CONTROL: usize = 0x28;
pub const DDC_ENABLE: usize = 0x2C;
pub const DDC_RX: usize = 0x30;
pub const DDC_CONTROL_HIGH: usize = 0x50;
pub const DDC_FOUR_BYTES: u32 = 0x40;
pub const DDC_SPEED: u32 = 0x90;
pub const DDC_IRQ_ENABLE: u32 = 1 << 6;
pub const DDC_GO: u32 = 1 << 0;
pub const DDC_DONE: u32 = 1 << 1;
pub const DDC_NACK: u32 = 1 << 2;
pub const DDC_NO_STOP: u32 = 1 << 4;
pub const DDC_NO_START: u32 = 1 << 5;
pub const DDC_REPEATED: u32 = 1 << 6;
pub const DDC_WRITE: u32 = 0;
pub const DDC_READ: u32 = 1;
pub const DDC_CHUNK: usize = 32;
pub const EDID_ADDR: u32 = 0x50;
pub const SEGMENT_ADDR: u32 = 0x30;
pub const DDC_WAIT_US: u32 = 100_000;

pub const DMA_CS: usize = 0x00;
pub const DMA_CB: usize = 0x04;
pub const DMA_DEBUG: usize = 0x0C;
pub const DMA_TI: usize = 0x10;
pub const DMA_SRC: usize = 0x14;
pub const DMA_SRCI: usize = 0x18;
pub const DMA_DEST: usize = 0x1C;
pub const DMA_DESTI: usize = 0x20;
pub const DMA_LEN: usize = 0x24;
pub const DMA_NEXT_CB: usize = 0x28;
pub const DMA_DEBUG2: usize = 0x2C;
pub const CS_ACTIVE: u32 = 1 << 0;
pub const CS_INT: u32 = 1 << 2;
pub const CS_PROT: u32 = 3 << 8;
pub const CS_ERR: u32 = 1 << 10;
pub const CS_OUTSTANDING: u32 = 1 << 25;
pub const CS_WAIT_WRITES: u32 = 1 << 28;
pub const CS_NO_DEBUG_PAUSE: u32 = 1 << 29;
pub const DEBUG_RESET: u32 = 1 << 23;
pub const TI_INT: u32 = 1 << 0;
pub const TI_WAIT_WRITE: u32 = 1 << 2;
pub const TI_DEST_DREQ: u32 = 1 << 15;
pub const INFO_INC: u32 = 1 << 12;
pub const CB_BYTES: usize = 32;
pub const STOP_POLLS: u32 = 100;
pub const DMA_FIRST: u32 = 6;
pub const DMA_FIRMWARE: u32 = 11;

pub const AUDIO_CLOCK_HZ: u64 = 108_000_000;
pub const PHY_REF_HZ: u64 = 54_000_000;
pub const STANDARD_CLOCKS: [u64; 22] = [
    25_174_825, 25_200_000, 27_000_000, 27_027_000, 54_000_000, 54_054_000, 65_000_000, 74_175_824, 74_250_000, 106_500_000, 108_000_000, 108_108_000, 138_500_000, 148_351_648, 148_500_000, 154_000_000, 162_000_000, 241_500_000, 296_703_297, 297_000_000, 593_406_593, 594_000_000,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stepping {
    C0,
    D0,
}

pub fn stepping_of(hvs_version: u32) -> Option<Stepping> {
    match hvs_version & 0xFF {
        0x53 => Some(Stepping::C0),
        0x54 => Some(Stepping::D0),
        _ => None,
    }
}

pub fn mai_thr(s: Stepping) -> u32 {
    let (panic, dreq) = (0x10u32, 0x1Cu32);
    match s {
        Stepping::C0 => panic << 24 | panic << 16 | dreq << 8 | dreq,
        Stepping::D0 => panic << 23 | panic << 15 | dreq << 7 | dreq,
    }
}

pub fn rate_code(fs: u32) -> Option<u32> {
    Some(match fs {
        8_000 => 1,
        11_025 => 2,
        12_000 => 3,
        16_000 => 4,
        22_050 => 5,
        24_000 => 6,
        32_000 => 7,
        44_100 => 8,
        48_000 => 9,
        64_000 => 10,
        88_200 => 11,
        96_000 => 12,
        128_000 => 13,
        176_400 => 14,
        192_000 => 15,
        _ => return None,
    })
}

pub fn mai_fmt(fs: u32) -> Option<u32> {
    Some(FORMAT_PCM << 16 | rate_code(fs)? << 8)
}

pub fn mai_smp(clock_hz: u64, fs: u32) -> Option<u32> {
    if fs == 0 || clock_hz == 0 {
        return None;
    }
    let fs = fs as u64;
    let mut best: Option<(u64, u64, u128)> = None;
    for m in 1..=256u64 {
        let n = (clock_hz * m + fs / 2) / fs;
        if n == 0 || n >= 1 << 24 {
            continue;
        }
        let err = (n * fs).abs_diff(clock_hz * m) as u128 * 1_000_000 / m as u128;
        if best.is_none_or(|b| err < b.2) {
            best = Some((n, m, err));
        }
        if err == 0 {
            break;
        }
    }
    best.map(|(n, m, _)| (n as u32) << 8 | (m as u32 - 1))
}

pub fn cts(tmds_hz: u64, n: u32, fs: u32) -> u32 {
    (tmds_hz * n as u64 / (128 * fs as u64).max(1)) as u32
}

pub fn crp_cfg(n: u32) -> u32 {
    CRP_EXTERNAL_CTS | (n & 0xF_FFFF)
}

pub fn packet_config(b_code: u32) -> u32 {
    PACKET_CONFIG_STEREO | (b_code & 0xF) << B_FRAME_SHIFT
}

pub fn infoframe_words(frame: &[u8; 14]) -> [u32; SLOT_WORDS] {
    let le = |b: &[u8]| b.iter().enumerate().fold(0u32, |w, (i, &x)| w | (x as u32) << (8 * i));
    let mut w = [0u32; SLOT_WORDS];
    w[0] = le(&frame[0..3]);
    w[1] = le(&frame[3..7]);
    w[2] = le(&frame[7..10]);
    w[3] = le(&frame[10..14]);
    w
}

pub fn slot_offset(slot: usize) -> usize {
    slot * SLOT_BYTES
}

pub fn tmds_from_pll(rm_offset: u32, vco_div: u32) -> Option<u64> {
    let div = (vco_div & 0x3FF) as u64;
    let offset = (rm_offset & 0x7FFF_FFFF) as u64;
    if div == 0 || offset == 0 {
        return None;
    }
    let vco = offset * PHY_REF_HZ / (1 << 21);
    Some(vco / (div * 10))
}

pub fn snap_clock(hz: u64) -> u64 {
    STANDARD_CLOCKS.iter().copied().filter(|&s| s.abs_diff(hz) * 1000 <= s).min_by_key(|&s| s.abs_diff(hz)).unwrap_or(hz)
}

pub fn plausible_clock(hz: u64) -> bool {
    (20_000_000..=600_000_000).contains(&hz)
}

pub fn dtd_clock(base: &[u8]) -> Option<u64> {
    let d = base.get(54..72)?;
    let clock = u16::from_le_bytes([d[0], d[1]]) as u64 * 10_000;
    (clock > 0).then_some(clock)
}

pub fn clock_for_size(w: u32, h: u32) -> Option<u64> {
    Some(match (w, h) {
        (640, 480) => 25_200_000,
        (720, 480) | (720, 576) => 27_000_000,
        (1280, 720) => 74_250_000,
        (1920, 1080) => 148_500_000,
        (1920, 1200) => 154_000_000,
        (2560, 1440) => 241_500_000,
        (3840, 2160) => 594_000_000,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    pub port: usize,
    pub rate: u32,
    pub tmds_hz: u64,
    pub clock_hz: u64,
    pub stepping: Stepping,
    pub b_code: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Rate,
    SlotBusy,
    SlotIdle,
}

impl Fault {
    pub fn text(self) -> &'static str {
        match self {
            Fault::Rate => "the sample rate has no MAI rate code or clock divider",
            Fault::SlotBusy => "packet RAM slot 4 kept sending after it was turned off (RAM_PACKET_STATUS bit 4 stayed 1 for 100 ms)",
            Fault::SlotIdle => "packet RAM slot 4 did not start sending the audio InfoFrame (RAM_PACKET_STATUS bit 4 stayed 0 for 100 ms)",
        }
    }
}

fn wait_bit(bus: &mut impl Bus, b: Block, off: usize, bit: u32, set: bool, us: u32) -> bool {
    let mut waited = 0;
    loop {
        if (bus.read(b, off) & bit != 0) == set {
            return true;
        }
        if waited >= us {
            return false;
        }
        bus.delay_us(POLL_STEP_US);
        waited += POLL_STEP_US;
    }
}

pub fn audio_clock_on(bus: &mut impl Bus, port: usize) -> bool {
    let gate = bus.read(Block::Dvp, DVP_CLOCK_GATE);
    if gate & AUDIO_GATE[port] != 0 {
        bus.write(Block::Dvp, DVP_CLOCK_GATE, gate & !AUDIO_GATE[port]);
        return true;
    }
    false
}

pub fn packet_ram_on(bus: &mut impl Bus) -> bool {
    let cfg = bus.read(Block::Hdmi, RAM_PACKET_CONFIG);
    if cfg & PACKET_RAM_ON == 0 {
        bus.write(Block::Hdmi, RAM_PACKET_CONFIG, cfg | PACKET_RAM_ON);
        return true;
    }
    false
}

pub fn start(bus: &mut impl Bus, s: &Setup) -> Result<(), Fault> {
    let p = s.port;
    let smp = mai_smp(s.clock_hz, s.rate).ok_or(Fault::Rate)?;
    let fmt = mai_fmt(s.rate).ok_or(Fault::Rate)?;
    let n = iec958::acr_n(s.rate);
    let c = cts(s.tmds_hz, n, s.rate);
    bus.write(Block::Hd, MAI_CTL[p], MAI_RESET | MAI_FLUSH | MAI_STICKY);
    bus.write(Block::Hd, MAI_SMP[p], smp);
    bus.write(Block::Hd, MAI_CTL[p], running_ctl());
    bus.write(Block::Hd, MAI_FMT[p], fmt);
    bus.write(Block::Hd, MAI_THR[p], mai_thr(s.stepping));
    bus.write(Block::Hdmi, MAI_CONFIG, MAI_CONFIG_STEREO);
    bus.write(Block::Hdmi, MAI_CHANNEL_MAP, CHANNEL_MAP_STEREO);
    bus.write(Block::Hdmi, AUDIO_PACKET_CONFIG, packet_config(s.b_code));
    bus.write(Block::Hdmi, CRP_CFG, crp_cfg(n));
    bus.write(Block::Hdmi, CTS_0, c);
    bus.write(Block::Hdmi, CTS_1, c);
    let slot = 1u32 << AUDIO_SLOT;
    let cfg = bus.read(Block::Hdmi, RAM_PACKET_CONFIG);
    bus.write(Block::Hdmi, RAM_PACKET_CONFIG, cfg & !slot);
    if !wait_bit(bus, Block::Hdmi, RAM_PACKET_STATUS, slot, false, PACKET_WAIT_US) {
        return Err(Fault::SlotBusy);
    }
    let words = infoframe_words(&iec958::infoframe(2));
    let base = slot_offset(AUDIO_SLOT);
    for (i, w) in words.iter().enumerate() {
        bus.write(Block::Packet, base + 4 * i, *w);
    }
    let cfg = bus.read(Block::Hdmi, RAM_PACKET_CONFIG);
    bus.write(Block::Hdmi, RAM_PACKET_CONFIG, cfg | slot);
    if !wait_bit(bus, Block::Hdmi, RAM_PACKET_STATUS, slot, true, PACKET_WAIT_US) {
        return Err(Fault::SlotIdle);
    }
    Ok(())
}

pub fn running_ctl() -> u32 {
    MAI_CHALIGN | MAI_WHOLSMP | 2 << 4 | MAI_ENABLE
}

pub fn clear_status(bus: &mut impl Bus, port: usize) -> u32 {
    let ctl = bus.read(Block::Hd, MAI_CTL[port]);
    let sticky = ctl & MAI_STICKY;
    if sticky != 0 {
        bus.write(Block::Hd, MAI_CTL[port], running_ctl() | sticky);
    }
    ctl
}

pub fn stop(bus: &mut impl Bus, port: usize) {
    bus.write(Block::Hd, MAI_CTL[port], MAI_STICKY);
    let cfg = bus.read(Block::Hdmi, RAM_PACKET_CONFIG);
    bus.write(Block::Hdmi, RAM_PACKET_CONFIG, cfg & !(1 << AUDIO_SLOT));
    bus.write(Block::Hd, MAI_CTL[port], MAI_RESET);
    bus.write(Block::Hd, MAI_CTL[port], MAI_ERRORF);
    bus.write(Block::Hd, MAI_CTL[port], MAI_FLUSH);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmaCell {
    pub dreq: u32,
    pub qos: u32,
    pub panic: u32,
    pub wide_source: bool,
    pub wide_dest: bool,
    pub no_write_wait: bool,
    pub wait_writes: bool,
    pub no_debug_pause: bool,
    pub burst3: bool,
}

pub fn dma_cell(cell: u32) -> DmaCell {
    DmaCell {
        dreq: cell & 0x1F,
        qos: cell >> 16 & 0xF,
        panic: cell >> 20 & 0xF,
        wide_source: cell & 1 << 24 != 0,
        wide_dest: cell & 1 << 25 != 0,
        no_write_wait: cell & 1 << 27 != 0,
        wait_writes: cell & 1 << 28 != 0,
        no_debug_pause: cell & 1 << 29 != 0,
        burst3: cell & 1 << 30 != 0,
    }
}

impl DmaCell {
    pub fn ti(&self, interrupt: bool) -> u32 {
        (if self.no_write_wait { 0 } else { TI_WAIT_WRITE }) | self.dreq << 9 | TI_DEST_DREQ | if interrupt { TI_INT } else { 0 }
    }

    fn info(wide: bool, burst3: bool, inc: bool, addr: u64) -> u32 {
        (if inc { INFO_INC } else { 0 }) | (if wide { 2 << 13 } else { 0 }) | (if burst3 { 3 << 8 } else { 0 }) | (addr >> 32) as u32 & 0xFF
    }

    pub fn srci(&self, addr: u64) -> u32 {
        Self::info(self.wide_source, self.burst3, true, addr)
    }

    pub fn desti(&self, addr: u64) -> u32 {
        Self::info(self.wide_dest, self.burst3, false, addr)
    }

    pub fn cs(&self) -> u32 {
        CS_ACTIVE | CS_PROT | self.qos << 16 | self.panic << 20 | if self.wait_writes { CS_WAIT_WRITES } else { 0 } | if self.no_debug_pause { CS_NO_DEBUG_PAUSE } else { 0 }
    }
}

pub fn channel_of(mask: u32, busy: impl Fn(u32) -> bool) -> Option<u32> {
    (DMA_FIRST..DMA_FIRMWARE).rev().find(|&c| mask & 1 << c != 0 && !busy(c))
}

pub fn ring(cbs: u64, buffer: u64, periods: usize, period_bytes: u32, dest: u64, cell: &DmaCell) -> Vec<[u32; 8]> {
    (0..periods)
        .map(|i| {
            let src = buffer + i as u64 * period_bytes as u64;
            let next = cbs + ((i + 1) % periods * CB_BYTES) as u64;
            [cell.ti(true), src as u32, cell.srci(src), dest as u32, cell.desti(dest), period_bytes, (next >> 5) as u32, 0]
        })
        .collect()
}

pub fn playing(cb_reg: u32, cbs: u64, periods: usize) -> Option<usize> {
    let at = (cb_reg as u64) << 5;
    let off = at.checked_sub(cbs)?;
    let i = (off / CB_BYTES as u64) as usize;
    (off % CB_BYTES as u64 == 0 && i < periods).then_some(i)
}

pub fn position(src: u32, srci: u32, buffer: u64, bytes: usize) -> Option<usize> {
    let at = ((srci & 0xFF) as u64) << 32 | src as u64;
    let off = at.checked_sub(buffer)? as usize;
    (off <= bytes).then_some(off)
}

pub fn dma_start(bus: &mut impl Bus, cbs: u64, cell: &DmaCell) {
    bus.write(Block::Dma, DMA_CB, (cbs >> 5) as u32);
    bus.write(Block::Dma, DMA_CS, cell.cs());
}

pub fn dma_ack(bus: &mut impl Bus, cell: &DmaCell) -> u32 {
    let cs = bus.read(Block::Dma, DMA_CS);
    if cs & CS_INT != 0 {
        bus.write(Block::Dma, DMA_CS, cell.cs() | CS_INT);
    }
    cs
}

pub fn dma_stop(bus: &mut impl Bus) -> bool {
    if bus.read(Block::Dma, DMA_CB) == 0 {
        return true;
    }
    let cs = bus.read(Block::Dma, DMA_CS);
    bus.write(Block::Dma, DMA_CS, cs & !(CS_ACTIVE | CS_INT));
    let mut drained = false;
    for _ in 0..STOP_POLLS {
        if bus.read(Block::Dma, DMA_CS) & CS_OUTSTANDING == 0 {
            drained = true;
            break;
        }
        bus.delay_us(1);
    }
    bus.write(Block::Dma, DMA_CS, CS_PROT);
    bus.write(Block::Dma, DMA_DEBUG, DEBUG_RESET);
    if bus.read(Block::Dma, DMA_CS) & CS_INT != 0 {
        bus.write(Block::Dma, DMA_CS, CS_INT);
    }
    drained
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DdcFault {
    Busy,
    Timeout(&'static str),
    Nack(&'static str),
    Checksum(usize),
}

impl DdcFault {
    pub fn text(self) -> alloc::string::String {
        match self {
            DdcFault::Busy => alloc::string::String::from("the DDC controller stayed busy for 100 ms"),
            DdcFault::Timeout(s) => alloc::format!("the DDC {s} did not finish within 100 ms"),
            DdcFault::Nack(s) => alloc::format!("the screen did not acknowledge the DDC {s}"),
            DdcFault::Checksum(b) => alloc::format!("EDID block {b} read over DDC has a bad checksum or header"),
        }
    }
}

pub fn ddc_setup(bus: &mut impl Bus) {
    bus.write(Block::Ddc, DDC_CONTROL_HIGH, DDC_FOUR_BYTES);
}

fn ddc_command(bus: &mut impl Bus, kind: u32, count: usize, tx: &[u8], cond: u32, out: &mut [u8], step: &'static str) -> Result<(), DdcFault> {
    if !wait_bit(bus, Block::Ddc, DDC_ENABLE, DDC_DONE, false, DDC_WAIT_US) {
        return Err(DdcFault::Busy);
    }
    bus.write(Block::Ddc, DDC_COUNT, count as u32 & 0x3F);
    for (i, w) in tx.chunks(4).enumerate() {
        let v = w.iter().enumerate().fold(0u32, |a, (k, &b)| a | (b as u32) << (8 * k));
        bus.write(Block::Ddc, DDC_TX + 4 * i, v);
    }
    bus.write(Block::Ddc, DDC_CONTROL, DDC_SPEED | DDC_IRQ_ENABLE | kind);
    bus.write(Block::Ddc, DDC_ENABLE, cond | DDC_GO);
    let done = wait_bit(bus, Block::Ddc, DDC_ENABLE, DDC_DONE, true, DDC_WAIT_US);
    let status = bus.read(Block::Ddc, DDC_ENABLE);
    let result = if !done {
        Err(DdcFault::Timeout(step))
    } else if status & DDC_NACK != 0 {
        Err(DdcFault::Nack(step))
    } else {
        for (i, chunk) in out.chunks_mut(4).enumerate() {
            let v = bus.read(Block::Ddc, DDC_RX + 4 * i);
            for (k, b) in chunk.iter_mut().enumerate() {
                *b = (v >> (8 * k)) as u8;
            }
        }
        Ok(())
    };
    bus.write(Block::Ddc, DDC_COUNT, 0);
    bus.write(Block::Ddc, DDC_ENABLE, 0);
    result
}

const READ_STEPS: [&str; 4] = ["read of bytes 0-31", "read of bytes 32-63", "read of bytes 64-95", "read of bytes 96-127"];

pub fn ddc_block(bus: &mut impl Bus, segment: u8, offset: u8) -> Result<[u8; 128], DdcFault> {
    if segment > 0 {
        bus.write(Block::Ddc, DDC_CHIP, SEGMENT_ADDR << 1);
        ddc_command(bus, DDC_WRITE, 1, &[segment], DDC_REPEATED | DDC_NO_STOP, &mut [], "segment pointer write")?;
    }
    bus.write(Block::Ddc, DDC_CHIP, EDID_ADDR << 1);
    ddc_command(bus, DDC_WRITE, 1, &[offset], DDC_REPEATED | DDC_NO_STOP, &mut [], "offset write")?;
    bus.write(Block::Ddc, DDC_CHIP, EDID_ADDR << 1 | 1);
    let mut out = [0u8; 128];
    for (i, chunk) in out.chunks_mut(DDC_CHUNK).enumerate() {
        let cond = match i {
            0 => DDC_NO_STOP,
            3 => DDC_NO_START,
            _ => DDC_NO_START | DDC_NO_STOP,
        };
        ddc_command(bus, DDC_READ, DDC_CHUNK, &[], cond, chunk, READ_STEPS[i])?;
    }
    Ok(out)
}

pub fn edid_ok(block: &[u8; 128], first: bool) -> bool {
    let sum = block.iter().fold(0u8, |a, &b| a.wrapping_add(b)) == 0;
    sum && (!first || block[..8] == [0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0])
}

fn ddc_try(bus: &mut impl Bus, i: usize, tries: usize) -> Result<[u8; 128], DdcFault> {
    let mut last = DdcFault::Busy;
    for _ in 0..tries.max(1) {
        match ddc_block(bus, (i / 2) as u8, ((i % 2) * 128) as u8) {
            Ok(b) if edid_ok(&b, i == 0) => return Ok(b),
            Ok(_) => last = DdcFault::Checksum(i),
            Err(e) => {
                if e == DdcFault::Busy {
                    bus.write(Block::Ddc, DDC_COUNT, 0);
                    bus.write(Block::Ddc, DDC_ENABLE, 0);
                }
                last = e;
            }
        }
        bus.delay_us(1000);
    }
    Err(last)
}

pub fn ddc_edid(bus: &mut impl Bus, tries: usize) -> Result<Vec<[u8; 128]>, DdcFault> {
    ddc_setup(bus);
    let base = ddc_try(bus, 0, tries)?;
    let mut blocks = alloc::vec![base];
    for i in 1..=(base[126] as usize).min(3) {
        match ddc_try(bus, i, tries) {
            Ok(b) => blocks.push(b),
            Err(_) => break,
        }
    }
    Ok(blocks)
}

pub fn pick_port(connected: [bool; 2]) -> Option<usize> {
    connected.iter().position(|&c| c)
}
