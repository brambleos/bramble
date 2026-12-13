use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::bcm2712::{self as hw, Block, Bus, DmaCell, Setup, Stepping};
use super::hdmi::Screen;
use super::{fdt, iec958};
use crate::mmio::Mmio;
use crate::sync::SpinLock;
use crate::{dma, irq, println, smp, timer};

const PERIODS: usize = 4;
const PERIOD_FRAMES: usize = 960;
const PERIOD_WORDS: usize = PERIOD_FRAMES * 2;
const PERIOD_BYTES: usize = PERIOD_WORDS * 4;
const IDLE_STOP_US: u64 = 2_000_000;
const STALL_US: u64 = 250_000;
const DDC_TRIES: usize = 3;
const PORT_NAMES: [&str; 2] = ["HDMI0", "HDMI1"];

#[derive(Clone, Copy, Default)]
struct Port {
    hdmi: u64,
    hd: u64,
    packet: u64,
    rm: u64,
    phy: u64,
    ddc: Option<u64>,
    dmas: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Default)]
struct Found {
    ports: [Option<Port>; 2],
    dvp: Option<u64>,
    clock_hz: u64,
    clock_read: bool,
    hvs: Option<u64>,
}

#[derive(Clone, Copy, Default)]
struct Regs {
    hd: u64,
    hdmi: u64,
    packet: u64,
    dvp: u64,
    rm: u64,
    phy: u64,
    dma: u64,
    ddc: u64,
    hvs: u64,
}

impl Regs {
    fn base(&self, b: Block) -> u64 {
        match b {
            Block::Hd => self.hd,
            Block::Hdmi => self.hdmi,
            Block::Packet => self.packet,
            Block::Dvp => self.dvp,
            Block::Rm => self.rm,
            Block::Phy => self.phy,
            Block::Dma => self.dma,
            Block::Ddc => self.ddc,
            Block::Hvs => self.hvs,
        }
    }

    fn for_port(f: &Found, port: usize) -> Self {
        let p = f.ports[port].unwrap_or_default();
        Regs { hd: p.hd, hdmi: p.hdmi, packet: p.packet, dvp: f.dvp.unwrap_or(0), rm: p.rm, phy: p.phy, dma: 0, ddc: p.ddc.unwrap_or(0), hvs: f.hvs.unwrap_or(0) }
    }
}

impl Bus for Regs {
    fn read(&mut self, b: Block, off: usize) -> u32 {
        let base = self.base(b);
        if base == 0 {
            return 0;
        }
        unsafe { Mmio::new(base as usize) }.read(off)
    }

    fn write(&mut self, b: Block, off: usize, v: u32) {
        let base = self.base(b);
        if base != 0 {
            unsafe { Mmio::new(base as usize) }.write(off, v);
        }
    }

    fn delay_us(&mut self, us: u32) {
        timer::delay_us(us as u64);
    }
}

#[derive(Clone, Copy, Default)]
pub struct Counters {
    pub irqs: u64,
    pub periods: u64,
    pub mixed: u64,
    pub underruns: u64,
    pub overflows: u64,
    pub late: u64,
    pub dma_errors: u64,
    pub starts: u64,
    pub last_core: usize,
    pub core: usize,
}

struct Dev {
    port: usize,
    regs: Regs,
    cell: DmaCell,
    channel: u32,
    gic: u32,
    core: usize,
    cbs: u64,
    buffer: u64,
    rate: u32,
    setup: Setup,
    output: u32,
    name: String,
    framer: iec958::Framer,
    pcm: Vec<i16>,
    running: bool,
    filled: usize,
    fresh: bool,
    idle_since: Option<u64>,
    last_irq: u64,
    stalled: bool,
    n: Counters,
}

static DEV: SpinLock<Option<Dev>> = SpinLock::new(None);
static FOUND: SpinLock<Option<Found>> = SpinLock::new(None);
static WHY: SpinLock<String> = SpinLock::new(String::new());

