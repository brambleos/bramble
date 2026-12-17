use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ptr::copy_nonoverlapping;

use super::{Device, Mac, mii};
use crate::mmio::Mmio;
use crate::{dma, pcie, println, timer};

mod desc;
#[allow(dead_code)]
#[path = "../../sound/fdt.rs"]
mod fdt;

use desc::{Ring, Rx};

const BASE: u64 = 0x1F_0010_0000;
const CFG_BASE: u64 = 0x1F_0010_4000;
const MAC: Mmio = unsafe { Mmio::new(BASE as usize) };
const CFG: Mmio = unsafe { Mmio::new(CFG_BASE as usize) };

const NCR: usize = 0x000;
const NCFGR: usize = 0x004;
const NSR: usize = 0x008;
const DMACFG: usize = 0x010;
const TSR: usize = 0x014;
const RBQP: usize = 0x018;
const TBQP: usize = 0x01C;
const RSR: usize = 0x020;
const ISR: usize = 0x024;
const IDR: usize = 0x02C;
const MAN: usize = 0x034;
const HRB: usize = 0x080;
const HRT: usize = 0x084;
const SA1B: usize = 0x088;
const SA1T: usize = 0x08C;
const MID: usize = 0x0FC;
const FRAMES_RX: usize = 0x158;
const FCS_ERRORS: usize = 0x190;
const SYMBOL_ERRORS: usize = 0x198;
const ALIGN_ERRORS: usize = 0x19C;
const RESOURCE_ERRORS: usize = 0x1A0;
const DCFG1: usize = 0x280;
const DCFG6: usize = 0x294;
const TBQP1: usize = 0x440;
const RBQP1: usize = 0x480;
const TBQPH: usize = 0x4C8;
const RBQPH: usize = 0x4D4;

const NCR_RX: u32 = 1 << 2;
const NCR_TX: u32 = 1 << 3;
const NCR_MDIO: u32 = 1 << 4;
const NCR_CLEAR_STATS: u32 = 1 << 5;
const NCR_TX_START: u32 = 1 << 9;
const NCR_RUN: u32 = NCR_RX | NCR_TX | NCR_MDIO;

const NCFGR_MULTICAST_HASH: u32 = 1 << 6;
const NCFGR_RX_1536: u32 = 1 << 8;
const NCFGR_FCS_REMOVE: u32 = 1 << 17;
const NCFGR_MDC_DIV128: u32 = 6 << 18;
const NCFGR_BUS_WIDTH: u32 = 3 << 21;
const NSR_MDIO_IDLE: u32 = 1 << 2;

const DMA_64BIT: u32 = 1 << 30;
const DMA_DISCARD_NO_BUFFER: u32 = 1 << 24;
const DMA_RX_BUF: u32 = ((BUF / 64) as u32) << 16;
const DMA_TX_PBUF_FULL: u32 = 1 << 10;
const DMA_RX_PBUF_FULL: u32 = 3 << 8;
const DMA_BURST_INCR4: u32 = 4;
const DCFG6_64BIT: u32 = 1 << 23;

const CFG_CONTROL: usize = 0x00;
const CFG_STATUS: usize = 0x04;
const CFG_CLKGEN: usize = 0x14;
const CONTROL_MEM_POWER_DOWN: u32 = 1 << 4;
const CLKGEN_TX_DELAY: u32 = 1 << 9;
const CLKGEN_ENABLE: u32 = 1 << 7;
const CLKGEN_KILL: u32 = 1 << 6;
const CLKGEN_SPEED_OVERRIDE: u32 = 1 << 3;

const BRCM_IDS: [u16; 2] = [0x0143, 0x600D];
const BRCM_MISC: u8 = 0x18;
const BRCM_MISC_READ: u16 = 7 << 12 | 7;
const BRCM_MISC_WRITE: u16 = 1 << 15 | 7;
const BRCM_MISC_KEEP: u16 = 0x0FF8;
const BRCM_RX_SKEW: u16 = 1 << 8;
const BRCM_SHADOW: u8 = 0x1C;
const BRCM_CLOCK_ALIGN: u16 = 3 << 10;
const BRCM_SHADOW_WRITE: u16 = 1 << 15;
const BRCM_TX_DELAY: u16 = 1 << 9;

