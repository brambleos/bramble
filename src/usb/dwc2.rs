use super::{
    Data, DeviceInfo, EpKind, Endpoint, Error, Host, HubParams, MAX_ENDPOINTS, NONE, Poll, RootPort, Setup, Speed,
};
use crate::{dma, mailbox, println, timer};

const MAX_CHANNELS: usize = 8;
const CHANNEL_BUF: usize = 1024;

const GAHBCFG: usize = 0x008;
const GUSBCFG: usize = 0x00C;
const GRSTCTL: usize = 0x010;
const GINTSTS: usize = 0x014;
const GINTMSK: usize = 0x018;
const GRXFSIZ: usize = 0x024;
const GNPTXFSIZ: usize = 0x028;
const GSNPSID: usize = 0x040;
const GHWCFG2: usize = 0x048;
const HPTXFSIZ: usize = 0x100;
const HCFG: usize = 0x400;
const HFNUM: usize = 0x408;
const HPRT: usize = 0x440;
const PCGCCTL: usize = 0xE00;
const HC_BASE: usize = 0x500;
const HCCHAR: usize = 0x00;
const HCSPLT: usize = 0x04;
const HCINT: usize = 0x08;
const HCINTMSK: usize = 0x0C;
const HCTSIZ: usize = 0x10;
const HCDMA: usize = 0x14;

const AHB_GLOBAL_INT: u32 = 1 << 0;
const AHB_AXI_BURST: u32 = 3 << 1;
const AHB_WAIT_AXI_WRITES: u32 = 1 << 4;
const AHB_DMA: u32 = 1 << 5;
const USB_PHYIF: u32 = 1 << 3;
const USB_ULPI_UTMI_SEL: u32 = 1 << 4;
const USB_SRP: u32 = 1 << 8;
const USB_HNP: u32 = 1 << 9;
const USB_ULPI_FSLS: u32 = 1 << 17;
const USB_ULPI_CLK_SUS_M: u32 = 1 << 19;
const USB_ULPI_EXT_VBUS_DRV: u32 = 1 << 20;
const USB_TERM_SEL_DL_PULSE: u32 = 1 << 22;
const USB_FORCE_HOST: u32 = 1 << 29;
const USB_FORCE_DEVICE: u32 = 1 << 30;
const MODE_HOST: u32 = 1 << 0;
const RST_SOFT: u32 = 1 << 0;
const RST_RX_FLUSH: u32 = 1 << 4;
const RST_TX_FLUSH: u32 = 1 << 5;
const RST_AHB_IDLE: u32 = 1 << 31;

const PRT_CONNECTED: u32 = 1 << 0;
const PRT_CONNECT_CHANGED: u32 = 1 << 1;
const PRT_ENABLED: u32 = 1 << 2;
const PRT_ENABLE_CHANGED: u32 = 1 << 3;
const PRT_OVERCURRENT_CHANGED: u32 = 1 << 5;
const PRT_RESET: u32 = 1 << 8;
const PRT_POWER: u32 = 1 << 12;
const PRT_W1C: u32 = PRT_CONNECT_CHANGED | PRT_ENABLED | PRT_ENABLE_CHANGED | PRT_OVERCURRENT_CHANGED;

const CHAR_IN: u32 = 1 << 15;
const CHAR_LOW_SPEED: u32 = 1 << 17;
const CHAR_ODD_FRAME: u32 = 1 << 29;
const CHAR_DISABLE: u32 = 1 << 30;
const CHAR_ENABLE: u32 = 1 << 31;
const SPLIT_COMPLETE: u32 = 1 << 16;
const SPLIT_ALL: u32 = 3 << 14;
const SPLIT_ENABLE: u32 = 1 << 31;

const INT_COMPLETE: u32 = 1 << 0;
const INT_HALTED: u32 = 1 << 1;
const INT_AHB_ERROR: u32 = 1 << 2;
const INT_STALL: u32 = 1 << 3;
const INT_NAK: u32 = 1 << 4;
const INT_ACK: u32 = 1 << 5;
const INT_NYET: u32 = 1 << 6;
const INT_XACT: u32 = 1 << 7;
const INT_ERRORS: u32 = INT_AHB_ERROR | (0xF << 7);