fn find() -> Result<Found, String> {
    let blob = crate::dtb::raw().ok_or_else(|| String::from("the firmware passed no device tree"))?;
    let t = fdt::Tree::parse(blob).ok_or_else(|| String::from("the device tree could not be read"))?;
    let mut f = Found { clock_hz: hw::AUDIO_CLOCK_HZ, ..Default::default() };
    for (i, compat) in ["brcm,bcm2712-hdmi0", "brcm,bcm2712-hdmi1"].iter().enumerate() {
        let Some(&n) = t.compatible(compat).first() else { continue };
        let reg = |name: &str| t.reg_named(n, name).map(|r| r.0);
        let (Some(hdmi), Some(hd), Some(packet), Some(rm), Some(phy)) = (reg("hdmi"), reg("hd"), reg("packet"), reg("rm"), reg("phy")) else {
            println!("hdmi: device tree: {compat} lacks one of the hdmi, hd, packet, rm or phy registers");
            continue;
        };
        let ddc = t.u32_of(n, "ddc").and_then(|p| t.by_phandle(p)).and_then(|d| t.regs(d).first().map(|r| r.0)).filter(|&a| a != u64::MAX);
        let d = t.u32s(n, "dmas");
        let dmas = (d.len() >= 2).then(|| (d[0], d[1]));
        f.ports[i] = Some(Port { hdmi, hd, packet, rm, phy, ddc, dmas });
    }
    if f.ports.iter().all(Option::is_none) {
        return Err(String::from("the device tree has no brcm,bcm2712-hdmi0 or -hdmi1 node"));
    }
    if let Some(&n) = t.compatible("brcm,brcm2711-dvp").first() {
        f.dvp = t.regs(n).first().map(|r| r.0).filter(|&a| a != u64::MAX);
        if let Some(hz) = t.u32_of(n, "clocks").and_then(|p| t.by_phandle(p)).and_then(|c| t.u32_of(c, "clock-frequency")).filter(|&hz| hz > 0) {
            f.clock_hz = hz as u64;
            f.clock_read = true;
        }
    }
    f.hvs = t.compatible("brcm,bcm2712-hvs").first().and_then(|&n| t.regs(n).first().map(|r| r.0)).filter(|&a| a != u64::MAX);
    Ok(f)
}

struct DmaPick {
    base: u64,
    channel: u32,
    cell: u32,
    gic: u32,
}

fn pick_dma(port: &Port) -> Result<DmaPick, String> {
    let blob = crate::dtb::raw().ok_or_else(|| String::from("the firmware passed no device tree"))?;
    let t = fdt::Tree::parse(blob).ok_or_else(|| String::from("the device tree could not be read"))?;
    let (phandle, cell) = port.dmas.ok_or_else(|| String::from("the HDMI node has no dmas property"))?;
    let n = t.by_phandle(phandle).ok_or_else(|| format!("the dmas phandle {phandle:#x} names no node"))?;
    if !t.is_compatible(n, "brcm,bcm2712-dma") {
        return Err(String::from("the dmas phandle is not a brcm,bcm2712-dma controller"));
    }
    let (reg, size) = *t.regs(n).first().ok_or_else(|| String::from("the DMA controller has no reg"))?;
    let mask = t.u32_of(n, "brcm,dma-channel-mask").ok_or_else(|| String::from("the DMA controller has no brcm,dma-channel-mask"))?;
    let page = reg & !0xFFF;
    let inside = |c: u32| {
        let at = page + c as u64 * 0x100;
        at >= reg && at + 0x100 <= reg + size
    };
    let busy = |c: u32| {
        if !inside(c) {
            return true;
        }
        let m = unsafe { Mmio::new((page + c as u64 * 0x100) as usize) };
        m.read(hw::DMA_CS) & hw::CS_ACTIVE != 0 || m.read(hw::DMA_CB) != 0
    };
    let channel = hw::channel_of(mask, busy).ok_or_else(|| format!("no idle 40-bit DMA channel among 6-10 in mask {mask:#x}"))?;
    let gic = t.irq_named(n, &format!("dma{channel}")).ok_or_else(|| format!("the DMA controller lists no GIC interrupt named dma{channel}"))?;
    Ok(DmaPick { base: page + channel as u64 * 0x100, channel, cell, gic })
}

pub fn discover() -> bool {
    let mut slot = FOUND.lock();
    if slot.is_some() {
        return true;
    }
    match find() {
        Ok(f) => {
            *slot = Some(f);
            true
        }
        Err(e) => {
            drop(slot);
            println!("hdmi: device tree: {e}");
            *WHY.lock() = format!("the device tree lookup failed: {e}");
            false
        }
    }
}

