use super::{
    Data, DeviceInfo, EpKind, Endpoint, Error, Host, HubParams, MAX_DEVICES, MAX_ENDPOINTS, Poll, RootPort, Setup, Speed,
};
use crate::{dma, timer};
use alloc::collections::VecDeque;

const PIPES: usize = 16;
const EVENT_TRBS: usize = 256;
const COMMAND_TRBS: usize = 64;
const EP0_TRBS: usize = 32;
const PIPE_TRBS: usize = 16;
const CONTROL_BUF: usize = 1024;
const PIPE_BUF: usize = 1024;
const TRB: usize = 16;
const TD_TRBS: usize = 4;
const TRB_SPAN: usize = 64 << 10;
const BULK_AVG_TRB: u32 = 3072;
const ISO_TRBS: usize = 256;
const ISO_BUF: usize = 64 << 10;
const ISO_SPARE: usize = 4;

const CAP_HCSPARAMS1: usize = 0x04;
const CAP_HCSPARAMS2: usize = 0x08;
const CAP_HCCPARAMS1: usize = 0x10;
const CAP_DBOFF: usize = 0x14;
const CAP_RTSOFF: usize = 0x18;

const OP_USBCMD: usize = 0x00;
const OP_USBSTS: usize = 0x04;
const OP_PAGESIZE: usize = 0x08;
const OP_CRCR: usize = 0x18;
const OP_DCBAAP: usize = 0x30;
const OP_CONFIG: usize = 0x38;
const OP_PORTSC: usize = 0x400;

const CMD_RUN: u32 = 1 << 0;
const CMD_RESET: u32 = 1 << 1;
const STS_HALTED: u32 = 1 << 0;
const STS_NOT_READY: u32 = 1 << 11;

const IR0: usize = 0x20;
const IR_IMAN: usize = 0x00;
const IR_IMOD: usize = 0x04;
const IR_ERSTSZ: usize = 0x08;
const IR_ERSTBA: usize = 0x10;
const IR_ERDP: usize = 0x18;
const ERDP_BUSY: u64 = 1 << 3;

const PORT_CCS: u32 = 1 << 0;
const PORT_PED: u32 = 1 << 1;
const PORT_PR: u32 = 1 << 4;
const PORT_PP: u32 = 1 << 9;
const PORT_CSC: u32 = 1 << 17;
const PORT_PRC: u32 = 1 << 21;
const PORT_CHANGES: u32 = 0x7F << 17;
const PORT_KEEP: u32 = PORT_PP | (3 << 14) | (7 << 25);
const PORT_WRC: u32 = 1 << 19;
const PORT_WPR: u32 = 1 << 31;
const PLS_INACTIVE: u32 = 6;
const PLS_COMPLIANCE: u32 = 10;
const DWC3_GCTL: usize = 0xC110;
const DWC3_GUCTL1: usize = 0xC11C;
const DWC3_GSNPSID: usize = 0xC120;
const DWC3_GUSB2PHYCFG: usize = 0xC200;
const DWC3_GUSB3PIPECTL: usize = 0xC2C0;
#[cfg(feature = "pi5")]
const PIPE_DISRXDETINP3: u32 = 1 << 28;
#[cfg(feature = "pi5")]
const GUCTL1_PARKMODE_OFF: u32 = 7 << 15;
const LINK_STATES: [&str; 16] = ["U0", "U1", "U2", "U3", "disabled", "RxDetect", "inactive", "polling", "recovery", "hot reset", "compliance", "test", "12", "13", "14", "resume"];

const TRB_NORMAL: u32 = 1;
const TRB_ISOCH: u32 = 5;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_DISABLE_SLOT: u32 = 10;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_ENDPOINT: u32 = 12;
const TRB_EVALUATE_CONTEXT: u32 = 13;
const TRB_RESET_ENDPOINT: u32 = 14;
const TRB_STOP_ENDPOINT: u32 = 15;
const TRB_SET_DEQUEUE: u32 = 16;
const TRB_NOOP_COMMAND: u32 = 23;
const EVENT_TRANSFER: u32 = 32;
const EVENT_COMMAND: u32 = 33;
const EVENT_PORT: u32 = 34;

const TRB_CYCLE: u32 = 1 << 0;
const TRB_TOGGLE: u32 = 1 << 1;
const TRB_ISP: u32 = 1 << 2;
const TRB_CHAIN: u32 = 1 << 4;
const TRB_IOC: u32 = 1 << 5;
const TRB_IDT: u32 = 1 << 6;
const TRB_IN: u32 = 1 << 16;
const TRB_SIA: u32 = 1 << 31;

const CODE_SUCCESS: u8 = 1;
const CODE_STALL: u8 = 6;
const CODE_SHORT: u8 = 13;
const CODE_RING_UNDERRUN: u8 = 14;
const CODE_MISSED_SERVICE: u8 = 23;
const CODE_STOPPED: u8 = 26;
const CODE_STOPPED_SHORT: u8 = 28;

const EP_ISOCH_OUT: u32 = 1;
const EP_BULK_OUT: u32 = 2;
const EP_CONTROL: u32 = 4;
const EP_BULK_IN: u32 = 6;
const EP_INTERRUPT_IN: u32 = 7;

const COMMAND_TIMEOUT_US: u64 = 2_000_000;
const CONTROL_TIMEOUT_US: u64 = 1_000_000;
const POLL_INTERVAL_US: u64 = 4_000;

#[derive(Clone, Copy)]
struct Ring {
    base: usize,
    trbs: usize,
    enqueue: usize,
    cycle: bool,
}

impl Ring {
    const EMPTY: Self = Self { base: 0, trbs: 0, enqueue: 0, cycle: true };

    fn alloc(trbs: usize, offset: u64) -> Option<Self> {
        let bytes = trbs * TRB;
        let mut ring = Self { base: dma::alloc(bytes, bytes)?, trbs, enqueue: 0, cycle: true };
        ring.reset(offset);
        Some(ring)
    }

