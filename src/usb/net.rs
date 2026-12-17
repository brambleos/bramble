use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::lan::{self, frames};
use super::{Bus, Data, Error, Host, NicEps, Poll, Setup};
use crate::net::{Mac, mii};
use crate::sync::SpinLock;
use crate::{dma, net, println, timer};

const ECM_BUF: usize = 2048;
pub(super) const RX_BURST: usize = 16 * 1024;
const RX_BUF: usize = RX_BURST + 4096;
const TX_BUF: usize = 8 * 1024;
const FRAME_MAX: usize = 1514;
const QUEUE_MAX: usize = 64;
const LINK_POLL_US: u64 = 1_000_000;

static RX: SpinLock<VecDeque<Vec<u8>>> = SpinLock::new(VecDeque::new());
static TX: SpinLock<VecDeque<Vec<u8>>> = SpinLock::new(VecDeque::new());
static UP: AtomicBool = AtomicBool::new(false);
static REGISTERED: AtomicBool = AtomicBool::new(false);
static BOARD_MAC_USED: AtomicBool = AtomicBool::new(false);
static MAC: SpinLock<Mac> = SpinLock::new([0; 6]);
static NAME: SpinLock<&'static str> = SpinLock::new("eth0");
static SPEED: SpinLock<Option<mii::Link>> = SpinLock::new(None);
static BUFFERS: AtomicUsize = AtomicUsize::new(0);

fn buffers() -> Option<(usize, usize)> {
    let mut at = BUFFERS.load(Ordering::Relaxed);
    if at == 0 {
        at = super::dma_buffer(RX_BUF + TX_BUF, 64)?;
        BUFFERS.store(at, Ordering::Relaxed);
    }
    Some((at, at + RX_BUF))
}

#[derive(Clone, Copy)]
pub(super) struct Nic {
    chip: Option<frames::Chip>,
    pipe_in: u8,
    pipe_out: u8,
    mps_out: usize,
    rx: usize,
    tx: usize,
    rx_len: usize,
    rx_busy: bool,
    tx_busy: bool,
    next_check: u64,
    link: Option<mii::Link>,
}

struct UsbNet;

impl net::Device for UsbNet {
    fn name(&self) -> &str {
        *NAME.lock()
    }

    fn mac(&self) -> [u8; 6] {
        *MAC.lock()
    }

    fn link_up(&self) -> bool {
        UP.load(Ordering::Relaxed)
    }

    fn speed(&self) -> Option<mii::Link> {
        *SPEED.lock()
    }

    fn transmit(&mut self, frame: &[u8]) -> bool {
        if !UP.load(Ordering::Relaxed) || frame.len() > FRAME_MAX {
            return false;
        }
        let mut q = TX.lock();
        if q.len() >= QUEUE_MAX {
            return false;
        }
        q.push_back(frame.to_vec());
        true
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        RX.lock().pop_front()
    }

    fn poll(&mut self, _now: u64) {}
}

fn hex(c: u16) -> Option<u8> {
    match c {
        0x30..=0x39 => Some((c - 0x30) as u8),
        0x41..=0x46 => Some((c - 0x41 + 10) as u8),
        0x61..=0x66 => Some((c - 0x61 + 10) as u8),
        _ => None,
    }
}

pub(super) fn down() {
    UP.store(false, Ordering::Relaxed);
    *SPEED.lock() = None;
    RX.lock().clear();
    TX.lock().clear();
}

fn deliver(frame: &[u8]) {
    let mut q = RX.lock();
    if q.len() < QUEUE_MAX {
        q.push_back(frame.to_vec());
    }
}

impl<H: Host> Bus<H> {
    fn mac_string(&mut self, index: usize, string: u8) -> Option<[u8; 6]> {
        if string == 0 {
            return None;
        }
        let mut buf = [0u8; 64];
        let setup = Setup { request_type: 0x80, request: 6, value: 0x0300 | string as u16, index: 0x0409, length: buf.len() as u16 };
        let n = self.control(index, setup, Data::In(&mut buf)).ok()?;
        let digits: Vec<u8> = buf[2..n.min(buf.len())].as_chunks::<2>().0.iter().filter_map(|c| hex(u16::from_le_bytes(*c))).collect();
        if digits.len() != 12 {
            return None;
        }
        let mut mac = [0u8; 6];
        for (i, m) in mac.iter_mut().enumerate() {
            *m = digits[i * 2] << 4 | digits[i * 2 + 1];
        }
        Some(mac)
    }