const TYPE_CONTROL: u32 = 0;
const TYPE_BULK: u32 = 2;
const TYPE_INTERRUPT: u32 = 3;
const PID_DATA0: u32 = 0;
const PID_DATA1: u32 = 2;
const PID_SETUP: u32 = 3;

const BUS_ALIAS: u32 = 0xC000_0000;
const CONTROL_TIMEOUT_US: u64 = 1_000_000;
const PACKET_TIMEOUT_US: u64 = 5_000;
const MIN_POLL_US: u64 = 4_000;
const MICROFRAME_US: u64 = 125;
const NONPERIODIC_COMPLETE_TRIES: u32 = 16;
const SPLIT_TIMEOUT_US: u64 = 1_000;
const PIPE_ERRORS: u8 = 4;
const MAX_PACKETS: usize = 1023;
const MAX_SEGMENT: usize = 64 << 10;
const BULK_ERRORS: u8 = 3;

#[derive(Clone, Copy)]
struct Target {
    address: u8,
    endpoint: u8,
    speed: Speed,
    kind: u32,
    is_in: bool,
    mps: u16,
    split: Option<(u8, u8)>,
}

#[derive(Clone, Copy)]
struct Xfer {
    addr: usize,
    len: usize,
    done: usize,
    seg: usize,
    size: usize,
    packets: usize,
    errors: u8,
}

#[derive(Clone, Copy)]
struct Pipe {
    target: Target,
    owner: u8,
    interval: u64,
    next_due: u64,
    pid: u32,
    errors: u8,
    started: Option<u64>,
    check_at: u64,
    xfer: Option<Xfer>,
}

pub struct Dwc2 {
    base: usize,
    channels: usize,
    bufs: [usize; MAX_CHANNELS],
    pipes: [Option<Pipe>; MAX_CHANNELS],
}

impl Dwc2 {
    fn read(&self, reg: usize) -> u32 {
        dma::read32(self.base + reg)
    }

    fn write(&self, reg: usize, value: u32) {
        dma::write32(self.base + reg, value)
    }