fn found() -> Option<Found> {
    *FOUND.lock()
}

fn connected(f: &Found) -> [bool; 2] {
    let p0 = f.ports[0].map(|p| unsafe { Mmio::new(p.hdmi as usize) }.read(hw::HOTPLUG) & hw::HOTPLUG_CONNECTED != 0).unwrap_or(false);
    if p0 {
        return [true, false];
    }
    let p1 = f.ports[1].map(|p| unsafe { Mmio::new(p.hdmi as usize) }.read(hw::HOTPLUG) & hw::HOTPLUG_CONNECTED != 0).unwrap_or(false);
    [false, p1]
}

pub fn chosen_port() -> Option<usize> {
    crate::mailbox::display_size()?;
    let f = found()?;
    hw::pick_port(connected(&f))
}

pub fn port_name(port: usize) -> &'static str {
    PORT_NAMES[port & 1]
}

pub fn read_edid(port: usize) -> Result<Vec<[u8; 128]>, String> {
    let f = found().ok_or_else(|| String::from("the HDMI blocks were not found in the device tree"))?;
    let p = f.ports[port].ok_or_else(|| format!("{} is not in the device tree", port_name(port)))?;
    if p.ddc.is_none() {
        return Err(format!("{}'s ddc phandle names no I2C controller", port_name(port)));
    }
    let mut r = Regs::for_port(&f, port);
    hw::ddc_edid(&mut r, DDC_TRIES).map_err(|e| e.text())
}

fn pixel_clock(r: &mut Regs, screen: &Screen) -> (u64, String) {
    let rm = r.read(Block::Rm, hw::RM_OFFSET);
    let div = r.read(Block::Phy, hw::PLL_VCOCLK_DIV);
    let pll = hw::tmds_from_pll(rm, div);
    if let Some(hz) = pll.filter(|&hz| hw::plausible_clock(hz)) {
        let snapped = hw::snap_clock(hz);
        return (snapped, format!("read back from the PHY PLL (RM_OFFSET {rm:#x}, VCO divider {}: {} Hz{})", div & 0x3FF, hz, if snapped != hz { ", snapped to the CTA-861 clock" } else { "" }));
    }
    let bad = match pll {
        Some(hz) => format!("the PHY PLL readback gave {hz} Hz (RM_OFFSET {rm:#x}, VCO divider {}), which looks wrong", div & 0x3FF),
        None => format!("the PHY PLL readback is empty (RM_OFFSET {rm:#x}, VCO divider {})", div & 0x3FF),
    };
    let size = crate::mailbox::display_size();
    if let (Some(m), Some(hz)) = (screen.preferred, screen.pixel_hz)
        && size == Some((m.w, m.h))
    {
        return (hz, format!("from the EDID's preferred timing; {bad}"));
    }
    if let Some(hz) = size.and_then(|(w, h)| hw::clock_for_size(w, h)) {
        return (hz, format!("guessed from the firmware's display size; {bad}"));
    }
    (148_500_000, format!("assumed 1080p60; {bad}"))
}

fn stepping(r: &mut Regs) -> (Stepping, String) {
    let v = r.read(Block::Hvs, 0);
    match hw::stepping_of(v) {
        Some(s) => (s, format!("HVS version {:#x}", v & 0xFF)),
        None => {
            let s = if crate::board::bcm2712_d0() { Stepping::D0 } else { Stepping::C0 };
            (s, format!("HVS version {:#x} unknown, so taken from the SoC stepping register", v & 0xFF))
        }
    }
}

fn audio_core() -> usize {
    let mask = smp::runner_mask() & !1;
    if mask == 0 { 0 } else { 63 - mask.leading_zeros() as usize }
}

fn off(why: String) -> bool {
    println!("hdmi: audio output is off: {why}");
    *WHY.lock() = why;
    false
}

pub fn why() -> String {
    WHY.lock().clone()
}

fn pick_rate(screen: &Screen) -> u32 {
    if screen.rates.is_empty() || screen.rates.contains(&48_000) || !screen.rates.contains(&44_100) { 48_000 } else { 44_100 }
}