const RX_COUNT: usize = 128;
const TX_COUNT: usize = 64;
const BUF: usize = 1536;
const LINK_POLL_US: u64 = 1_000_000;
const CHECK_AFTER_US: u64 = 5_000_000;
const MDIO_TIMEOUT_US: u64 = 10_000;
const PHY_RESET_US: u64 = 500_000;
const FAST_POLL_US: u64 = 1_000;
const PHY_ASSERT_US: u64 = 10_000;
const PHY_SETTLE_US: u64 = 50_000;
const PHY_WAKE_US: u64 = 500_000;

const RP1_IO: usize = 0x1F_000D_0000;
const RP1_RIO: usize = 0x1F_000E_0000;
const RP1_PADS: usize = 0x1F_000F_0000;
const RP1_BANK: usize = 0x4000;
const RIO_OUT: usize = 0x00;
const RIO_OE: usize = 0x04;
const RIO_SET: usize = 0x2000;
const RIO_CLR: usize = 0x3000;
const FUNC_RIO: u32 = 5;
const PAD_IE: u32 = 1 << 6;
const PAD_OD: u32 = 1 << 7;

struct ResetLine {
    pin: u32,
    active_low: bool,
}

struct Memory {
    rx_ring: usize,
    rx_bufs: usize,
    tx_ring: usize,
    tx_bufs: usize,
    spare: usize,
}

struct Gem {
    name: &'static str,
    mac: Mac,
    phy: u8,
    offset: u64,
    mem: Memory,
    rx_next: usize,
    tx: Ring,
    link: Option<mii::Link>,
    next_poll: u64,
    check_at: Option<u64>,
    active: bool,
}

pub fn probe() {
    if !pcie::rp1_maps(BASE, CFG_BASE + 0x1000) {
        println!("eth: RP1 is not reachable, wired Ethernet stays off");
        return;
    }
    let offset = match pcie::rp1_dma_offset() {
        Ok(o) => o,
        Err(e) => {
            println!("eth: {e}; wired Ethernet stays off");
            return;
        }
    };
    match Gem::start(offset, super::free_name()) {
        Ok(g) => super::register(Box::new(g)),
        Err(e) => println!("eth: {e}; wired Ethernet stays off"),
    }
}

fn alloc(size: usize) -> Result<usize, &'static str> {
    dma::alloc(size, 64).ok_or("out of DMA memory")
}

fn mdio(phy: u8, reg: u8, write: Option<u16>) -> Option<u16> {
    let idle = || {
        let end = timer::deadline_us(MDIO_TIMEOUT_US);
        while MAC.read(NSR) & NSR_MDIO_IDLE == 0 {
            if timer::now() > end {
                return false;
            }
            core::hint::spin_loop();
        }
        true
    };
    if !idle() {
        return None;
    }
    MAC.write(MAN, desc::mdio(phy, reg, write));
    idle().then(|| MAC.read(MAN) as u16)
}

fn read(phy: u8, reg: u8) -> Option<u16> {
    mdio(phy, reg, None)
}

fn write(phy: u8, reg: u8, value: u16) -> Option<()> {
    mdio(phy, reg, Some(value)).map(|_| ())
}

fn find_phy() -> Option<(u8, u32)> {
    core::iter::once(1).chain((0..32).filter(|&a| a != 1)).find_map(|a| {
        let id = mii::id(read(a, mii::ID1)?, read(a, mii::ID2)?)?;
        Some((a, id))
    })
}

fn reset_line() -> Result<ResetLine, &'static str> {
    let t = crate::dtb::raw().and_then(fdt::Tree::parse).ok_or("the firmware's device tree is not readable")?;
    let mac = (0..t.len())
        .find(|&n| t.node(n).name.starts_with(b"ethernet@") && t.enabled(n) && (t.prop(n, "phy-handle").is_some() || t.prop(n, "phy-reset-gpios").is_some()))
        .ok_or("the device tree has no Ethernet node")?;
    let phy = t.u32_of(mac, "phy-handle").and_then(|p| t.by_phandle(p));
    let cells = Some(t.u32s(mac, "phy-reset-gpios"))
        .filter(|c| c.len() >= 3)
        .or_else(|| phy.map(|p| t.u32s(p, "reset-gpios")).filter(|c| c.len() >= 3))
        .ok_or("the device tree names no reset line for the Ethernet PHY")?;
    let ctl = t.by_phandle(cells[0]).ok_or("the PHY reset line names no GPIO controller")?;
    let rp1 = t.strings(ctl, "compatible").iter().any(|s| s.windows(3).any(|w| w == b"rp1"));
    if !rp1 || t.prop(ctl, "gpio-controller").is_none() || t.u32_of(ctl, "#gpio-cells") != Some(2) {
        return Err("the PHY reset line is not on RP1's GPIO");
    }
    Ok(ResetLine { pin: cells[1], active_low: cells[2] & 1 != 0 })
}