    pub(super) fn setup_nic(&mut self, index: usize, eps: NicEps, pipe_in: u8, pipe_out: u8) -> Result<(), Error> {
        let (Some(ins), Some(out)) = (eps.ins, eps.out) else { return Err(Error::Protocol) };
        let Some((rx, tx)) = buffers() else {
            println!("usb: no DMA memory left for the network adapter");
            return Err(Error::Protocol);
        };
        let (mac, kind, how) = match eps.chip {
            None => {
                if eps.alt != 0 {
                    self.control(index, Setup { request_type: 0x01, request: 11, value: eps.alt as u16, index: eps.data as u16, length: 0 }, Data::None)?;
                }
                let _ = self.control(index, Setup { request_type: 0x21, request: 0x43, value: 0x000E, index: eps.comm as u16, length: 0 }, Data::None);
                (self.mac_string(index, eps.mac).unwrap_or([0x02, 0x42, 0x72, 0x61, 0x6d, 0x01]), "CDC Ethernet", "")
            }
            Some(chip) => {
                let board = cfg!(feature = "pi3") && !BOARD_MAC_USED.load(Ordering::Relaxed);
                let s = self.lan_start(index, chip, [ins.number | 0x80, out.number], board)?;
                if s.how == "from the firmware" {
                    BOARD_MAC_USED.store(true, Ordering::Relaxed);
                }
                println!("usb: {} chip id {:04x} revision {:04x}", lan::name(chip), s.id >> 16, s.id & 0xFFFF);
                (s.mac, lan::name(chip), s.how)
            }
        };
        *MAC.lock() = mac;
        let rx_len = if eps.chip.is_some() { RX_BUF } else { ECM_BUF };
        self.devices[index].nic = Some(Nic {
            chip: eps.chip,
            pipe_in,
            pipe_out,
            mps_out: out.mps.max(8) as usize,
            rx,
            tx,
            rx_len,
            rx_busy: false,
            tx_busy: false,
            next_check: 0,
            link: None,
        });
        down();
        UP.store(eps.chip.is_none(), Ordering::Relaxed);
        if !REGISTERED.load(Ordering::Relaxed) {
            *NAME.lock() = net::free_name();
            REGISTERED.store(true, Ordering::Relaxed);
            net::register(Box::new(UsbNet));
        }
        println!(
            "usb: network adapter {} ({kind}), {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}{}{how}",
            *NAME.lock(),
            mac[0],
            mac[1],
            mac[2],
            mac[3],
            mac[4],
            mac[5],
            if how.is_empty() { "" } else { " " }
        );
        Ok(())
    }

    fn nic_received(&mut self, n: &Nic, len: usize) {
        let len = len.min(n.rx_len);
        dma::publish();
        let data = unsafe { core::slice::from_raw_parts(n.rx as *const u8, len) };
        match n.chip {
            None if len >= 14 => deliver(data),
            None => {}
            Some(chip) => {
                frames::unpack(chip, data, deliver);
            }
        }
    }

    fn nic_fill(&mut self, n: &Nic) -> usize {
        let mut q = TX.lock();
        match n.chip {
            None => {
                let Some(frame) = q.pop_front() else { return 0 };
                let mut len = frame.len().min(ECM_BUF - 1);
                unsafe { core::ptr::copy_nonoverlapping(frame.as_ptr(), n.tx as *mut u8, len) };
                if len.is_multiple_of(n.mps_out) {
                    unsafe { *(n.tx as *mut u8).add(len) = 0 };
                    len += 1;
                }
                len
            }
            Some(chip) => {
                let out = unsafe { core::slice::from_raw_parts_mut(n.tx as *mut u8, TX_BUF) };
                let mut at = 0;
                while let Some(frame) = q.front() {
                    match frames::pack(chip, out, at, frame) {
                        Some(next) => at = next,
                        None if at == 0 => {}
                        None => break,
                    }
                    q.pop_front();
                }
                at
            }
        }
    }

    fn nic_link(&mut self, index: usize, n: &mut Nic) {
        let Some(chip) = n.chip else { return };
        let now = timer::now();
        if now < n.next_check {
            return;
        }
        n.next_check = now + timer::us_to_ticks(LINK_POLL_US);
        let Ok(link) = self.lan_link(index, chip, n.link) else { return };
        let name = *NAME.lock();
        match (n.link, link) {
            (None, Some(l)) => println!("{name}: link up, {} Mb/s, {} duplex", l.mbps, if l.full { "full" } else { "half" }),
            (Some(_), None) => {
                println!("{name}: link down");
                TX.lock().clear();
            }
            _ => {}
        }
        n.link = link;
        *SPEED.lock() = link;
        UP.store(link.is_some(), Ordering::Relaxed);
    }

    pub(super) fn poll_nic(&mut self, index: usize) {
        let Some(mut n) = self.devices[index].nic else { return };
        if n.rx_busy {
            match self.host.bulk_poll(n.pipe_in) {
                Poll::Data(len) => {
                    n.rx_busy = false;
                    self.nic_received(&n, len);
                }
                Poll::Failed(_) => {
                    self.host.bulk_reset(n.pipe_in);
                    n.rx_busy = false;
                }
                Poll::Pending => {}
            }
        }
        if !n.rx_busy && self.host.bulk_start(n.pipe_in, n.rx, n.rx_len).is_ok() {
            n.rx_busy = true;
        }
        if n.tx_busy {
            match self.host.bulk_poll(n.pipe_out) {
                Poll::Data(_) => n.tx_busy = false,
                Poll::Failed(_) => {
                    self.host.bulk_reset(n.pipe_out);
                    n.tx_busy = false;
                }
                Poll::Pending => {}
            }
        }
        if !n.tx_busy {
            let len = self.nic_fill(&n);
            if len > 0 {
                dma::publish();
                if self.host.bulk_start(n.pipe_out, n.tx, len).is_ok() {
                    n.tx_busy = true;
                }
            }
        }
        self.nic_link(index, &mut n);
        self.devices[index].nic = Some(n);
    }
}