    fn reset(&mut self, offset: u64) {
        dma::zero(self.base, self.trbs * TRB);
        let link = self.base + (self.trbs - 1) * TRB;
        dma::write64(link, self.base as u64 + offset);
        dma::write32(link + 12, TRB_LINK << 10 | TRB_TOGGLE);
        self.enqueue = 0;
        self.cycle = true;
    }

    fn push(&mut self, param: u64, status: u32, control: u32) -> usize {
        let at = self.base + self.enqueue * TRB;
        dma::write64(at, param);
        dma::write32(at + 8, status);
        dma::publish();
        dma::write32(at + 12, control | self.cycle as u32);
        self.enqueue += 1;
        if self.enqueue == self.trbs - 1 {
            let link = self.base + self.enqueue * TRB;
            let control = (dma::read32(link + 12) & !(TRB_CYCLE | TRB_CHAIN)) | (control & TRB_CHAIN);
            dma::publish();
            dma::write32(link + 12, control | self.cycle as u32);
            self.cycle = !self.cycle;
            self.enqueue = 0;
        }
        at
    }

    fn dequeue(&self, offset: u64) -> u64 {
        ((self.base + self.enqueue * TRB) as u64 + offset) | self.cycle as u64
    }
}

#[derive(Clone, Copy)]
struct Event {
    param: u64,
    status: u32,
    control: u32,
}