fn rp1_out(pin: u32, high: bool) -> bool {
    let (bank, bit) = match pin {
        0..=27 => (0, pin),
        28..=33 => (1, pin - 28),
        34..=53 => (2, pin - 34),
        _ => return false,
    };
    let io = unsafe { Mmio::new(RP1_IO + bank * RP1_BANK) };
    let rio = unsafe { Mmio::new(RP1_RIO + bank * RP1_BANK) };
    let pads = unsafe { Mmio::new(RP1_PADS + bank * RP1_BANK) };
    rio.write(if high { RIO_SET } else { RIO_CLR } + RIO_OUT, 1 << bit);
    rio.write(RIO_SET + RIO_OE, 1 << bit);
    let ctrl = bit as usize * 8 + 4;
    io.write(ctrl, (io.read(ctrl) & !0x1F) | FUNC_RIO);
    let pad = 4 + bit as usize * 4;
    pads.write(pad, (pads.read(pad) & !PAD_OD) | PAD_IE);
    true
}

fn wake_phy(name: &str) -> Option<(u8, u32)> {
    let line = match reset_line() {
        Ok(l) => l,
        Err(e) => {
            println!("{name}: no PHY answered and {e}");
            return None;
        }
    };
    if !rp1_out(line.pin, !line.active_low) {
        println!("{name}: the PHY reset line is GPIO {}, which RP1 does not have", line.pin);
        return None;
    }
    timer::delay_us(PHY_ASSERT_US);
    rp1_out(line.pin, line.active_low);
    timer::delay_us(PHY_SETTLE_US);
    let end = timer::deadline_us(PHY_WAKE_US);
    loop {
        if let Some(found) = find_phy() {
            println!("{name}: released the PHY from reset on RP1 GPIO {} (active {})", line.pin, if line.active_low { "low" } else { "high" });
            return Some(found);
        }
        if timer::now() > end {
            println!(
                "{name}: released RP1 GPIO {} (active {}) but still no PHY answers; MDIO 1 reads {:04x} {:04x}",
                line.pin,
                if line.active_low { "low" } else { "high" },
                read(1, mii::ID1).unwrap_or(0xDEAD),
                read(1, mii::ID2).unwrap_or(0xDEAD)
            );
            return None;
        }
        timer::delay_us(10_000);
    }
}

fn broadcom_delays(phy: u8) -> Option<(bool, bool)> {
    write(phy, BRCM_MISC, BRCM_MISC_READ)?;
    let misc = read(phy, BRCM_MISC)?;
    let rx_was = misc & BRCM_RX_SKEW != 0;
    if !rx_was {
        write(phy, BRCM_MISC, BRCM_MISC_WRITE | (misc & BRCM_MISC_KEEP) | BRCM_RX_SKEW)?;
    }
    write(phy, BRCM_SHADOW, BRCM_CLOCK_ALIGN)?;
    let align = read(phy, BRCM_SHADOW)?;
    let tx_was = align & BRCM_TX_DELAY != 0;
    if !tx_was {
        write(phy, BRCM_SHADOW, BRCM_SHADOW_WRITE | BRCM_CLOCK_ALIGN | (align & 0x3FF) | BRCM_TX_DELAY)?;
    }
    Some((rx_was, tx_was))
}

fn rgmii_status() -> Option<mii::Link> {
    let s = CFG.read(CFG_STATUS);
    if s & 1 == 0 {
        return None;
    }
    let mbps = match (s >> 1) & 3 {
        0 => 10,
        1 => 100,
        _ => 1000,
    };
    Some(mii::Link { mbps, full: s & (1 << 3) != 0 })
}