pub fn init(screen: &Screen) -> bool {
    let Some(f) = found() else {
        let w = why();
        return off(if w.is_empty() { String::from("the HDMI blocks were not found in the device tree") } else { w });
    };
    if crate::mailbox::display_size().is_none() {
        return off(String::from("the firmware reports no screen, so the HDMI blocks are left alone"));
    }
    let Some(port) = screen.port.or_else(|| hw::pick_port(connected(&f))) else {
        return off(String::from("no screen is plugged into HDMI0 or HDMI1 (hotplug bit 0 is clear on both)"));
    };
    let Some(p) = f.ports[port] else {
        return off(format!("{} is not in the device tree", port_name(port)));
    };
    let name = port_name(port);
    if f.dvp.is_none() {
        return off(String::from("the brcm,brcm2711-dvp clock node is not in the device tree, so the 108 MHz audio clock gate cannot be opened"));
    }
    let mut r = Regs::for_port(&f, port);
    let sched = r.read(Block::Hdmi, hw::SCHEDULER_CONTROL);
    if sched & (hw::MODE_HDMI | hw::HDMI_ACTIVE) != hw::MODE_HDMI | hw::HDMI_ACTIVE {
        return off(format!("the firmware drives {name} in DVI mode (SCHEDULER_CONTROL {sched:#x}), which carries no sound; add hdmi_drive=2 to config.txt"));
    }
    if hw::packet_ram_on(&mut r) {
        println!("hdmi: {name} packet RAM was off; turned it on (RAM_PACKET_CONFIG bit 16)");
    }
    let gated = hw::audio_clock_on(&mut r, port);
    let (step, step_how) = stepping(&mut r);
    let pick = match pick_dma(&p) {
        Ok(d) => d,
        Err(e) => return off(format!("DMA set-up failed: {e}")),
    };
    let (tmds, how) = pixel_clock(&mut r, screen);
    println!("hdmi: {name} pixel clock {}.{:03} MHz, {how}", tmds / 1_000_000, tmds / 1000 % 1000);
    let (Some(cbs), Some(buffer)) = (dma::alloc(PERIODS * hw::CB_BYTES, 64), dma::alloc(PERIODS * PERIOD_BYTES, 64)) else {
        return off(String::from("no room in the DMA pool for the ring buffer"));
    };
    let (cbs, buffer) = (cbs as u64, buffer as u64);
    let rate = pick_rate(screen);
    let setup = Setup { port, rate, tmds_hz: tmds, clock_hz: f.clock_hz, stepping: step, b_code: iec958::PREAMBLE_B };
    if let Err(e) = hw::start(&mut r, &setup) {
        return off(format!("MAI set-up failed: {}", e.text()));
    }
    let cell = hw::dma_cell(pick.cell);
    r.dma = pick.base;
    let dest = p.hd + hw::MAI_DATA[port] as u64;
    for (i, cb) in hw::ring(cbs, buffer, PERIODS, PERIOD_BYTES as u32, dest, &cell).iter().enumerate() {
        for (k, w) in cb.iter().enumerate() {
            dma::write32(cbs as usize + i * hw::CB_BYTES + 4 * k, *w);
        }
    }
    dma::publish();
    let core = audio_core();
    let Some(target) = irq::route_audio(pick.gic, core) else {
        return off(format!("GIC interrupt {} for DMA channel {} cannot be routed", pick.gic, pick.channel));
    };
    let label = if screen.name.is_empty() { String::from("HDMI") } else { screen.name.clone() };
    let auto = screen.audio || !screen.found;
    let output = super::register_with("hdmi", &label, rate, auto);
    *DEV.lock() = Some(Dev {
        port,
        regs: r,
        cell,
        channel: pick.channel,
        gic: pick.gic,
        core,
        cbs,
        buffer,
        rate,
        setup,
        output,
        name: label.clone(),
        framer: iec958::Framer::new(rate, 16),
        pcm: vec![0; PERIOD_WORDS],
        running: false,
        filled: 0,
        fresh: false,
        idle_since: None,
        last_irq: 0,
        stalled: false,
        n: Counters { core, ..Counters::default() },
    });
    if core != 0 {
        smp::serve_irqs(core);
    }
    irq::enable(irq::Source::Audio);
    println!(
        "hdmi: {name} audio ready for {label} at {rate} Hz: MAI at {:#x} ({step:?}, {step_how}), audio clock {} MHz{}{}, DMA channel {} DREQ {} (GIC {}, CPU interface mask {target:#x}), {PERIODS} x {} ms periods refilled on core {core}{}",
        p.hd,
        f.clock_hz / 1_000_000,
        if f.clock_read { "" } else { " (assumed)" },
        if gated { ", gate opened" } else { ", gate was open" },
        pick.channel,
        cell.dreq,
        pick.gic,
        PERIOD_FRAMES as u32 * 1000 / rate,
        if core == 0 { " (no other core runs, so the interrupt goes to core 0)" } else { "" }
    );
    if !auto {
        println!("hdmi: {label} takes no audio, so HDMI is not chosen automatically; pick it with: sound output hdmi");
    }
    true
}