impl Event {
    fn kind(&self) -> u32 {
        (self.control >> 10) & 0x3F
    }
    fn code(&self) -> u8 {
        (self.status >> 24) as u8
    }
    fn residual(&self) -> usize {
        (self.status & 0xFF_FFFF) as usize
    }
    fn slot(&self) -> u8 {
        (self.control >> 24) as u8
    }
    fn endpoint(&self) -> u8 {
        ((self.control >> 16) & 0x1F) as u8
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PipeState {
    Idle,
    Pending,
    Done(u8, usize),
}

#[derive(Clone, Copy)]
struct Pipe {
    used: bool,
    kind: EpKind,
    slot: u8,
    dci: u8,
    ring: Ring,
    buf: usize,
    len: usize,
    ctx: [u32; 3],
    td: [u64; TD_TRBS],
    ends: [u32; TD_TRBS],
    trbs: u8,
    state: PipeState,
}

impl Pipe {
    fn finish(&mut self, event: &Event) {
        let n = self.trbs as usize;
        let Some(i) = self.td[..n].iter().position(|&t| t == event.param) else { return };
        let code = event.code();
        if code == CODE_SUCCESS && i + 1 < n {
            return;
        }
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        let len = self.ends[i] as usize - start;
        self.state = PipeState::Done(code, start + len.saturating_sub(event.residual()));
    }
}

struct Iso {
    pipe: usize,
    ring: Ring,
    buf: usize,
    head: usize,
    flight: VecDeque<(u64, usize, usize)>,
    underruns: u32,
    missed: u32,
    errors: u32,
}

impl Iso {
    fn used(&self) -> usize {
        match (self.flight.front(), self.flight.back()) {
            (Some(&(_, first, _)), Some(&(_, last, len))) => {
                let end = last + len;
                if end >= first { end - first } else { ISO_BUF - first + end }
            }
            _ => 0,
        }
    }

    fn room(&self, mps: usize) -> usize {
        let trbs = (ISO_TRBS - 1).saturating_sub(self.flight.len() + ISO_SPARE);
        let bytes = ISO_BUF.saturating_sub(self.used() + 2 * mps.max(1));
        trbs.min(bytes / mps.max(1))
    }

    fn place(&mut self, len: usize) -> usize {
        let at = if self.head + len > ISO_BUF { 0 } else { self.head };
        self.head = at + len;
        at
    }

    fn complete(&mut self, event: &Event) {
        let code = event.code();
        match code {
            CODE_RING_UNDERRUN => {
                self.underruns += 1;
                return;
            }
            CODE_MISSED_SERVICE => self.missed += 1,
            CODE_SUCCESS | CODE_SHORT | CODE_STOPPED..=CODE_STOPPED_SHORT => {}
            _ => self.errors += 1,
        }
        if let Some(i) = self.flight.iter().position(|t| t.0 == event.param) {
            self.flight.drain(..=i);
        }
        if self.flight.is_empty() {
            self.head = 0;
        }
    }
}

#[derive(Clone, Copy)]
struct Slot {
    id: u8,
    context: usize,
    ep0: Ring,
    entries: u8,
    hub: Option<HubParams>,
}

pub struct Xhci {
    op: usize,
    rt: usize,
    db: usize,
    offset: u64,
    ports: u8,
    max_slots: u8,
    ctx: usize,
    dcbaa: usize,
    commands: Ring,
    events: usize,
    event_index: usize,
    event_cycle: bool,
    input: usize,
    control_buf: usize,
    slots: [Slot; MAX_DEVICES],
    pipes: [Pipe; PIPES],
    port_event: bool,
    usb3: u32,
    warmed: u32,
    iso: Option<Iso>,
    iso_mem: Option<(Ring, usize)>,
}

fn wait(timeout_us: u64, mut done: impl FnMut() -> bool) -> bool {
    let deadline = timer::deadline_us(timeout_us);
    loop {
        if done() {
            return true;
        }
        if timer::now() > deadline {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn speed_id(speed: Speed) -> u32 {
    match speed {
        Speed::Full => 1,
        Speed::Low => 2,
        Speed::High => 3,
        Speed::Super => 4,
    }
}

fn interval(speed: Speed, b_interval: u8) -> u32 {
    match speed {
        Speed::Low | Speed::Full => {
            let microframes = b_interval.max(1) as u32 * 8;
            (31 - microframes.leading_zeros()).clamp(3, 10)
        }
        Speed::High | Speed::Super => b_interval.clamp(1, 16) as u32 - 1,
    }
}

fn iso_interval(speed: Speed, b_interval: u8) -> u32 {
    match speed {
        Speed::Low | Speed::Full => b_interval.clamp(1, 16) as u32 + 2,
        Speed::High | Speed::Super => b_interval.clamp(1, 16) as u32 - 1,
    }
}

impl Xhci {
    pub fn new(base: usize, offset: u64) -> Result<Self, &'static str> {
        if crate::exception::probe_faults(base as u64, false) {
            return Err("xHCI registers do not answer");
        }
        let cap0 = dma::read32(base);
        let caplength = (cap0 & 0xFF) as usize;
        let version = cap0 >> 16;
        if !(0x20..=0x80).contains(&caplength) || !(0x0090..=0x0200).contains(&version) {
            return Err("no xHCI registers at the expected address");
        }
        let hcs1 = dma::read32(base + CAP_HCSPARAMS1);
        let hcs2 = dma::read32(base + CAP_HCSPARAMS2);
        let hcc1 = dma::read32(base + CAP_HCCPARAMS1);
        let op = base + caplength;
        let rt = base + (dma::read32(base + CAP_RTSOFF) & !0x1F) as usize;
        let db = base + (dma::read32(base + CAP_DBOFF) & !0x3) as usize;
        let ports = (hcs1 >> 24) as u8;
        let max_slots = ((hcs1 & 0xFF) as usize).min(MAX_DEVICES) as u8;
        let ctx = if hcc1 & (1 << 2) != 0 { 64 } else { 32 };
        let scratchpads = (((hcs2 >> 21) & 0x1F) << 5 | (hcs2 >> 27)) as usize;

        legacy_handoff(base, hcc1);
        let (usb2, usb3) = protocols(base, hcc1);

        if !wait(1_000_000, || dma::read32(op + OP_USBSTS) & STS_NOT_READY == 0) {
            return Err("controller not ready");
        }
        if dma::read32(op + OP_USBSTS) & STS_HALTED == 0 {
            dma::write32(op + OP_USBCMD, dma::read32(op + OP_USBCMD) & !CMD_RUN);
            if !wait(100_000, || dma::read32(op + OP_USBSTS) & STS_HALTED != 0) {
                return Err("controller did not halt");
            }
        }
        dma::write32(op + OP_USBCMD, CMD_RESET);
        timer::delay_ms(1);
        #[cfg(feature = "pi5")]
        if matches!(dma::read32(base + DWC3_GSNPSID) >> 16, 0x5533 | 0x3331 | 0x3332) {
            dma::write32(base + DWC3_GUSB3PIPECTL, dma::read32(base + DWC3_GUSB3PIPECTL) | PIPE_DISRXDETINP3);
            dma::write32(base + DWC3_GUCTL1, dma::read32(base + DWC3_GUCTL1) | GUCTL1_PARKMODE_OFF);
        }
        if !wait(1_000_000, || {
            dma::read32(op + OP_USBCMD) & CMD_RESET == 0 && dma::read32(op + OP_USBSTS) & STS_NOT_READY == 0
        }) {
            return Err("controller reset timed out");
        }

        let page = 4096 << (dma::read32(op + OP_PAGESIZE) & 0xFFFF).trailing_zeros().min(4);
        let nomem = "out of DMA memory";
        let dcbaa = dma::alloc(2048, 2048).ok_or(nomem)?;
        if scratchpads > 0 {
            let array = dma::alloc(scratchpads * 8, 64).ok_or(nomem)?;
            for i in 0..scratchpads {
                let buf = dma::alloc(page, page).ok_or(nomem)?;
                dma::write64(array + i * 8, buf as u64 + offset);
            }
            dma::write64(dcbaa, array as u64 + offset);
        }
        let commands = Ring::alloc(COMMAND_TRBS, offset).ok_or(nomem)?;
        let events = dma::alloc(EVENT_TRBS * TRB, EVENT_TRBS * TRB).ok_or(nomem)?;
        let erst = dma::alloc(64, 64).ok_or(nomem)?;
        dma::write64(erst, events as u64 + offset);
        dma::write32(erst + 8, EVENT_TRBS as u32);
        let input = dma::alloc(ctx * 33, 4096).ok_or(nomem)?;
        let control_buf = dma::alloc(CONTROL_BUF, CONTROL_BUF).ok_or(nomem)?;
        let mut slots = [Slot { id: 0, context: 0, ep0: Ring::EMPTY, entries: 1, hub: None }; MAX_DEVICES];
        for s in slots.iter_mut() {
            s.context = dma::alloc(ctx * 32, 2048).ok_or(nomem)?;
            s.ep0 = Ring::alloc(EP0_TRBS, offset).ok_or(nomem)?;
        }
        let mut pipes = [Pipe {
            used: false,
            kind: EpKind::Interrupt,
            slot: 0,
            dci: 0,
            ring: Ring::EMPTY,
            buf: 0,
            len: 0,
            ctx: [0; 3],
            td: [0; TD_TRBS],
            ends: [0; TD_TRBS],
            trbs: 0,
            state: PipeState::Idle,
        }; PIPES];
        for p in pipes.iter_mut() {
            p.ring = Ring::alloc(PIPE_TRBS, offset).ok_or(nomem)?;
            p.buf = dma::alloc(PIPE_BUF, PIPE_BUF).ok_or(nomem)?;
        }

        dma::publish();
        dma::write32(op + OP_CONFIG, max_slots as u32);
        dma::write64(op + OP_DCBAAP, dcbaa as u64 + offset);
        dma::write64(op + OP_CRCR, (commands.base as u64 + offset) | 1);
        let ir = rt + IR0;
        dma::write32(ir + IR_ERSTSZ, 1);
        dma::write64(ir + IR_ERDP, events as u64 + offset);
        dma::write64(ir + IR_ERSTBA, erst as u64 + offset);
        dma::write32(ir + IR_IMOD, 0);
        dma::write32(ir + IR_IMAN, 1);
        dma::write32(op + OP_USBCMD, CMD_RUN);
        if !wait(100_000, || dma::read32(op + OP_USBSTS) & STS_HALTED == 0) {
            return Err("controller did not start");
        }

        let mut hc = Self {
            op,
            rt,
            db,
            offset,
            ports,
            max_slots,
            ctx,
            dcbaa,
            commands,
            events,
            event_index: 0,
            event_cycle: true,
            input,
            control_buf,
            slots,
            pipes,
            port_event: false,
            usb3,
            warmed: 0,
            iso: None,
            iso_mem: None,
        };
        if hc.command(0, TRB_NOOP_COMMAND << 10).is_err() {
            dma::write32(op + OP_USBCMD, 0);
            return Err("no answer to a No-Op command: DMA does not reach memory");
        }
        for port in 1..=ports {
            let reg = hc.portsc(port);
            let sc = dma::read32(reg);
            if sc & PORT_PP == 0 {
                dma::write32(reg, (sc & PORT_KEEP) | PORT_PP);
            }
        }
        timer::delay_ms(20);
        let mut line = alloc::format!("usb: xHCI at {base:#x}: {ports} ports, USB 2 on {}, USB 3 on {}", port_list(usb2), port_list(usb3));
        let id = dma::read32(base + DWC3_GSNPSID);
        if matches!(id >> 16, 0x5533 | 0x3331 | 0x3332) {
            line += &alloc::format!(
                ", DWC3 {id:08x} GCTL {:08x} GUCTL1 {:08x} PHY2 {:08x} PIPE3 {:08x}",
                dma::read32(base + DWC3_GCTL),
                dma::read32(base + DWC3_GUCTL1),
                dma::read32(base + DWC3_GUSB2PHYCFG),
                dma::read32(base + DWC3_GUSB3PIPECTL)
            );
        }
        crate::println!("{line}");
        Ok(hc)
    }

    fn bus(&self, addr: usize) -> u64 {
        addr as u64 + self.offset
    }

    fn portsc(&self, port: u8) -> usize {
        self.op + OP_PORTSC + 0x10 * (port as usize - 1)
    }

    fn ring_doorbell(&self, slot: u8, target: u8) {
        dma::publish();
        dma::write32(self.db + 4 * slot as usize, target as u32);
    }

    fn next_event(&mut self) -> Option<Event> {
        let at = self.events + self.event_index * TRB;
        let control = dma::read32(at + 12);
        if (control & TRB_CYCLE != 0) != self.event_cycle {
            return None;
        }
        dma::publish();
        let event = Event { param: dma::read64(at), status: dma::read32(at + 8), control };
        self.event_index += 1;
        if self.event_index == EVENT_TRBS {
            self.event_index = 0;
            self.event_cycle = !self.event_cycle;
        }
        Some(event)
    }

    fn ack_events(&self) {
        let at = self.events + self.event_index * TRB;
        dma::write64(self.rt + IR0 + IR_ERDP, self.bus(at) | ERDP_BUSY);
    }

    fn dispatch(&mut self, event: Event) {
        match event.kind() {
            EVENT_TRANSFER => {
                let (slot, dci) = (event.slot(), event.endpoint());
                if let Some(iso) = self.iso.as_mut()
                    && self.pipes[iso.pipe].used
                    && self.pipes[iso.pipe].slot == slot
                    && self.pipes[iso.pipe].dci == dci
                {
                    iso.complete(&event);
                } else if let Some(p) = self.pipes.iter_mut().find(|p| p.used && p.slot == slot && p.dci == dci) {
                    if p.kind == EpKind::Interrupt {
                        p.state = PipeState::Done(event.code(), event.residual());
                    } else if p.state == PipeState::Pending {
                        p.finish(&event);
                    }
                }
            }
            EVENT_PORT => self.port_event = true,
            _ => {}
        }
    }

    fn wait_event(&mut self, timeout_us: u64, mut wanted: impl FnMut(&Event) -> bool) -> Option<Event> {
        let deadline = timer::deadline_us(timeout_us);
        loop {
            let mut consumed = false;
            while let Some(event) = self.next_event() {
                consumed = true;
                if wanted(&event) {
                    self.ack_events();
                    return Some(event);
                }
                self.dispatch(event);
            }
            if consumed {
                self.ack_events();
            }
            if timer::now() > deadline {
                return None;
            }
            core::hint::spin_loop();
        }
    }

    fn command(&mut self, param: u64, control: u32) -> Result<Event, Error> {
        let trb = self.commands.push(param, 0, control);
        let target = self.bus(trb);
        self.ring_doorbell(0, 0);
        let event = self
            .wait_event(COMMAND_TIMEOUT_US, |e| e.kind() == EVENT_COMMAND && e.param == target)
            .ok_or(Error::Timeout)?;
        match event.code() {
            CODE_SUCCESS => Ok(event),
            code => Err(Error::Transfer(code)),
        }
    }

    fn recover(&mut self, slot: u8, dci: u8, ring: Ring) {
        let ep = (slot as u32) << 24 | (dci as u32) << 16;
        let _ = self.command(0, TRB_RESET_ENDPOINT << 10 | ep);
        let _ = self.command(0, TRB_STOP_ENDPOINT << 10 | ep);
        let _ = self.command(ring.dequeue(self.offset), TRB_SET_DEQUEUE << 10 | ep);
    }

    fn write_slot_context(&self, at: usize, dev: &DeviceInfo, entries: u8, hub: Option<HubParams>) {
        let mut d0 = (dev.route & 0xF_FFFF) | speed_id(dev.speed) << 20 | (entries as u32) << 27;
        let mut d1 = (dev.root_port as u32) << 16;
        let mut d2 = 0;
        if let Some(tt) = dev.tt {
            d2 |= tt.hub as u32 | (tt.port as u32) << 8;
        }
        if let Some(h) = hub {
            d0 |= 1 << 26;
            d1 |= (h.ports as u32) << 24;
            if dev.speed == Speed::High {
                d2 |= (h.think_time as u32) << 16;
            }
        }
        dma::write32(at, d0);
        dma::write32(at + 4, d1);
        dma::write32(at + 8, d2);
        dma::write32(at + 12, 0);
    }

    fn write_ep0_context(&self, at: usize, mps: u16, ring: &Ring) {
        dma::write32(at, 0);
        dma::write32(at + 4, 3 << 1 | EP_CONTROL << 3 | (mps as u32) << 16);
        dma::write64(at + 8, ring.dequeue(self.offset));
        dma::write32(at + 16, 8);
    }

    fn slot_of(&self, dev: &DeviceInfo) -> Result<Slot, Error> {
        let s = self.slots[dev.index as usize];
        if s.id == 0 || s.id != dev.address { Err(Error::Gone) } else { Ok(s) }
    }
}

fn protocols(base: usize, hcc1: u32) -> (u32, u32) {
    let (mut usb2, mut usb3) = (0u32, 0u32);
    let mut offset = ((hcc1 >> 16) as usize) << 2;
    let mut guard = 0;
    while offset != 0 && guard < 64 {
        let at = base + offset;
        let cap = dma::read32(at);
        if cap & 0xFF == 2 {
            let ports = dma::read32(at + 8);
            let (first, count) = (ports & 0xFF, (ports >> 8) & 0xFF);
            let mask = (first..first + count).filter(|&p| (1..32).contains(&p)).fold(0u32, |m, p| m | 1 << p);
            match cap >> 24 {
                3 => usb3 |= mask,
                2 => usb2 |= mask,
                _ => {}
            }
        }
        let next = ((cap >> 8) & 0xFF) as usize;
        if next == 0 {
            break;
        }
        offset += next << 2;
        guard += 1;
    }
    (usb2, usb3)
}

fn port_list(mask: u32) -> alloc::string::String {
    let ports: alloc::vec::Vec<alloc::string::String> = (1..32).filter(|p| mask & 1 << p != 0).map(|p: u32| alloc::format!("{p}")).collect();
    if ports.is_empty() { alloc::string::String::from("none") } else { ports.join(",") }
}

fn legacy_handoff(base: usize, hcc1: u32) {
    let mut offset = ((hcc1 >> 16) as usize) << 2;
    let mut guard = 0;
    while offset != 0 && guard < 64 {
        let at = base + offset;
        let cap = dma::read32(at);
        if cap & 0xFF == 1 {
            if cap & (1 << 16) != 0 {
                dma::write32(at, cap | 1 << 24);
                wait(1_000_000, || dma::read32(at) & (1 << 16) == 0);
            }
            dma::write32(at + 4, dma::read32(at + 4) & 0x000E_1FEE);
            return;
        }
        let next = ((cap >> 8) & 0xFF) as usize;
        if next == 0 {
            return;
        }
        offset += next << 2;
        guard += 1;
    }
}

impl Host for Xhci {
    fn root_ports(&self) -> u8 {
        self.ports
    }

    fn root_port(&mut self, port: u8) -> RootPort {
        let reg = self.portsc(port);
        let sc = dma::read32(reg);
        if sc & PORT_CHANGES != 0 {
            dma::write32(reg, (sc & PORT_KEEP) | (sc & PORT_CHANGES));
        }
        let bit = 1u32 << port.min(31);
        let pls = (sc >> 5) & 0xF;
        if self.usb3 & bit != 0 && sc & PORT_CCS == 0 && sc & PORT_PR == 0 && matches!(pls, PLS_INACTIVE | PLS_COMPLIANCE) {
            if self.warmed & bit == 0 {
                self.warmed |= bit;
                crate::println!("usb: port {port}: SuperSpeed link {}, warm reset", LINK_STATES[pls as usize]);
                dma::write32(reg, (sc & PORT_KEEP) | PORT_WPR);
            }
        } else if sc & PORT_CCS != 0 {
            self.warmed &= !bit;
        }
        RootPort { connected: sc & PORT_CCS != 0, changed: sc & PORT_CSC != 0 }
    }

    fn port_info(&self, port: u8) -> Option<(u8, u32)> {
        let sc = dma::read32(self.portsc(port));
        Some((if self.usb3 & 1 << port.min(31) != 0 { 3 } else { 2 }, sc))
    }

    fn reset_root_port(&mut self, port: u8) -> Result<Speed, Error> {
        let reg = self.portsc(port);
        let sc = dma::read32(reg);
        if sc & PORT_CCS == 0 {
            return Err(Error::Gone);
        }
        let usb3 = self.usb3 & 1 << port.min(31) != 0;
        if !(usb3 && sc & PORT_PED != 0) {
            let (go, done) = if usb3 { (PORT_WPR, PORT_PRC | PORT_WRC) } else { (PORT_PR, PORT_PRC) };
            dma::write32(reg, (sc & PORT_KEEP) | go);
            if !wait(500_000, || dma::read32(reg) & done != 0) {
                crate::println!("usb: port {port}: reset did not finish (portsc {:08x})", dma::read32(reg));
                return Err(Error::Timeout);
            }
            dma::write32(reg, (dma::read32(reg) & PORT_KEEP) | done);
        }
        timer::delay_ms(10);
        let sc = dma::read32(reg);
        if sc & PORT_PED == 0 {
            crate::println!("usb: port {port}: not enabled after reset (portsc {sc:08x}, link {})", LINK_STATES[((sc >> 5) & 0xF) as usize]);
            return Err(Error::Protocol);
        }
        match (sc >> 10) & 0xF {
            1 => Ok(Speed::Full),
            2 => Ok(Speed::Low),
            3 => Ok(Speed::High),
            4 | 5 => Ok(Speed::Super),
            _ => Err(Error::Protocol),
        }
    }

    fn address(&mut self, dev: &mut DeviceInfo) -> Result<(), Error> {
        let event = self.command(0, TRB_ENABLE_SLOT << 10)?;
        let id = event.slot();
        if id == 0 || id > self.max_slots {
            return Err(Error::NoResources);
        }
        dev.address = id;
        let index = dev.index as usize;
        let mut slot = self.slots[index];
        slot.id = id;
        slot.entries = 1;
        slot.hub = None;
        dma::zero(slot.context, self.ctx * 32);
        slot.ep0.reset(self.offset);
        self.slots[index] = slot;
        dma::write64(self.dcbaa + 8 * id as usize, self.bus(slot.context));

        dma::zero(self.input, self.ctx * 33);
        dma::write32(self.input + 4, 0b11);
        self.write_slot_context(self.input + self.ctx, dev, 1, None);
        self.write_ep0_context(self.input + 2 * self.ctx, dev.mps0, &slot.ep0);
        self.command(self.bus(self.input), TRB_ADDRESS_DEVICE << 10 | (id as u32) << 24)?;
        timer::delay_ms(2);

        let mut head = [0u8; 8];
        if self.control(dev, Setup::get_descriptor(super::DESC_DEVICE, 0, 8), Data::In(&mut head))? < 8 {
            return Err(Error::Protocol);
        }
        let mps = if dev.speed == Speed::Super { 1u16 << head[7].min(9) } else { head[7] as u16 };
        if !matches!(mps, 8 | 16 | 32 | 64 | 512) {
            return Err(Error::Protocol);
        }
        if mps != dev.mps0 {
            dev.mps0 = mps;
            let slot = self.slots[index];
            dma::zero(self.input, self.ctx * 33);
            dma::write32(self.input + 4, 0b10);
            self.write_ep0_context(self.input + 2 * self.ctx, mps, &slot.ep0);
            self.command(self.bus(self.input), TRB_EVALUATE_CONTEXT << 10 | (id as u32) << 24)?;
        }
        Ok(())
    }

    fn control(&mut self, dev: &DeviceInfo, setup: Setup, mut data: Data) -> Result<usize, Error> {
        let index = dev.index as usize;
        let slot = self.slot_of(dev)?;
        let len = data.len();
        if len > CONTROL_BUF {
            return Err(Error::NoResources);
        }
        if let Data::Out(bytes) = &data {
            dma::copy_in(self.control_buf, bytes);
        }
        let is_in = data.is_in();
        let transfer_type = if len == 0 {
            0
        } else if is_in {
            3
        } else {
            2
        };
        let mut ring = slot.ep0;
        ring.push(u64::from_le_bytes(setup.bytes()), 8, TRB_SETUP << 10 | TRB_IDT | transfer_type << 16);
        let data_trb = (len > 0).then(|| {
            let dir = if is_in { TRB_IN } else { 0 };
            ring.push(self.bus(self.control_buf), len as u32, TRB_DATA << 10 | dir | TRB_ISP | TRB_IOC)
        });
        let status_dir = if len == 0 || !is_in { TRB_IN } else { 0 };
        let status_trb = ring.push(0, 0, TRB_STATUS << 10 | status_dir | TRB_IOC);
        self.slots[index].ep0 = ring;
        let (data_bus, status_bus) = (data_trb.map(|t| self.bus(t)), self.bus(status_trb));
        self.ring_doorbell(slot.id, 1);

        let mut actual = len;
        loop {
            let event = self.wait_event(CONTROL_TIMEOUT_US, |e| {
                e.kind() == EVENT_TRANSFER && e.slot() == slot.id && e.endpoint() == 1
            });
            let Some(event) = event else {
                self.recover(slot.id, 1, ring);
                return Err(Error::Timeout);
            };
            match event.code() {
                CODE_SUCCESS | CODE_SHORT => {}
                CODE_STALL => {
                    self.recover(slot.id, 1, ring);
                    return Err(Error::Stall);
                }
                code => {
                    self.recover(slot.id, 1, ring);
                    return Err(Error::Transfer(code));
                }
            }
            if Some(event.param) == data_bus {
                actual = len.saturating_sub(event.residual());
            } else if event.param == status_bus {
                break;
            }
        }
        if let Data::In(buf) = &mut data {
            dma::copy_out(self.control_buf, &mut buf[..actual]);
        }
        Ok(actual)
    }

    fn configure(&mut self, dev: &DeviceInfo, endpoints: &[Endpoint]) -> Result<[u8; MAX_ENDPOINTS], Error> {
        let index = dev.index as usize;
        let mut slot = self.slot_of(dev)?;
        let mut pipes = [super::NONE; MAX_ENDPOINTS];
        dma::zero(self.input, self.ctx * 33);
        let mut add = 1u32;
        for (i, ep) in endpoints.iter().enumerate().take(MAX_ENDPOINTS) {
            let Some(p) = self.pipes.iter().position(|p| !p.used) else {
                self.free_pipes(slot.id);
                return Err(Error::NoResources);
            };
            let (ep_type, dci) = match ep.kind {
                EpKind::Interrupt => (EP_INTERRUPT_IN, ep.number * 2 + 1),
                EpKind::BulkIn => (EP_BULK_IN, ep.number * 2 + 1),
                EpKind::BulkOut => (EP_BULK_OUT, ep.number * 2),
                EpKind::IsochOut => (EP_ISOCH_OUT, ep.number * 2),
            };
            let mps = ep.mps.clamp(1, PIPE_BUF as u16) as u32;
            let ctx = match ep.kind {
                EpKind::Interrupt => [interval(dev.speed, ep.interval) << 16, 3 << 1 | ep_type << 3 | mps << 16, mps | mps << 16],
                EpKind::IsochOut => [iso_interval(dev.speed, ep.interval) << 16, ep_type << 3 | mps << 16, mps | mps << 16],
                _ => [0, 3 << 1 | ep_type << 3 | (ep.burst as u32) << 8 | mps << 16, BULK_AVG_TRB],
            };
            let mut ring = self.pipes[p].ring;
            ring.reset(self.offset);
            if ep.kind == EpKind::IsochOut {
                if self.iso_mem.is_none() {
                    let (Some(r), Some(b)) = (Ring::alloc(ISO_TRBS, self.offset), dma::alloc(ISO_BUF, 4096)) else {
                        self.free_pipes(slot.id);
                        return Err(Error::NoResources);
                    };
                    self.iso_mem = Some((r, b));
                }
                let Some((mut r, b)) = self.iso_mem else { return Err(Error::NoResources) };
                r.reset(self.offset);
                self.iso = Some(Iso { pipe: p, ring: r, buf: b, head: 0, flight: VecDeque::new(), underruns: 0, missed: 0, errors: 0 });
                self.write_ep_context(dci, ctx, &r);
            }
            self.pipes[p] = Pipe {
                used: true,
                kind: ep.kind,
                slot: slot.id,
                dci,
                ring,
                buf: self.pipes[p].buf,
                len: mps as usize,
                ctx,
                td: [0; TD_TRBS],
                ends: [0; TD_TRBS],
                trbs: 0,
                state: PipeState::Idle,
            };
            pipes[i] = p as u8;
            add |= 1 << dci;
            slot.entries = slot.entries.max(dci);
            if ep.kind != EpKind::IsochOut {
                self.write_ep_context(dci, ctx, &ring);
            }
        }
        dma::write32(self.input + 4, add);
        self.write_slot_context(self.input + self.ctx, dev, slot.entries, slot.hub);
        if let Err(e) = self.command(self.bus(self.input), TRB_CONFIGURE_ENDPOINT << 10 | (slot.id as u32) << 24) {
            self.free_pipes(slot.id);
            return Err(e);
        }
        self.slots[index] = slot;
        Ok(pipes)
    }

    fn set_hub(&mut self, dev: &DeviceInfo, hub: HubParams) -> Result<(), Error> {
        let index = dev.index as usize;
        let slot = self.slot_of(dev)?;
        dma::zero(self.input, self.ctx * 33);
        dma::write32(self.input + 4, 1);
        self.write_slot_context(self.input + self.ctx, dev, slot.entries, Some(hub));
        self.command(self.bus(self.input), TRB_CONFIGURE_ENDPOINT << 10 | (slot.id as u32) << 24)?;
        self.slots[index].hub = Some(hub);
        Ok(())
    }

    fn poll_pipe(&mut self, pipe: u8, buf: &mut [u8], _now: u64) -> Poll {
        let Some(&p) = self.pipes.get(pipe as usize) else { return Poll::Failed(Error::Gone) };
        if !p.used || p.kind != EpKind::Interrupt {
            return Poll::Failed(Error::Gone);
        }
        match p.state {
            PipeState::Pending => Poll::Pending,
            PipeState::Idle => {
                self.queue(pipe as usize);
                Poll::Pending
            }
            PipeState::Done(code, residual) => {
                if code == CODE_SUCCESS || code == CODE_SHORT {
                    let n = p.len.saturating_sub(residual).min(buf.len());
                    dma::copy_out(p.buf, &mut buf[..n]);
                    self.queue(pipe as usize);
                    Poll::Data(n)
                } else {
                    self.recover(p.slot, p.dci, p.ring);
                    self.pipes[pipe as usize].state = PipeState::Idle;
                    Poll::Failed(if code == CODE_STALL { Error::Stall } else { Error::Transfer(code) })
                }
            }
        }
    }

    fn bulk_start(&mut self, pipe: u8, addr: usize, len: usize) -> Result<(), Error> {
        let i = pipe as usize;
        let Some(mut p) = self.pipes.get(i).copied().filter(|p| p.used && matches!(p.kind, EpKind::BulkIn | EpKind::BulkOut)) else {
            return Err(Error::Gone);
        };
        let mut parts = [(0usize, 0usize); TD_TRBS];
        let (mut n, mut at) = (0, 0);
        loop {
            let a = addr + at;
            let take = (len - at).min(TRB_SPAN - (a & (TRB_SPAN - 1)));
            if n == TD_TRBS {
                return Err(Error::NoResources);
            }
            parts[n] = (a, take);
            n += 1;
            at += take;
            if at >= len {
                break;
            }
        }
        let mps = p.len.max(1);
        let mut end = 0;
        for (k, &(a, take)) in parts[..n].iter().enumerate() {
            end += take;
            let last = k + 1 == n;
            let td_size = if last { 0 } else { (len - end).div_ceil(mps).min(31) as u32 };
            let control = TRB_NORMAL << 10 | TRB_ISP | if last { TRB_IOC } else { TRB_CHAIN };
            let trb = p.ring.push(self.bus(a), take as u32 | td_size << 17, control);
            p.td[k] = self.bus(trb);
            p.ends[k] = end as u32;
        }
        p.trbs = n as u8;
        p.state = PipeState::Pending;
        self.pipes[i] = p;
        self.ring_doorbell(p.slot, p.dci);
        Ok(())
    }

    fn bulk_poll(&mut self, pipe: u8) -> Poll {
        self.drain();
        let i = pipe as usize;
        let Some(p) = self.pipes.get(i).copied().filter(|p| p.used) else { return Poll::Failed(Error::Gone) };
        match p.state {
            PipeState::Pending => Poll::Pending,
            PipeState::Idle => Poll::Failed(Error::Protocol),
            PipeState::Done(code, actual) => {
                self.pipes[i].state = PipeState::Idle;
                match code {
                    CODE_SUCCESS | CODE_SHORT => Poll::Data(actual),
                    CODE_STALL => Poll::Failed(Error::Stall),
                    code => Poll::Failed(Error::Transfer(code)),
                }
            }
        }
    }

    fn bulk_cancel(&mut self, pipe: u8) {
        let i = pipe as usize;
        let Some(p) = self.pipes.get(i).copied().filter(|p| p.used && matches!(p.kind, EpKind::BulkIn | EpKind::BulkOut)) else { return };
        if p.state == PipeState::Pending {
            self.pipes[i].state = PipeState::Idle;
            self.recover(p.slot, p.dci, p.ring);
        }
        self.pipes[i].state = PipeState::Idle;
    }

    fn bulk_reset(&mut self, pipe: u8) {
        let i = pipe as usize;
        let Some(p) = self.pipes.get(i).copied().filter(|p| p.used && matches!(p.kind, EpKind::BulkIn | EpKind::BulkOut)) else { return };
        self.pipes[i].state = PipeState::Idle;
        let ep = (p.slot as u32) << 24 | (p.dci as u32) << 16;
        let _ = self.command(0, TRB_RESET_ENDPOINT << 10 | ep);
        let _ = self.command(0, TRB_STOP_ENDPOINT << 10 | ep);
        let mut ring = p.ring;
        ring.reset(self.offset);
        self.pipes[i].ring = ring;
        let Some(index) = self.slots.iter().position(|s| s.id == p.slot) else { return };
        let context = self.slots[index].context;
        dma::zero(self.input, self.ctx * 33);
        dma::write32(self.input, 1 << p.dci);
        dma::write32(self.input + 4, 1 | 1 << p.dci);
        for k in 0..4 {
            dma::write32(self.input + self.ctx + 4 * k, dma::read32(context + 4 * k));
        }
        self.write_ep_context(p.dci, p.ctx, &ring);
        if self.command(self.bus(self.input), TRB_CONFIGURE_ENDPOINT << 10 | (p.slot as u32) << 24).is_err() {
            let _ = self.command(ring.dequeue(self.offset), TRB_SET_DEQUEUE << 10 | ep);
        }
    }

    fn port_present(&self, port: u8) -> bool {
        let sc = dma::read32(self.portsc(port));
        sc & (PORT_CCS | PORT_PED) == PORT_CCS | PORT_PED && sc & PORT_CSC == 0
    }

    fn release(&mut self, dev: &DeviceInfo) {
        let index = dev.index as usize;
        let slot = self.slots[index];
        if slot.id == 0 || slot.id != dev.address {
            return;
        }
        self.free_pipes(slot.id);
        let _ = self.command(0, TRB_DISABLE_SLOT << 10 | (slot.id as u32) << 24);
        dma::write64(self.dcbaa + 8 * slot.id as usize, 0);
        self.slots[index].id = 0;
    }

    fn service(&mut self) -> bool {
        self.drain();
        core::mem::take(&mut self.port_event)
    }

    fn next_wake(&self, now: u64) -> Option<u64> {
        self.pipes
            .iter()
            .any(|p| p.used && p.kind == EpKind::Interrupt)
            .then(|| now + timer::us_to_ticks(POLL_INTERVAL_US))
    }

    fn iso_space(&mut self, pipe: u8) -> Option<(usize, usize)> {
        self.drain();
        let mps = self.pipes.get(pipe as usize).filter(|p| p.used && p.kind == EpKind::IsochOut)?.len;
        let iso = self.iso.as_ref().filter(|i| i.pipe == pipe as usize)?;
        Some((iso.room(mps), iso.flight.len()))
    }

    fn iso_send(&mut self, pipe: u8, data: &[u8]) -> Result<(), Error> {
        let p = self.pipes.get(pipe as usize).copied().filter(|p| p.used && p.kind == EpKind::IsochOut).ok_or(Error::Gone)?;
        let offset = self.offset;
        let iso = self.iso.as_mut().filter(|i| i.pipe == pipe as usize).ok_or(Error::Gone)?;
        if data.len() > p.len || iso.room(p.len) == 0 {
            return Err(Error::NoResources);
        }
        let at = iso.place(data.len());
        dma::copy_in(iso.buf + at, data);
        let trb = iso.ring.push(iso.buf as u64 + at as u64 + offset, data.len() as u32, TRB_ISOCH << 10 | TRB_SIA | TRB_IOC);
        iso.flight.push_back((trb as u64 + offset, at, data.len()));
        self.ring_doorbell(p.slot, p.dci);
        Ok(())
    }

    fn iso_stop(&mut self, pipe: u8) {
        let Some(p) = self.pipes.get(pipe as usize).copied().filter(|p| p.used && p.kind == EpKind::IsochOut) else { return };
        let ep = (p.slot as u32) << 24 | (p.dci as u32) << 16;
        let _ = self.command(0, TRB_STOP_ENDPOINT << 10 | ep);
        let offset = self.offset;
        let Some(iso) = self.iso.as_mut().filter(|i| i.pipe == pipe as usize) else { return };
        iso.ring.reset(offset);
        iso.flight.clear();
        iso.head = 0;
        let dequeue = iso.ring.dequeue(offset);
        let _ = self.command(dequeue, TRB_SET_DEQUEUE << 10 | ep);
    }

    fn iso_report(&self, pipe: u8) -> Option<(u32, u32, u32)> {
        self.iso.as_ref().filter(|i| i.pipe == pipe as usize).map(|i| (i.underruns, i.missed, i.errors))
    }
}

impl Xhci {
    fn drain(&mut self) {
        let mut consumed = false;
        while let Some(event) = self.next_event() {
            consumed = true;
            self.dispatch(event);
        }
        if consumed {
            self.ack_events();
        }
    }

    fn write_ep_context(&self, dci: u8, ctx: [u32; 3], ring: &Ring) {
        let at = self.input + (dci as usize + 1) * self.ctx;
        dma::write32(at, ctx[0]);
        dma::write32(at + 4, ctx[1]);
        dma::write64(at + 8, ring.dequeue(self.offset));
        dma::write32(at + 16, ctx[2]);
    }

    fn queue(&mut self, pipe: usize) {
        let mut p = self.pipes[pipe];
        p.ring.push(self.bus(p.buf), p.len as u32, TRB_NORMAL << 10 | TRB_ISP | TRB_IOC);
        p.state = PipeState::Pending;
        self.pipes[pipe] = p;
        self.ring_doorbell(p.slot, p.dci);
    }

    fn free_pipes(&mut self, slot: u8) {
        if self.iso.as_ref().is_some_and(|i| self.pipes[i.pipe].used && self.pipes[i.pipe].slot == slot) {
            self.iso = None;
        }
        for p in self.pipes.iter_mut().filter(|p| p.used && p.slot == slot) {
            p.used = false;
            p.state = PipeState::Idle;
        }
    }
}