impl Gem {
    fn start(offset: u64, name: &'static str) -> Result<Self, &'static str> {
        let id = MAC.read(MID);
        if id == 0 || id == u32::MAX {
            return Err("the Ethernet MAC in RP1 does not answer");
        }
        let mem = Memory {
            rx_ring: alloc(RX_COUNT * desc::SIZE)?,
            rx_bufs: alloc(RX_COUNT * BUF)?,
            tx_ring: alloc(TX_COUNT * desc::SIZE)?,
            tx_bufs: alloc(TX_COUNT * BUF)?,
            spare: alloc(2 * desc::SIZE)?,
        };
        let top = (mem.rx_ring as u64).wrapping_add(offset) >> 32;
        let ends = [mem.rx_ring, mem.rx_bufs + RX_COUNT * BUF, mem.tx_ring, mem.tx_bufs + TX_COUNT * BUF, mem.spare + 2 * desc::SIZE];
        if ends.iter().any(|&a| (a as u64).wrapping_add(offset) >> 32 != top) {
            return Err("the DMA buffers straddle a 4 GiB boundary");
        }
        let dcfg6 = MAC.read(DCFG6);
        if top != 0 && dcfg6 & DCFG6_64BIT == 0 {
            return Err("the MAC has 32-bit DMA but RP1 sees memory above 4 GiB");
        }
        let mut g = Gem {
            name,
            mac: [0; 6],
            phy: 0,
            offset,
            mem,
            rx_next: 0,
            tx: Ring::new(TX_COUNT),
            link: None,
            next_poll: 0,
            check_at: None,
            active: false,
        };
        MAC.write(NCR, 0);
        MAC.write(NCR, NCR_CLEAR_STATS);
        MAC.write(TSR, 0x1FF);
        MAC.write(RSR, 0x0F);
        MAC.write(IDR, u32::MAX);
        MAC.write(ISR, u32::MAX);
        let width = desc::bus_width_bits(MAC.read(DCFG1)).map_or(MAC.read(NCFGR) & NCFGR_BUS_WIDTH, |w| w << 21);
        MAC.write(NCFGR, width | NCFGR_MDC_DIV128 | NCFGR_FCS_REMOVE | NCFGR_RX_1536 | NCFGR_MULTICAST_HASH);
        MAC.write(NCR, NCR_MDIO);
        CFG.write(CFG_CONTROL, CFG.read(CFG_CONTROL) & !CONTROL_MEM_POWER_DOWN);
        CFG.write(CFG_CLKGEN, (CFG.read(CFG_CLKGEN) & !(CLKGEN_TX_DELAY | CLKGEN_KILL | CLKGEN_SPEED_OVERRIDE)) | CLKGEN_ENABLE);

        let (mac, how) = match crate::mailbox::board_mac() {
            Some(m) => (m, "from the firmware"),
            None => super::pick_mac(Some(super::hwaddr::from_words(MAC.read(SA1B), MAC.read(SA1T))), false, 0),
        };
        g.mac = mac;
        let (low, high) = super::hwaddr::to_words(&mac);
        MAC.write(SA1B, low);
        MAC.write(SA1T, high);
        MAC.write(HRB, u32::MAX);
        MAC.write(HRT, u32::MAX);

        g.fill_rings();
        let wide = if dcfg6 & DCFG6_64BIT != 0 { DMA_64BIT } else { 0 };
        MAC.write(DMACFG, wide | DMA_DISCARD_NO_BUFFER | DMA_RX_BUF | DMA_TX_PBUF_FULL | DMA_RX_PBUF_FULL | DMA_BURST_INCR4);
        if wide != 0 {
            MAC.write(RBQPH, top as u32);
            MAC.write(TBQPH, top as u32);
        }
        MAC.write(RBQP, g.bus(g.mem.rx_ring) as u32);
        MAC.write(TBQP, g.bus(g.mem.tx_ring) as u32);
        let spare_rx = g.bus(g.mem.spare) as u32;
        let spare_tx = g.bus(g.mem.spare + desc::SIZE) as u32;
        let mut queues = 0;
        for q in 1..16 {
            if dcfg6 & (1 << q) != 0 {
                MAC.write(TBQP1 + 4 * (q - 1), spare_tx);
                MAC.write(RBQP1 + 4 * (q - 1), spare_rx);
                queues += 1;
            }
        }

        let Some((phy, phy_id)) = find_phy().or_else(|| wake_phy(name)) else {
            MAC.write(NCR, 0);
            return Err("no PHY answers on MDIO");
        };
        g.phy = phy;
        println!(
            "{name}: RP1 GEM (module {:#x}, {} spare queues), PHY {phy_id:08x} at MDIO {phy}, {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} {how}",
            id >> 16,
            queues,
            mac[0],
            mac[1],
            mac[2],
            mac[3],
            mac[4],
            mac[5]
        );
        g.phy_start(phy_id);
        MAC.write(NCR, NCR_RUN);
        Ok(g)
    }

    fn phy_start(&mut self, phy_id: u32) {
        let (name, phy) = (self.name, self.phy);
        if write(phy, mii::BMCR, mii::BMCR_RESET).is_some() {
            let end = timer::deadline_us(PHY_RESET_US);
            while read(phy, mii::BMCR).is_some_and(|v| v & mii::BMCR_RESET != 0) && timer::now() < end {
                timer::delay_us(1_000);
            }
        }
        if BRCM_IDS.contains(&((phy_id >> 16) as u16)) {
            match broadcom_delays(phy) {
                Some((true, true)) => {}
                Some((rx, tx)) => println!(
                    "{name}: turned on the PHY's RGMII delays (receive {}, transmit {})",
                    if rx { "was on" } else { "now on" },
                    if tx { "was on" } else { "now on" }
                ),
                None => println!("{name}: could not read the PHY's RGMII delay settings"),
            }
        }
        let bmsr = read(phy, mii::BMSR).unwrap_or(0);
        let estat = if bmsr & mii::BMSR_EXTENDED != 0 { read(phy, mii::ESTAT).unwrap_or(0) } else { 0 };
        let (anar, gctrl) = mii::advertise(bmsr, estat);
        let _ = write(phy, mii::ANAR, anar);
        if gctrl != 0 {
            let _ = write(phy, mii::GCTRL, gctrl);
        }
        let _ = write(phy, mii::BMCR, mii::BMCR_AN_ENABLE | mii::BMCR_AN_RESTART);
    }

    fn bus(&self, cpu: usize) -> u64 {
        (cpu as u64).wrapping_add(self.offset)
    }

    fn rx_desc(&self, i: usize) -> usize {
        self.mem.rx_ring + i * desc::SIZE
    }

    fn tx_desc(&self, i: usize) -> usize {
        self.mem.tx_ring + i * desc::SIZE
    }

    fn rx_give(&self, i: usize) {
        let d = self.rx_desc(i);
        let buf = self.bus(self.mem.rx_bufs + i * BUF);
        dma::write32(d + 4, 0);
        dma::write32(d + 8, (buf >> 32) as u32);
        dma::write32(d + 12, 0);
        dma::publish();
        dma::write32(d, desc::rx_word0(buf, i + 1 == RX_COUNT));
        dma::publish();
    }

    fn fill_rings(&mut self) {
        for i in 0..RX_COUNT {
            self.rx_give(i);
        }
        for i in 0..TX_COUNT {
            let d = self.tx_desc(i);
            let buf = self.bus(self.mem.tx_bufs + i * BUF);
            dma::write32(d, buf as u32);
            dma::write32(d + 4, desc::tx_idle(i + 1 == TX_COUNT));
            dma::write32(d + 8, (buf >> 32) as u32);
            dma::write32(d + 12, 0);
        }
        let spare = self.mem.spare;
        dma::write32(spare, 1 | 2);
        dma::write32(spare + 4, 0);
        dma::write32(spare + desc::SIZE, 0);
        dma::write32(spare + desc::SIZE + 4, desc::tx_idle(true));
        dma::publish();
        self.rx_next = 0;
        self.tx.reset();
    }

    fn reap(&mut self) -> u32 {
        let mut failed = 0;
        while let Some(i) = self.tx.oldest() {
            dma::publish();
            match desc::tx_done(dma::read32(self.tx_desc(i) + 4)) {
                None => break,
                Some(ok) => {
                    failed += u32::from(!ok);
                    dma::write32(self.tx_desc(i) + 4, desc::tx_idle(i + 1 == TX_COUNT));
                    self.tx.retire();
                }
            }
        }
        failed
    }

    fn check_link(&mut self, now: u64) {
        let (name, phy) = (self.name, self.phy);
        let _ = read(phy, mii::BMSR);
        let Some(bmsr) = read(phy, mii::BMSR) else { return };
        let up = bmsr & mii::BMSR_LINK != 0 && bmsr & mii::BMSR_AN_DONE != 0;
        match (up, self.link) {
            (true, None) => {
                let anar = read(phy, mii::ANAR).unwrap_or(0);
                let anlpar = read(phy, mii::ANLPAR).unwrap_or(0);
                let (gctrl, gstat) = if bmsr & mii::BMSR_EXTENDED != 0 {
                    (read(phy, mii::GCTRL).unwrap_or(0), read(phy, mii::GSTAT).unwrap_or(0))
                } else {
                    (0, 0)
                };
                let link = mii::resolve(anar, anlpar, gctrl, gstat).or_else(rgmii_status).unwrap_or_else(|| mii::parallel(anlpar));
                let cfg = MAC.read(NCFGR) & !desc::CFG_SPEED_BITS;
                MAC.write(NCFGR, cfg | desc::speed_bits(link.mbps, link.full));
                for r in [FRAMES_RX, FCS_ERRORS, SYMBOL_ERRORS, ALIGN_ERRORS, RESOURCE_ERRORS] {
                    let _ = MAC.read(r);
                }
                self.link = Some(link);
                self.check_at = Some(now + timer::us_to_ticks(CHECK_AFTER_US));
                println!("{name}: link up, {} Mb/s, {} duplex", link.mbps, if link.full { "full" } else { "half" });
            }
            (false, Some(_)) => {
                self.link = None;
                self.check_at = None;
                println!("{name}: link down");
            }
            _ => {}
        }
        if let Some(at) = self.check_at
            && now >= at
        {
            self.check_at = None;
            let good = MAC.read(FRAMES_RX);
            let bad = [FCS_ERRORS, SYMBOL_ERRORS, ALIGN_ERRORS].map(|r| MAC.read(r));
            let lost = MAC.read(RESOURCE_ERRORS);
            println!("{name}: first 5 s: {good} frames in, {} CRC, {} symbol, {} alignment errors, {lost} dropped for want of buffers", bad[0], bad[1], bad[2]);
            if good == 0 && bad.iter().any(|&b| b > 0) {
                println!("{name}: frames arrive damaged; the RGMII clock delays between RP1 and the PHY are likely wrong");
            }
        }
    }
}

impl Device for Gem {
    fn name(&self) -> &str {
        self.name
    }

    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn link_up(&self) -> bool {
        self.link.is_some()
    }