    fn wait(&self, reg: usize, mask: u32, set: bool, timeout_us: u64) -> bool {
        let deadline = timer::deadline_us(timeout_us);
        loop {
            if (self.read(reg) & mask != 0) == set {
                return true;
            }
            if timer::now() > deadline {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    pub fn new(base: usize) -> Result<Self, &'static str> {
        if let Err(e) = mailbox::power_on(mailbox::POWER_USB) {
            println!("usb: asking the firmware to power USB: {e}; trying the controller anyway");
        }
        let mut hc = Self { base, channels: 0, bufs: [0; MAX_CHANNELS], pipes: [None; MAX_CHANNELS] };
        if hc.read(GSNPSID) >> 16 != 0x4F54 {
            return Err("no DWC2 controller found");
        }
        hc.write(GAHBCFG, hc.read(GAHBCFG) & !AHB_GLOBAL_INT);

        hc.write(GUSBCFG, hc.read(GUSBCFG) & !(USB_ULPI_EXT_VBUS_DRV | USB_TERM_SEL_DL_PULSE));
        if !hc.wait(GRSTCTL, RST_AHB_IDLE, true, 100_000) {
            return Err("AHB not idle");
        }
        hc.write(GRSTCTL, RST_SOFT);
        if !hc.wait(GRSTCTL, RST_SOFT, false, 100_000) {
            return Err("core reset timed out");
        }
        timer::delay_ms(100);
        hc.write(GUSBCFG, hc.read(GUSBCFG) & !(USB_ULPI_UTMI_SEL | USB_PHYIF));
        let hw2 = hc.read(GHWCFG2);
        let ulpi_fsls = (hw2 >> 6) & 3 == 2 && (hw2 >> 8) & 3 == 1;
        let usb = hc.read(GUSBCFG) & !(USB_ULPI_FSLS | USB_ULPI_CLK_SUS_M);
        hc.write(GUSBCFG, if ulpi_fsls { usb | USB_ULPI_FSLS | USB_ULPI_CLK_SUS_M } else { usb });
        hc.channels = ((((hw2 >> 14) & 0xF) + 1) as usize).min(MAX_CHANNELS);
        hc.write(GAHBCFG, (hc.read(GAHBCFG) | AHB_DMA | AHB_WAIT_AXI_WRITES) & !AHB_AXI_BURST);
        hc.write(GUSBCFG, hc.read(GUSBCFG) & !(USB_HNP | USB_SRP));
        hc.write(GINTMSK, 0);
        if hc.read(GINTSTS) & MODE_HOST == 0 {
            hc.write(GUSBCFG, (hc.read(GUSBCFG) & !USB_FORCE_DEVICE) | USB_FORCE_HOST);
            if !hc.wait(GINTSTS, MODE_HOST, true, 200_000) {
                return Err("controller stays in device mode");
            }
        }

        hc.write(PCGCCTL, 0);
        hc.write(HCFG, (hc.read(HCFG) & !3) | ulpi_fsls as u32);
        hc.write(GRXFSIZ, 1024);
        hc.write(GNPTXFSIZ, 1024 | 1024 << 16);
        hc.write(HPTXFSIZ, 2048 | 1024 << 16);
        hc.write(GRSTCTL, RST_TX_FLUSH | 0x10 << 6);
        hc.wait(GRSTCTL, RST_TX_FLUSH, false, 10_000);
        hc.write(GRSTCTL, RST_RX_FLUSH);
        hc.wait(GRSTCTL, RST_RX_FLUSH, false, 10_000);
        timer::delay_us(1);
        let hprt = hc.read(HPRT) & !PRT_W1C;
        if hprt & PRT_POWER == 0 {
            hc.write(HPRT, hprt | PRT_POWER);
        }
        for buf in hc.bufs.iter_mut().take(hc.channels) {
            *buf = dma::alloc(CHANNEL_BUF, CHANNEL_BUF).ok_or("out of DMA memory")?;
        }
        Ok(hc)
    }

    pub fn registers(base: usize) -> [(&'static str, u32); 5] {
        [GSNPSID, GINTSTS, GUSBCFG, GRSTCTL, HPRT].map(|r| {
            let name = match r {
                GSNPSID => "id",
                GINTSTS => "status",
                GUSBCFG => "config",
                GRSTCTL => "reset",
                _ => "port",
            };
            (name, dma::read32(base + r))
        })
    }

    fn channel(&self, ch: usize, reg: usize) -> usize {
        HC_BASE + ch * 0x20 + reg
    }

    fn frame(&self) -> u32 {
        self.read(HFNUM) & 0xFFFF
    }

    fn wait_microframe(&self, target: u32) -> bool {
        let deadline = timer::deadline_us(2 * 1000);
        while self.frame() & 7 != target {
            if timer::now() > deadline {
                return false;
            }
            core::hint::spin_loop();
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn start(&self, ch: usize, t: &Target, pid: u32, at: usize, size: usize, packets: u32, complete: bool, odd: bool) {
        self.start_at(ch, t, pid, self.bufs[ch] + at, size, packets, complete, odd);
    }

    #[allow(clippy::too_many_arguments)]
    fn start_at(&self, ch: usize, t: &Target, pid: u32, addr: usize, size: usize, packets: u32, complete: bool, odd: bool) {
        self.write(self.channel(ch, HCINT), u32::MAX);
        self.write(self.channel(ch, HCINTMSK), 0);
        self.write(self.channel(ch, HCTSIZ), (size as u32 & 0x7_FFFF) | (packets & 0x3FF) << 19 | pid << 29);
        self.write(self.channel(ch, HCDMA), addr as u32 | BUS_ALIAS);
        let split = match t.split {
            Some((hub, port)) => {
                SPLIT_ENABLE | SPLIT_ALL | (hub as u32) << 7 | port as u32 | if complete { SPLIT_COMPLETE } else { 0 }
            }
            None => 0,
        };
        self.write(self.channel(ch, HCSPLT), split);
        let mut chr = (t.mps as u32 & 0x7FF)
            | (t.endpoint as u32) << 11
            | t.kind << 18
            | 1 << 20
            | (t.address as u32) << 22
            | CHAR_ENABLE;
        if t.is_in {
            chr |= CHAR_IN;
        }
        if t.speed == Speed::Low {
            chr |= CHAR_LOW_SPEED;
        }
        if odd {
            chr |= CHAR_ODD_FRAME;
        }
        dma::publish();
        self.write(self.channel(ch, HCCHAR), chr);
    }

    fn wait_halt(&self, ch: usize, timeout_us: u64) -> Option<u32> {
        let reg = self.channel(ch, HCINT);
        if self.wait(reg, INT_HALTED, true, timeout_us) {
            Some(self.read(reg))
        } else {
            let chr = self.read(self.channel(ch, HCCHAR));
            if chr & CHAR_ENABLE != 0 {
                self.write(self.channel(ch, HCCHAR), chr | CHAR_DISABLE | CHAR_ENABLE);
                self.wait(reg, INT_HALTED, true, 10_000);
            }
            None
        }
    }

    fn received(&self, ch: usize, size: usize) -> usize {
        size - (self.read(self.channel(ch, HCTSIZ)) & 0x7_FFFF) as usize
    }

    fn transfer(&self, ch: usize, t: &Target, pid: &mut u32, len: usize, deadline: u64) -> Result<usize, Error> {
        if t.split.is_some() {
            return self.split_transfer(ch, t, pid, len, deadline);
        }
        let mps = t.mps.max(1) as usize;
        let packets = len.div_ceil(mps).max(1);
        let size = if t.is_in { (packets * mps).min(CHANNEL_BUF) } else { len };
        self.start(ch, t, *pid, 0, size, packets as u32, false, false);
        let timeout = timer::ticks_to_us(deadline.saturating_sub(timer::now())).max(1000);
        let status = self.wait_halt(ch, timeout).ok_or(Error::Timeout)?;
        check(status)?;
        *pid = self.read(self.channel(ch, HCTSIZ)) >> 29 & 3;
        Ok(if t.is_in { self.received(ch, size).min(len) } else { len })
    }

    fn split_transfer(&self, ch: usize, t: &Target, pid: &mut u32, len: usize, deadline: u64) -> Result<usize, Error> {
        let mps = t.mps.max(1) as usize;
        let mut done = 0;
        loop {
            let size = if t.is_in { mps.min(CHANNEL_BUF - done) } else { (len - done).min(mps) };
            let n = self.split_packet(ch, t, *pid, self.bufs[ch] + done, size, deadline)?;
            *pid = if *pid == PID_DATA0 { PID_DATA1 } else { PID_DATA0 };
            done += n;
            if done >= len || (t.is_in && n < mps) || len == 0 {
                return Ok(done.min(len));
            }
        }
    }

    fn split_packet(&self, ch: usize, t: &Target, pid: u32, addr: usize, size: usize, deadline: u64) -> Result<usize, Error> {
        let mut errors = 0;
        'start: loop {
            if timer::now() > deadline {
                return Err(Error::Timeout);
            }
            self.start_at(ch, t, pid, addr, size, 1, false, self.frame() & 1 != 0);
            let status = self.wait_halt(ch, PACKET_TIMEOUT_US).ok_or(Error::Timeout)?;
            if status & INT_STALL != 0 {
                return Err(Error::Stall);
            }
            if status & INT_NAK != 0 {
                timer::delay_us(MICROFRAME_US);
                continue 'start;
            }
            if status & (INT_ERRORS | INT_NYET) != 0 || status & INT_ACK == 0 {
                errors += 1;
                if errors > 3 {
                    return Err(Error::Transfer(status as u8));
                }
                continue 'start;
            }
            let mut tries = NONPERIODIC_COMPLETE_TRIES;
            loop {
                if timer::now() > deadline {
                    return Err(Error::Timeout);
                }
                self.start_at(ch, t, pid, addr, size, 1, true, self.frame() & 1 != 0);
                let status = self.wait_halt(ch, PACKET_TIMEOUT_US).ok_or(Error::Timeout)?;
                if status & INT_COMPLETE != 0 {
                    return Ok(if t.is_in { self.received(ch, size) } else { size });
                }
                if status & INT_STALL != 0 {
                    return Err(Error::Stall);
                }
                if status & (INT_NYET | INT_ACK) != 0 && tries > 0 {
                    tries -= 1;
                    timer::delay_us(MICROFRAME_US);
                    continue;
                }
                if status & INT_NAK != 0 {
                    timer::delay_us(MICROFRAME_US);
                    continue 'start;
                }
                errors += 1;
                if errors > 3 {
                    return Err(Error::Transfer(status as u8));
                }
                continue 'start;
            }
        }
    }

    fn split_poll(&self, ch: usize, t: &Target, pid: u32) -> Result<usize, Error> {
        let size = t.mps as usize;
        self.start(ch, t, pid, 0, size, 1, false, self.frame() & 1 != 0);
        let status = self.wait_halt(ch, SPLIT_TIMEOUT_US).ok_or(Error::Timeout)?;
        let sent = self.frame() & 7;
        if status & INT_STALL != 0 {
            return Err(Error::Stall);
        }
        if status & INT_NAK != 0 {
            return Err(Error::Nak);
        }
        if status & (INT_ERRORS | INT_NYET) != 0 || sent == 6 {
            return Err(Error::Transfer(status as u8));
        }
        let mut frame = (sent + 2) & 7;
        for _ in 0..if sent == 5 { 2 } else { 3 } {
            if !self.wait_microframe(frame) {
                return Err(Error::Timeout);
            }
            self.start(ch, t, pid, 0, size, 1, true, self.frame() & 1 != 0);
            let status = self.wait_halt(ch, SPLIT_TIMEOUT_US).ok_or(Error::Timeout)?;
            if status & INT_COMPLETE != 0 {
                return Ok(self.received(ch, size));
            }
            if status & INT_STALL != 0 {
                return Err(Error::Stall);
            }
            if status & INT_NAK != 0 {
                return Err(Error::Nak);
            }
            if status & INT_NYET == 0 {
                return Err(Error::Transfer(status as u8));
            }
            frame = (frame + 1) & 7;
        }
        Err(Error::Transfer(INT_NYET as u8))
    }

    fn abort(&self, ch: usize) {
        let chr = self.read(self.channel(ch, HCCHAR));
        if chr & CHAR_ENABLE != 0 {
            self.write(self.channel(ch, HCCHAR), chr | CHAR_DISABLE | CHAR_ENABLE);
            self.wait(self.channel(ch, HCINT), INT_HALTED, true, 2_000);
        }
    }

    fn finish(&mut self, ch: usize, mut p: Pipe, result: Result<usize, Error>, buf: &mut [u8], now: u64) -> Poll {
        let poll = match result {
            Ok(n) => {
                p.errors = 0;
                let n = n.min(buf.len());
                dma::copy_out(self.bufs[ch], &mut buf[..n]);
                Poll::Data(n)
            }
            Err(Error::Nak) => {
                p.errors = 0;
                Poll::Pending
            }
            Err(Error::Stall) => Poll::Failed(Error::Stall),
            Err(e) => {
                p.errors += 1;
                if p.errors >= PIPE_ERRORS {
                    p.errors = 0;
                    Poll::Failed(e)
                } else {
                    p.next_due = now;
                    Poll::Pending
                }
            }
        };
        self.pipes[ch] = Some(p);
        poll
    }

    fn target(dev: &DeviceInfo, endpoint: u8, kind: u32, is_in: bool, mps: u16) -> Target {
        Target {
            address: dev.address,
            endpoint,
            speed: dev.speed,
            kind,
            is_in,
            mps,
            split: dev.tt.map(|tt| (tt.hub, tt.port)),
        }
    }
}

fn check(status: u32) -> Result<(), Error> {
    if status & INT_STALL != 0 {
        Err(Error::Stall)
    } else if status & INT_ERRORS != 0 {
        Err(Error::Transfer((status >> 2) as u8))
    } else if status & INT_COMPLETE == 0 {
        Err(if status & INT_NAK != 0 { Error::Nak } else { Error::Protocol })
    } else {
        Ok(())
    }
}

impl Host for Dwc2 {
    fn root_ports(&self) -> u8 {
        1
    }

    fn root_port(&mut self, _port: u8) -> RootPort {
        let hprt = self.read(HPRT);
        let changes = hprt & (PRT_CONNECT_CHANGED | PRT_ENABLE_CHANGED | PRT_OVERCURRENT_CHANGED);
        if changes != 0 {
            self.write(HPRT, (hprt & !PRT_W1C) | changes);
        }
        RootPort { connected: hprt & PRT_CONNECTED != 0, changed: hprt & PRT_CONNECT_CHANGED != 0 }
    }

    fn reset_root_port(&mut self, _port: u8) -> Result<Speed, Error> {
        if self.read(HPRT) & PRT_CONNECTED == 0 {
            return Err(Error::Gone);
        }
        let hprt = self.read(HPRT) & !PRT_W1C;
        self.write(HPRT, hprt | PRT_RESET);
        timer::delay_ms(50);
        let hprt = self.read(HPRT) & !PRT_W1C;
        self.write(HPRT, hprt & !PRT_RESET);
        timer::delay_ms(20);
        let hprt = self.read(HPRT);
        if hprt & PRT_ENABLED == 0 {
            return Err(Error::Protocol);
        }
        match (hprt >> 17) & 3 {
            0 => Ok(Speed::High),
            1 => Ok(Speed::Full),
            2 => Ok(Speed::Low),
            _ => Err(Error::Protocol),
        }
    }

    fn address(&mut self, dev: &mut DeviceInfo) -> Result<(), Error> {
        dev.address = 0;
        dev.mps0 = 8;
        let mut head = [0u8; 8];
        if self.control(dev, Setup::get_descriptor(super::DESC_DEVICE, 0, 8), Data::In(&mut head))? < 8 {
            return Err(Error::Protocol);
        }
        if !matches!(head[7], 8 | 16 | 32 | 64) {
            return Err(Error::Protocol);
        }
        dev.mps0 = head[7] as u16;
        let address = dev.index + 1;
        self.control(dev, Setup { request_type: 0, request: 5, value: address as u16, index: 0, length: 0 }, Data::None)?;
        timer::delay_ms(10);
        dev.address = address;
        Ok(())
    }

    fn control(&mut self, dev: &DeviceInfo, setup: Setup, mut data: Data) -> Result<usize, Error> {
        let len = data.len();
        if len > CHANNEL_BUF {
            return Err(Error::NoResources);
        }
        let deadline = timer::deadline_us(CONTROL_TIMEOUT_US);
        let buf = self.bufs[0];
        dma::copy_in(buf, &setup.bytes());
        let mut pid = PID_SETUP;
        self.transfer(0, &Self::target(dev, 0, TYPE_CONTROL, false, dev.mps0), &mut pid, 8, deadline)?;
        let is_in = data.is_in();
        let mut actual = 0;
        if len > 0 {
            if let Data::Out(bytes) = &data {
                dma::copy_in(buf, bytes);
            }
            pid = PID_DATA1;
            actual = self.transfer(0, &Self::target(dev, 0, TYPE_CONTROL, is_in, dev.mps0), &mut pid, len, deadline)?;
            if let Data::In(out) = &mut data {
                dma::copy_out(buf, &mut out[..actual]);
            }
        }
        pid = PID_DATA1;
        let status_in = len == 0 || !is_in;
        self.transfer(0, &Self::target(dev, 0, TYPE_CONTROL, status_in, dev.mps0), &mut pid, 0, deadline)?;
        Ok(actual)
    }

    fn configure(&mut self, dev: &DeviceInfo, endpoints: &[Endpoint]) -> Result<[u8; MAX_ENDPOINTS], Error> {
        let mut pipes = [NONE; MAX_ENDPOINTS];
        for (i, ep) in endpoints.iter().enumerate().take(MAX_ENDPOINTS) {
            let Some(ch) = (1..self.channels).find(|&c| self.pipes[c].is_none()) else {
                self.release_pipes(dev.index);
                return Err(Error::NoResources);
            };
            let interval_us = match dev.speed {
                Speed::Low | Speed::Full => ep.interval.max(1) as u64 * 1000,
                _ => (1u64 << (ep.interval.clamp(1, 16) - 1)) * MICROFRAME_US,
            };
            let mps = ep.mps.clamp(1, CHANNEL_BUF as u16);
            let kind = if ep.kind == EpKind::Interrupt { TYPE_INTERRUPT } else { TYPE_BULK };
            self.pipes[ch] = Some(Pipe {
                target: Self::target(dev, ep.number, kind, ep.kind != EpKind::BulkOut, mps),
                owner: dev.index,
                interval: timer::us_to_ticks(interval_us.max(MIN_POLL_US)),
                next_due: 0,
                pid: PID_DATA0,
                errors: 0,
                started: None,
                check_at: 0,
                xfer: None,
            });
            pipes[i] = ch as u8;
        }
        Ok(pipes)
    }

    fn set_hub(&mut self, _dev: &DeviceInfo, _hub: HubParams) -> Result<(), Error> {
        Ok(())
    }

    fn poll_pipe(&mut self, pipe: u8, buf: &mut [u8], now: u64) -> Poll {
        let ch = pipe as usize;
        let Some(Some(mut p)) = self.pipes.get(ch).copied() else { return Poll::Failed(Error::Gone) };
        let t = p.target;
        if t.kind != TYPE_INTERRUPT {
            return Poll::Failed(Error::Gone);
        }
        if let Some(started) = p.started {
            let status = self.read(self.channel(ch, HCINT));
            if status & INT_HALTED == 0 {
                if now.saturating_sub(started) < timer::us_to_ticks(PACKET_TIMEOUT_US) {
                    p.check_at = now + Self::step(&t);
                    self.pipes[ch] = Some(p);
                    return Poll::Pending;
                }
                self.abort(ch);
                p.started = None;
                return self.finish(ch, p, Err(Error::Timeout), buf, now);
            }
            p.started = None;
            let result = check(status).map(|_| {
                p.pid = self.read(self.channel(ch, HCTSIZ)) >> 29 & 3;
                self.received(ch, t.mps as usize)
            });
            return self.finish(ch, p, result, buf, now);
        }
        if now < p.next_due {
            return Poll::Pending;
        }
        p.next_due = now + p.interval;
        if t.split.is_none() {
            self.start(ch, &t, p.pid, 0, t.mps as usize, 1, false, self.frame() & 1 == 0);
            p.started = Some(now);
            p.check_at = now + Self::step(&t);
            self.pipes[ch] = Some(p);
            return Poll::Pending;
        }
        if self.frame() & 7 == 6 {
            p.next_due = now + timer::us_to_ticks(MICROFRAME_US);
            self.pipes[ch] = Some(p);
            return Poll::Pending;
        }
        let result = self.split_poll(ch, &t, p.pid);
        if result.is_ok() {
            p.pid = if p.pid == PID_DATA0 { PID_DATA1 } else { PID_DATA0 };
        }
        self.finish(ch, p, result, buf, now)
    }

    fn bulk_start(&mut self, pipe: u8, addr: usize, len: usize) -> Result<(), Error> {
        let ch = pipe as usize;
        let Some(Some(mut p)) = self.pipes.get(ch).copied() else { return Err(Error::Gone) };
        if p.target.kind != TYPE_BULK {
            return Err(Error::Gone);
        }
        if p.xfer.is_some() {
            self.abort(ch);
        }
        let mut x = Xfer { addr, len, done: 0, seg: 0, size: 0, packets: 0, errors: 0 };
        if p.target.split.is_none() {
            self.segment(ch, &p, &mut x);
        }
        p.xfer = Some(x);
        self.pipes[ch] = Some(p);
        Ok(())
    }

    fn bulk_poll(&mut self, pipe: u8) -> Poll {
        let ch = pipe as usize;
        let Some(Some(mut p)) = self.pipes.get(ch).copied() else { return Poll::Failed(Error::Gone) };
        let Some(mut x) = p.xfer else { return Poll::Failed(Error::Protocol) };
        let poll = if p.target.split.is_some() { self.split_step(ch, &mut p, &mut x) } else { self.bulk_step(ch, &mut p, &mut x) };
        p.xfer = matches!(poll, Poll::Pending).then_some(x);
        self.pipes[ch] = Some(p);
        poll
    }

    fn bulk_cancel(&mut self, pipe: u8) {
        let ch = pipe as usize;
        if let Some(Some(p)) = self.pipes.get_mut(ch)
            && p.xfer.take().is_some()
        {
            self.abort(ch);
        }
    }

    fn bulk_reset(&mut self, pipe: u8) {
        self.bulk_cancel(pipe);
        if let Some(Some(p)) = self.pipes.get_mut(pipe as usize) {
            p.pid = PID_DATA0;
        }
    }

    fn port_present(&self, _port: u8) -> bool {
        let hprt = self.read(HPRT);
        hprt & (PRT_CONNECTED | PRT_ENABLED) == PRT_CONNECTED | PRT_ENABLED && hprt & PRT_CONNECT_CHANGED == 0
    }

    fn release(&mut self, dev: &DeviceInfo) {
        self.release_pipes(dev.index);
    }

    fn service(&mut self) -> bool {
        false
    }

    fn next_wake(&self, _now: u64) -> Option<u64> {
        self.pipes
            .iter()
            .flatten()
            .filter(|p| p.target.kind == TYPE_INTERRUPT)
            .map(|p| if p.started.is_some() { p.check_at } else { p.next_due })
            .min()
    }
}

impl Dwc2 {
    fn release_pipes(&mut self, owner: u8) {
        for ch in 0..MAX_CHANNELS {
            if let Some(p) = self.pipes[ch].filter(|p| p.owner == owner) {
                if p.started.is_some() || p.xfer.is_some() {
                    self.abort(ch);
                }
                self.pipes[ch] = None;
            }
        }
    }

    fn segment(&self, ch: usize, p: &Pipe, x: &mut Xfer) {
        let t = &p.target;
        let mps = t.mps.max(1) as usize;
        let most = (MAX_PACKETS * mps).min(MAX_SEGMENT);
        x.seg = (x.len - x.done).min(most);
        x.packets = x.seg.div_ceil(mps).max(1);
        x.size = if t.is_in { x.packets * mps } else { x.seg };
        self.start_at(ch, t, p.pid, x.addr + x.done, x.size, x.packets as u32, false, false);
    }

    fn bulk_step(&self, ch: usize, p: &mut Pipe, x: &mut Xfer) -> Poll {
        let status = self.read(self.channel(ch, HCINT));
        if status & INT_HALTED == 0 {
            return Poll::Pending;
        }
        let t = p.target;
        let mps = t.mps.max(1) as usize;
        let tsiz = self.read(self.channel(ch, HCTSIZ));
        p.pid = tsiz >> 29 & 3;
        let moved = if t.is_in {
            x.size.saturating_sub((tsiz & 0x7_FFFF) as usize)
        } else {
            (x.packets.saturating_sub((tsiz >> 19 & 0x3FF) as usize) * mps).min(x.seg)
        };
        if status & INT_COMPLETE != 0 {
            let moved = if t.is_in { moved } else { x.seg };
            x.done += moved;
            x.errors = 0;
            if (t.is_in && moved < x.seg) || x.done >= x.len {
                return Poll::Data(x.done);
            }
            self.segment(ch, p, x);
            return Poll::Pending;
        }
        if status & INT_STALL != 0 {
            return Poll::Failed(Error::Stall);
        }
        x.done += moved;
        if status & INT_ERRORS & !INT_XACT != 0 {
            return Poll::Failed(Error::Transfer((status >> 2) as u8));
        }
        if status & INT_ERRORS != 0 || status & (INT_NAK | INT_NYET) == 0 {
            x.errors += 1;
            if x.errors >= BULK_ERRORS {
                return Poll::Failed(Error::Transfer((status >> 2) as u8));
            }
        }
        self.segment(ch, p, x);
        Poll::Pending
    }

    fn split_step(&self, ch: usize, p: &mut Pipe, x: &mut Xfer) -> Poll {
        let t = p.target;
        let mps = t.mps.max(1) as usize;
        let size = if t.is_in { mps } else { (x.len - x.done).min(mps) };
        match self.split_packet(ch, &t, p.pid, x.addr + x.done, size, timer::deadline_us(SPLIT_TIMEOUT_US)) {
            Ok(n) => {
                p.pid = if p.pid == PID_DATA0 { PID_DATA1 } else { PID_DATA0 };
                x.done += n;
                x.errors = 0;
                if x.done >= x.len || (t.is_in && n < mps) { Poll::Data(x.done) } else { Poll::Pending }
            }
            Err(Error::Stall) => Poll::Failed(Error::Stall),
            Err(Error::Timeout) => Poll::Pending,
            Err(e) => {
                x.errors += 1;
                if x.errors >= BULK_ERRORS { Poll::Failed(e) } else { Poll::Pending }
            }
        }
    }

    fn step(t: &Target) -> u64 {
        timer::us_to_ticks(if t.speed == Speed::High { 2 * MICROFRAME_US } else { 1000 })
    }
}