impl Dev {
    fn fill(&mut self, i: usize, silent: bool) {
        let pcm = &mut self.pcm[..PERIOD_WORDS];
        if silent || !super::pull(self.output, self.rate, pcm) {
            if silent {
                pcm.fill(0);
            }
        } else {
            self.n.mixed += 1;
        }
        let at = self.buffer as usize + i * PERIOD_BYTES;
        let words = unsafe { core::slice::from_raw_parts_mut(at as *mut u32, PERIOD_WORDS) };
        self.framer.fill(&self.pcm[..PERIOD_WORDS], words);
    }

    fn start(&mut self, now: u64) {
        hw::dma_stop(&mut self.regs);
        for i in 0..PERIODS {
            self.fill(i, true);
        }
        dma::publish();
        hw::clear_status(&mut self.regs, self.port);
        self.filled = 0;
        self.fresh = true;
        self.last_irq = now;
        self.idle_since = None;
        self.running = true;
        self.n.starts += 1;
        hw::dma_start(&mut self.regs, self.cbs, &self.cell);
    }

    fn stop(&mut self) -> bool {
        self.running = false;
        hw::dma_stop(&mut self.regs)
    }

    fn on_irq(&mut self) {
        let cs = hw::dma_ack(&mut self.regs, &self.cell);
        self.n.irqs += 1;
        self.n.last_core = smp::core_id();
        self.last_irq = timer::now();
        if cs & hw::CS_ERR != 0 {
            self.n.dma_errors += 1;
        }
        let ctl = hw::clear_status(&mut self.regs, self.port);
        if self.fresh {
            self.fresh = false;
        } else {
            self.n.underruns += u64::from(ctl & hw::MAI_ERRORE != 0);
            self.n.overflows += u64::from(ctl & hw::MAI_ERRORF != 0);
            self.n.late += u64::from(ctl & hw::MAI_DLATE != 0);
        }
        if !self.running {
            return;
        }
        let Some(now) = hw::playing(self.regs.read(Block::Dma, hw::DMA_CB), self.cbs, PERIODS) else { return };
        while self.filled != now {
            self.fill(self.filled, false);
            self.filled = (self.filled + 1) % PERIODS;
            self.n.periods += 1;
        }
        dma::publish();
    }

    fn summary(&self) -> String {
        let n = &self.n;
        format!("{} periods, {} DMA interrupts on core {}, {} MAI underruns, {} overflows, {} late, {} DMA errors so far", n.periods, n.irqs, n.last_core, n.underruns, n.overflows, n.late, n.dma_errors)
    }
}

pub fn on_irq() {
    if let Some(d) = DEV.lock().as_mut() {
        d.on_irq();
    }
}