    fn speed(&self) -> Option<mii::Link> {
        self.link
    }

    fn transmit(&mut self, frame: &[u8]) -> bool {
        let g = self;
        if g.link.is_none() || frame.is_empty() || frame.len() > BUF {
            return false;
        }
        g.reap();
        let Some(i) = g.tx.claim() else { return false };
        let buf = g.mem.tx_bufs + i * BUF;
        unsafe { copy_nonoverlapping(frame.as_ptr(), buf as *mut u8, frame.len()) };
        dma::publish();
        dma::write32(g.tx_desc(i) + 4, desc::tx_ready(frame.len(), i + 1 == TX_COUNT));
        dma::publish();
        MAC.write(NCR, NCR_RUN | NCR_TX_START);
        g.active = true;
        true
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        let g = self;
        loop {
            let i = g.rx_next;
            let d = g.rx_desc(i);
            dma::publish();
            let state = desc::rx_state(dma::read32(d), dma::read32(d + 4));
            if state == Rx::Empty {
                return None;
            }
            g.rx_next = if i + 1 == RX_COUNT { 0 } else { i + 1 };
            g.active = true;
            let frame = match state {
                Rx::Frame(len) if (14..=BUF).contains(&len) => {
                    let mut v = alloc::vec![0u8; len];
                    dma::copy_out(g.mem.rx_bufs + i * BUF, &mut v);
                    Some(v)
                }
                _ => None,
            };
            g.rx_give(i);
            if frame.is_some() {
                return frame;
            }
        }
    }

    fn poll(&mut self, now: u64) {
        let g = self;
        g.active = false;
        g.reap();
        let rsr = MAC.read(RSR);
        if rsr != 0 {
            MAC.write(RSR, rsr);
        }
        let tsr = MAC.read(TSR);
        if tsr & !0x8 != 0 {
            MAC.write(TSR, tsr);
        }
        if g.tx.busy() > 0 {
            MAC.write(NCR, NCR_RUN | NCR_TX_START);
        }
        if now >= g.next_poll {
            g.next_poll = now + timer::us_to_ticks(LINK_POLL_US);
            g.check_link(now);
        }
    }

    fn next_wake(&self, now: u64) -> u64 {
        let g = self;
        let us = if g.active || g.tx.busy() > 0 { FAST_POLL_US } else { 10_000 };
        now.saturating_add(timer::us_to_ticks(us)).min(g.next_poll.max(now))
    }
}