pub fn poll(now: u64) {
    let mut g = DEV.lock();
    let Some(d) = g.as_mut() else { return };
    let active = super::is_active(d.output);
    let busy = active && super::busy();
    if !d.running {
        if busy && !d.stalled {
            d.start(now);
            println!("hdmi: {} audio playing to {} at {} Hz", port_name(d.port), d.name, d.rate);
        }
        return;
    }
    if timer::ticks_to_us(now.saturating_sub(d.last_irq)) > STALL_US {
        let (cs, cb) = (d.regs.read(Block::Dma, hw::DMA_CS), d.regs.read(Block::Dma, hw::DMA_CB));
        let ctl = d.regs.read(Block::Hd, hw::MAI_CTL[d.port]);
        d.stop();
        hw::stop(&mut d.regs, d.port);
        d.stalled = true;
        let output = d.output;
        println!(
            "hdmi: no DMA interrupt for {} ms (channel {} CS {cs:#x} CB {cb:#x}, MAI_CTL {ctl:#x}, GIC {} to core {}, {} interrupts taken there); HDMI audio is turned off",
            STALL_US / 1000,
            d.channel,
            d.gic,
            d.core,
            smp::served(d.core)
        );
        drop(g);
        irq::disable(irq::Source::Audio);
        super::unregister(output);
        *WHY.lock() = String::from("the DMA interrupt never arrived, so HDMI audio was turned off");
        return;
    }
    if busy {
        d.idle_since = None;
    } else if d.idle_since.is_none() {
        d.idle_since = Some(now);
    }
    if !active || d.idle_since.is_some_and(|t| timer::ticks_to_us(now.saturating_sub(t)) > IDLE_STOP_US) {
        let drained = d.stop();
        println!("hdmi: audio stopped{}; {}", if drained { "" } else { " (DMA writes still outstanding after 100 polls)" }, d.summary());
    }
}

pub fn running() -> bool {
    DEV.lock().as_ref().is_some_and(|d| d.running)
}

pub fn output() -> Option<u32> {
    DEV.lock().as_ref().map(|d| d.output)
}

pub fn counters() -> Option<Counters> {
    DEV.lock().as_ref().map(|d| d.n)
}

pub fn position() -> Option<usize> {
    let mut g = DEV.lock();
    let d = g.as_mut()?;
    let (src, srci) = (d.regs.read(Block::Dma, hw::DMA_SRC), d.regs.read(Block::Dma, hw::DMA_SRCI));
    hw::position(src, srci, d.buffer, PERIODS * PERIOD_BYTES)
}

pub fn describe() -> Option<String> {
    DEV.lock().as_ref().map(|d| format!("{} on {} at {} Hz, DMA channel {}, refilled on core {}", d.name, port_name(d.port), d.rate, d.channel, d.core))
}

pub fn set_rate(rate: u32) -> Result<u32, String> {
    let mut g = DEV.lock();
    let d = g.as_mut().ok_or_else(why)?;
    let old = d.rate;
    if rate == old {
        return Ok(old);
    }
    d.stop();
    let Some(mut dev) = g.take() else { return Err(why()) };
    drop(g);
    let mut setup = dev.setup;
    setup.rate = rate;
    let result = hw::start(&mut dev.regs, &setup);
    if result.is_ok() {
        dev.setup = setup;
        dev.rate = rate;
        dev.framer = iec958::Framer::new(rate, 16);
    } else {
        let _ = hw::start(&mut dev.regs, &dev.setup);
    }
    *DEV.lock() = Some(dev);
    result.map(|_| old).map_err(|e| String::from(e.text()))
}

pub fn status() -> String {
    let mut g = DEV.lock();
    let Some(d) = g.as_mut() else { return format!("HDMI audio is off: {}\n", why()) };
    let port = d.port;
    let ctl = d.regs.read(Block::Hd, hw::MAI_CTL[port]);
    let cs = d.regs.read(Block::Dma, hw::DMA_CS);
    let debug = d.regs.read(Block::Dma, hw::DMA_DEBUG);
    format!(
        "{}\nMAI_CTL {ctl:#06x} (enable {}, FIFO {}{}), DMA CS {cs:#010x} (active {}, error {}), DEBUG {debug:#x}\n",
        d.summary(),
        u8::from(ctl & hw::MAI_ENABLE != 0),
        if ctl & hw::MAI_EMPTY != 0 { "empty" } else if ctl & hw::MAI_FULL != 0 { "full" } else { "partly filled" },
        if ctl & hw::MAI_STICKY != 0 { ", error bits set" } else { "" },
        u8::from(cs & hw::CS_ACTIVE != 0),
        u8::from(cs & hw::CS_ERR != 0),
    )
}

pub fn regs_text() -> String {
    let Some(f) = found() else { return format!("hdmi: no HDMI blocks: {}\n", why()) };
    let g = DEV.lock();
    let (port, dma_base) = match g.as_ref() {
        Some(d) => (Some(d.port), d.regs.dma),
        None => (None, 0),
    };
    drop(g);
    let Some(port) = port.or_else(chosen_port) else { return String::from("hdmi: no screen on HDMI0 or HDMI1, so no registers are read\n") };
    let mut r = Regs::for_port(&f, port);
    r.dma = dma_base;
    let p = f.ports[port].unwrap_or_default();
    let mut t = format!("{} (read-only dump; hdmi {:#x}, hd {:#x}, packet {:#x}, rm {:#x}, phy {:#x}, dvp {:#x}, hvs {:#x}, dma channel {:#x})\n", port_name(port), p.hdmi, p.hd, p.packet, p.rm, p.phy, r.dvp, r.hvs, r.dma);
    let rows: [(&str, Block, usize); 24] = [
        ("HOTPLUG", Block::Hdmi, hw::HOTPLUG),
        ("SCHEDULER_CONTROL", Block::Hdmi, hw::SCHEDULER_CONTROL),
        ("RAM_PACKET_CONFIG", Block::Hdmi, hw::RAM_PACKET_CONFIG),
        ("RAM_PACKET_STATUS", Block::Hdmi, hw::RAM_PACKET_STATUS),
        ("AUDIO_PACKET_CONFIG", Block::Hdmi, hw::AUDIO_PACKET_CONFIG),
        ("MAI_CONFIG", Block::Hdmi, hw::MAI_CONFIG),
        ("MAI_CHANNEL_MAP", Block::Hdmi, hw::MAI_CHANNEL_MAP),
        ("CRP_CFG", Block::Hdmi, hw::CRP_CFG),
        ("CTS_0", Block::Hdmi, hw::CTS_0),
        ("CTS_1", Block::Hdmi, hw::CTS_1),
        ("MAI_CTL", Block::Hd, hw::MAI_CTL[port]),
        ("MAI_THR", Block::Hd, hw::MAI_THR[port]),
        ("MAI_FMT", Block::Hd, hw::MAI_FMT[port]),
        ("MAI_SMP", Block::Hd, hw::MAI_SMP[port]),
        ("VID_CTL", Block::Hd, hw::VID_CTL[port]),
        ("DVP clock gate", Block::Dvp, hw::DVP_CLOCK_GATE),
        ("RM_OFFSET", Block::Rm, hw::RM_OFFSET),
        ("PLL_VCOCLK_DIV", Block::Phy, hw::PLL_VCOCLK_DIV),
        ("HVS version", Block::Hvs, 0),
        ("DMA CS", Block::Dma, hw::DMA_CS),
        ("DMA CB", Block::Dma, hw::DMA_CB),
        ("DMA DEBUG", Block::Dma, hw::DMA_DEBUG),
        ("DMA TI", Block::Dma, hw::DMA_TI),
        ("DMA SRC", Block::Dma, hw::DMA_SRC),
    ];
    for (label, b, off) in rows {
        if r.base(b) == 0 {
            continue;
        }
        t.push_str(&format!("{label:<20} {:<7} +{off:#05x}  {:#010x}\n", format!("{b:?}").to_lowercase(), r.read(b, off)));
    }
    if r.dma != 0 {
        for (label, off) in [("DMA SRCI", hw::DMA_SRCI), ("DMA DEST", hw::DMA_DEST), ("DMA DESTI", hw::DMA_DESTI), ("DMA LEN", hw::DMA_LEN), ("DMA NEXT_CB", hw::DMA_NEXT_CB), ("DMA DEBUG2", hw::DMA_DEBUG2)] {
            t.push_str(&format!("{label:<20} dma     +{off:#05x}  {:#010x}\n", r.read(Block::Dma, off)));
        }
    }
    let base = hw::slot_offset(hw::AUDIO_SLOT);
    let words: Vec<String> = (0..hw::SLOT_WORDS).map(|i| format!("{:08x}", r.read(Block::Packet, base + 4 * i))).collect();
    t.push_str(&format!("audio InfoFrame slot 4 (packet +{base:#x}): {}\n", words.join(" ")));
    t
}
