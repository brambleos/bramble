use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use super::wire::{be16, be32, seg_checksum};
use super::{Error, Ip6};
use crate::timer;

const SLOTS: usize = 16;
const MSS: usize = 1460;
const MSS6: usize = 1440;
const RECV_CAP: usize = 65535;
const SEND_CAP: usize = 64 << 10;
const RTO_MIN_US: u64 = 200_000;
const RTO_INIT_US: u64 = 1_000_000;
const RTO_MAX_US: u64 = 30_000_000;
const SYN_TRIES: u8 = 6;
const DATA_TRIES: u8 = 10;
const LINGER_US: u64 = 2_000_000;
const FIN_WAIT_US: u64 = 30_000_000;
const CWND_MAX: usize = 1 << 20;

const FIN: u8 = 1;
const SYN: u8 = 2;
const RST: u8 = 4;
const PSH: u8 = 8;
const ACK: u8 = 16;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    SynSent,
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
    Closed,
}

pub struct Info {
    pub state: State,
    pub tries: u8,
    pub rto_us: u64,
    pub mss: usize,
    pub unacked: usize,
    pub retrans: u32,
    pub srtt_us: u64,
    pub rttvar_us: u64,
    pub ssthresh: usize,
    pub cwnd: usize,
    pub snd_wnd: usize,
    pub rcv_wnd: usize,
}

#[derive(Clone, Copy)]
pub struct Handle {
    idx: usize,
    generation: u32,
}

pub enum Recv {
    Data(Vec<u8>),
    Empty,
    Eof,
}

pub type Segment = (Ip6, Ip6, Vec<u8>);
pub type End = (Ip6, u16);

fn lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

fn le(a: u32, b: u32) -> bool {
    !lt(b, a)
}

fn us(v: u64) -> u64 {
    timer::us_to_ticks(v)
}

fn mss_cap(remote: &Ip6) -> usize {
    if super::ipv6::v4(remote).is_some() { MSS } else { MSS6 }
}

#[derive(Clone, Copy)]
struct Header<'a> {
    seq: u32,
    ack: u32,
    flags: u8,
    window: usize,
    options: &'a [u8],
}

struct Tcb {
    generation: u32,
    listener: u16,
    state: State,
    error: Option<Error>,
    released: bool,
    local: Ip6,
    lport: u16,
    remote: Ip6,
    rport: u16,
    iss: u32,
    una: u32,
    nxt: u32,
    max: u32,
    wnd: usize,
    rcv_nxt: u32,
    mss: usize,
    send: VecDeque<u8>,
    recv: VecDeque<u8>,
    fin_queued: bool,
    fin_sent: bool,
    fin_acked: bool,
    peer_fin: bool,
    rto: u64,
    timer: Option<u64>,
    tries: u8,
    cwnd: usize,
    ssthresh: usize,
    dups: u8,
    retrans: u32,
    rtt: Option<(u32, u64)>,
    srtt: u64,
    rttvar: u64,
    adv: usize,
    deadline: u64,
}

impl Tcb {
    fn window(&self) -> usize {
        RECV_CAP - self.recv.len()
    }

    fn seg(&mut self, seq: u32, flags: u8, data: &[u8], syn: bool) -> Segment {
        let hdr = if syn { 24 } else { 20 };
        let mut s = vec![0u8; hdr];
        s[0..2].copy_from_slice(&self.lport.to_be_bytes());
        s[2..4].copy_from_slice(&self.rport.to_be_bytes());
        s[4..8].copy_from_slice(&seq.to_be_bytes());
        if flags & ACK != 0 {
            s[8..12].copy_from_slice(&self.rcv_nxt.to_be_bytes());
        }
        s[12] = ((hdr / 4) << 4) as u8;
        s[13] = flags;
        let wnd = self.window();
        self.adv = wnd;
        s[14..16].copy_from_slice(&(wnd as u16).to_be_bytes());
        if syn {
            let mss = mss_cap(&self.remote);
            s[20..24].copy_from_slice(&[2, 4, (mss >> 8) as u8, mss as u8]);
        }
        s.extend_from_slice(data);
        let c = seg_checksum(&self.local, &self.remote, 6, &s);
        s[16..18].copy_from_slice(&c.to_be_bytes());
        (self.local, self.remote, s)
    }

    fn ack(&mut self) -> Segment {
        let seq = self.nxt.wrapping_add(self.fin_sent as u32);
        self.seg(seq, ACK, &[], false)
    }

    fn fail(&mut self, e: Error) {
        self.error = Some(e);
        self.state = State::Closed;
        self.timer = None;
    }

    fn in_flight(&self) -> usize {
        self.nxt.wrapping_sub(self.una) as usize
    }

    fn sent_fin(&mut self) {
        self.fin_sent = true;
        if lt(self.max, self.nxt.wrapping_add(1)) {
            self.max = self.nxt.wrapping_add(1);
        }
        self.state = match self.state {
            State::Established => State::FinWait1,
            State::CloseWait => State::LastAck,
            s => s,
        };
    }

    fn output(&mut self, now: u64, out: &mut Vec<Segment>, force_ack: bool, probe: bool) {
        if !matches!(self.state, State::Established | State::CloseWait | State::FinWait1 | State::Closing | State::LastAck) {
            if force_ack && self.state == State::FinWait2 {
                out.push(self.ack());
            }
            return;
        }
        let mut sent = false;
        loop {
            let in_flight = self.in_flight();
            let unsent = self.send.len().saturating_sub(in_flight);
            let wnd = if probe && !sent { self.wnd.max(1) } else { self.wnd };
            let room = wnd.min(self.cwnd).saturating_sub(in_flight);
            let n = unsent.min(room).min(self.mss);
            if n == 0 {
                break;
            }
            let data: Vec<u8> = self.send.range(in_flight..in_flight + n).copied().collect();
            let fin = self.fin_queued && !self.fin_sent && in_flight + n == self.send.len();
            let seq = self.nxt;
            let s = self.seg(seq, ACK | PSH | if fin { FIN } else { 0 }, &data, false);
            out.push(s);
            if self.rtt.is_none() {
                self.rtt = Some((seq.wrapping_add(n as u32), now));
            }
            self.nxt = self.nxt.wrapping_add(n as u32);
            if lt(self.max, self.nxt) {
                self.max = self.nxt;
            }
            if fin {
                self.sent_fin();
            }
            sent = true;
        }
        if self.fin_queued && !self.fin_sent && self.in_flight() == self.send.len() {
            let s = self.seg(self.nxt, ACK | FIN, &[], false);
            out.push(s);
            self.sent_fin();
            sent = true;
        }
        if sent {
            if self.timer.is_none() {
                self.timer = Some(now + self.rto);
            }
        } else if force_ack {
            let s = self.ack();
            out.push(s);
        }
    }

    fn sample(&mut self, now: u64, since: u64) {
        let r = now.saturating_sub(since);
        if self.srtt == 0 {
            self.srtt = r.max(1);
            self.rttvar = r / 2;
        } else {
            self.rttvar = (3 * self.rttvar + self.srtt.abs_diff(r)) / 4;
            self.srtt = (7 * self.srtt + r) / 8;
        }
        self.rto = (self.srtt + (4 * self.rttvar).max(us(10_000))).clamp(us(RTO_MIN_US), us(RTO_MAX_US));
    }

    fn on_ack(&mut self, ack: u32, window: usize, quiet: bool, now: u64, out: &mut Vec<Segment>) -> bool {
        let sent = self.nxt.wrapping_add(self.fin_sent as u32);
        let max = if lt(self.max, sent) { sent } else { self.max };
        if lt(max, ack) {
            out.push(self.ack());
            return false;
        }
        if lt(self.una, ack) {
            let acked = ack.wrapping_sub(self.una) as usize;
            let data = acked.min(self.send.len());
            self.send.drain(..data);
            self.una = self.una.wrapping_add(data as u32);
            if lt(self.nxt, self.una) {
                self.nxt = self.una;
            }
            if acked > data && (self.fin_sent || self.fin_queued) {
                self.fin_sent = true;
                self.fin_acked = true;
            }
            if let Some((seq, at)) = self.rtt
                && le(seq, ack)
            {
                self.sample(now, at);
                self.rtt = None;
            }
            self.tries = 0;
            self.dups = 0;
            self.cwnd = if self.cwnd < self.ssthresh { self.cwnd + data.min(self.mss) } else { self.cwnd + (self.mss * self.mss / self.cwnd).max(1) }.min(CWND_MAX);
            self.wnd = window;
            let outstanding = self.in_flight() > 0 || (self.fin_sent && !self.fin_acked);
            self.timer = if outstanding { Some(now + self.rto) } else { None };
        } else if ack == self.una {
            if quiet && self.in_flight() > 0 && window == self.wnd {
                self.dups += 1;
                if self.dups == 3 {
                    self.retrans += 1;
                    let half = (self.in_flight() / 2).max(2 * self.mss);
                    self.ssthresh = half;
                    self.cwnd = half;
                    let n = self.in_flight().min(self.mss);
                    let data: Vec<u8> = self.send.range(..n).copied().collect();
                    let s = self.seg(self.una, ACK | PSH, &data, false);
                    out.push(s);
                }
            }
            self.wnd = window;
        }
        if self.wnd == 0 && self.send.len() > self.in_flight() && self.timer.is_none() {
            self.timer = Some(now + self.rto);
        }
        true
    }

    fn segment(&mut self, h: &Header, payload: &[u8], now: u64, out: &mut Vec<Segment>) {
        let Header { seq, ack, flags, window, options } = *h;
        if self.state == State::Closed {
            return;
        }
        if self.state == State::SynReceived {
            if flags & RST != 0 {
                self.fail(Error::Reset);
                return;
            }
            if flags & SYN != 0 && flags & ACK == 0 {
                let s = self.seg(self.iss, SYN | ACK, &[], true);
                out.push(s);
                return;
            }
            if flags & ACK == 0 || ack != self.iss.wrapping_add(1) {
                if flags & ACK != 0 {
                    let s = self.seg(ack, RST, &[], false);
                    out.push(s);
                }
                return;
            }
            self.una = ack;
            self.nxt = ack;
            self.max = ack;
            self.wnd = window;
            self.state = State::Established;
            self.tries = 0;
            self.timer = None;
            if let Some((_, at)) = self.rtt.take() {
                self.sample(now, at);
            }
        }
        if self.state == State::SynSent {
            if flags & ACK != 0 && ack != self.iss.wrapping_add(1) {
                if flags & RST == 0 {
                    let s = self.seg(ack, RST, &[], false);
                    out.push(s);
                }
                return;
            }
            if flags & RST != 0 {
                if flags & ACK != 0 {
                    self.fail(Error::Refused);
                }
                return;
            }
            if flags & SYN != 0 && flags & ACK != 0 {
                self.rcv_nxt = seq.wrapping_add(1);
                self.mss = mss_option(options).map_or(536, |m| m.clamp(64, mss_cap(&self.remote)));
                self.una = ack;
                self.nxt = ack;
                self.max = ack;
                self.wnd = window;
                self.state = State::Established;
                self.tries = 0;
                self.timer = None;
                if let Some((_, at)) = self.rtt.take() {
                    self.sample(now, at);
                }
                self.output(now, out, true, false);
            }
            return;
        }
        let len = payload.len() as u32 + (flags & SYN != 0) as u32 + (flags & FIN != 0) as u32;
        let in_order = seq == self.rcv_nxt;
        let overlaps = lt(seq, self.rcv_nxt) && lt(self.rcv_nxt, seq.wrapping_add(len));
        if !in_order && !overlaps {
            if flags & RST == 0 {
                out.push(self.ack());
            }
            return;
        }
        if flags & RST != 0 {
            self.fail(Error::Reset);
            return;
        }
        if flags & SYN != 0 {
            out.push(self.ack());
            return;
        }
        if flags & ACK == 0 {
            return;
        }
        let quiet = payload.is_empty() && flags & FIN == 0;
        if !self.on_ack(ack, window, quiet, now, out) {
            return;
        }
        if self.fin_acked {
            match self.state {
                State::FinWait1 => {
                    self.state = State::FinWait2;
                    self.deadline = now + us(FIN_WAIT_US);
                }
                State::Closing => {
                    self.state = State::TimeWait;
                    self.deadline = now + us(LINGER_US);
                }
                State::LastAck => {
                    self.state = State::Closed;
                    self.timer = None;
                    return;
                }
                _ => {}
            }
        }
        let skip = self.rcv_nxt.wrapping_sub(seq) as usize;
        let data = payload.get(skip.min(payload.len())..).unwrap_or(&[]);
        let receiving = matches!(self.state, State::Established | State::FinWait1 | State::FinWait2);
        let take = if receiving { data.len().min(self.window()) } else { 0 };
        self.recv.extend(&data[..take]);
        self.rcv_nxt = self.rcv_nxt.wrapping_add(take as u32);
        let mut need_ack = !data.is_empty();
        if flags & FIN != 0 && take == data.len() && !self.peer_fin {
            self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
            self.peer_fin = true;
            need_ack = true;
            match self.state {
                State::Established => self.state = State::CloseWait,
                State::FinWait1 if self.fin_acked => {
                    self.state = State::TimeWait;
                    self.deadline = now + us(LINGER_US);
                }
                State::FinWait1 => self.state = State::Closing,
                State::FinWait2 => {
                    self.state = State::TimeWait;
                    self.deadline = now + us(LINGER_US);
                }
                _ => {}
            }
        }
        if self.state == State::TimeWait {
            if need_ack {
                out.push(self.ack());
            }
            return;
        }
        self.output(now, out, need_ack, false);
    }

    fn on_timer(&mut self, now: u64, out: &mut Vec<Segment>) {
        self.timer = None;
        if matches!(self.state, State::SynSent | State::SynReceived) {
            if self.tries >= SYN_TRIES {
                self.fail(Error::TimedOut);
                return;
            }
            self.tries += 1;
            self.rto = (self.rto * 2).min(us(RTO_MAX_US));
            self.rtt = None;
            let flags = if self.state == State::SynSent { SYN } else { SYN | ACK };
            let s = self.seg(self.iss, flags, &[], true);
            out.push(s);
            self.timer = Some(now + self.rto);
            return;
        }
        let outstanding = self.in_flight() > 0 || (self.fin_sent && !self.fin_acked);
        let probe = self.wnd == 0 && self.send.len() > self.in_flight();
        if !outstanding && !probe {
            return;
        }
        if self.tries >= DATA_TRIES {
            let s = self.seg(self.nxt, RST | ACK, &[], false);
            out.push(s);
            self.fail(Error::TimedOut);
            return;
        }
        self.tries += 1;
        self.retrans += 1;
        self.rto = (self.rto * 2).min(us(RTO_MAX_US));
        self.ssthresh = (self.in_flight() / 2).max(2 * self.mss);
        self.cwnd = self.mss;
        self.rtt = None;
        self.nxt = self.una;
        if self.fin_sent && !self.fin_acked {
            self.fin_sent = false;
        }
        self.output(now, out, false, probe);
        if self.timer.is_none() {
            self.timer = Some(now + self.rto);
        }
    }
}

fn mss_option(mut o: &[u8]) -> Option<usize> {
    while let Some(&kind) = o.first() {
        match kind {
            0 => return None,
            1 => o = &o[1..],
            _ => {
                let len = *o.get(1)? as usize;
                if len < 2 || len > o.len() {
                    return None;
                }
                if kind == 2 && len == 4 {
                    return Some(be16(o, 2) as usize);
                }
                o = &o[len..];
            }
        }
    }
    None
}

struct Listener {
    port: u16,
    queue: VecDeque<Handle>,
    backlog: usize,
    v4: bool,
    v6: bool,
}

impl Listener {
    fn takes(&self, port: u16, dst: &Ip6) -> bool {
        self.port == port && if super::ipv6::v4(dst).is_some() { self.v4 } else { self.v6 }
    }
}

pub struct Table {
    slots: Vec<Option<Tcb>>,
    generation: u32,
    listeners: Vec<Listener>,
    pub out: Vec<Segment>,
}

impl Table {
    pub const fn new() -> Self {
        Self { slots: Vec::new(), generation: 0, listeners: Vec::new(), out: Vec::new() }
    }

    fn free_slot(&mut self) -> Option<usize> {
        match self.slots.iter().position(Option::is_none) {
            Some(i) => Some(i),
            None if self.slots.len() < SLOTS => {
                self.slots.push(None);
                Some(self.slots.len() - 1)
            }
            None => None,
        }
    }

    fn port_used(&self, port: u16) -> bool {
        self.listeners.iter().any(|l| l.port == port) || self.slots.iter().flatten().any(|t| t.lport == port)
    }

    pub fn listens(&self, port: u16) -> bool {
        self.listeners.iter().any(|l| l.port == port)
    }

    pub fn listen(&mut self, port: u16, backlog: usize, rnd: u32, (v4, v6): (bool, bool)) -> Result<u16, Error> {
        let port = if port == 0 {
            let mut p = 49152 + (rnd % 16384) as u16;
            while self.port_used(p) {
                p = if p == u16::MAX { 49152 } else { p + 1 };
            }
            p
        } else if self.listeners.iter().any(|l| l.port == port && (l.v4 && v4 || l.v6 && v6)) {
            return Err(Error::Busy);
        } else {
            port
        };
        self.listeners.push(Listener { port, queue: VecDeque::new(), backlog: backlog.clamp(1, SLOTS), v4, v6 });
        Ok(port)
    }

    pub fn unlisten(&mut self, port: u16, v6: bool, now: u64) {
        let Some(at) = self.listeners.iter().position(|l| l.port == port && l.v6 == v6) else { return };
        let l = self.listeners.remove(at);
        for slot in self.slots.iter_mut() {
            if slot.as_ref().is_some_and(|t| t.listener == port && t.state == State::SynReceived && l.takes(port, &t.local)) {
                *slot = None;
            }
        }
        for h in l.queue {
            self.release(h, now);
        }
    }

    pub fn accept(&mut self, port: u16, v6: bool) -> Option<Handle> {
        self.listeners.iter_mut().find(|l| l.port == port && l.v6 == v6)?.queue.pop_front()
    }

    pub fn pending(&self, port: u16, v6: bool) -> bool {
        self.listeners.iter().any(|l| l.port == port && l.v6 == v6 && !l.queue.is_empty())
    }

    fn passive(&mut self, (src, sport): (Ip6, u16), (dst, dport): (Ip6, u16), h: &Header, now: u64, rnd: u32) {
        let Some(l) = self.listeners.iter().find(|l| l.takes(dport, &dst)) else { return };
        let half = self.slots.iter().flatten().filter(|t| t.listener == dport && t.state == State::SynReceived && l.takes(dport, &t.local)).count();
        if l.queue.len() + half >= l.backlog {
            return;
        }
        let Some(idx) = self.free_slot() else { return };
        self.generation = self.generation.wrapping_add(1);
        let iss = rnd.rotate_left(7) ^ (now as u32);
        let mut t = Tcb {
            generation: self.generation,
            listener: dport,
            state: State::SynReceived,
            error: None,
            released: true,
            local: dst,
            lport: dport,
            remote: src,
            rport: sport,
            iss,
            una: iss,
            nxt: iss.wrapping_add(1),
            max: iss.wrapping_add(1),
            wnd: h.window,
            rcv_nxt: h.seq.wrapping_add(1),
            mss: mss_option(h.options).map_or(536, |m| m.clamp(64, mss_cap(&src))),
            send: VecDeque::new(),
            recv: VecDeque::new(),
            fin_queued: false,
            fin_sent: false,
            fin_acked: false,
            peer_fin: false,
            rto: us(RTO_INIT_US),
            timer: None,
            tries: 0,
            cwnd: 10 * MSS,
            ssthresh: CWND_MAX,
            dups: 0,
            retrans: 0,
            rtt: Some((iss.wrapping_add(1), now)),
            srtt: 0,
            rttvar: 0,
            adv: RECV_CAP,
            deadline: 0,
        };
        let s = t.seg(iss, SYN | ACK, &[], true);
        self.out.push(s);
        t.timer = Some(now + t.rto);
        self.slots[idx] = Some(t);
    }

    fn get(&self, h: Handle) -> Option<&Tcb> {
        self.slots.get(h.idx)?.as_ref().filter(|t| t.generation == h.generation)
    }

    fn get_mut(&mut self, h: Handle) -> Option<&mut Tcb> {
        self.slots.get_mut(h.idx)?.as_mut().filter(|t| t.generation == h.generation)
    }

    pub fn connect(&mut self, local: Ip6, remote: Ip6, port: u16, now: u64, rnd: u32) -> Result<Handle, Error> {
        let mut lport = 49152 + (rnd % 16384) as u16;
        while self.port_used(lport) {
            lport = if lport == u16::MAX { 49152 } else { lport + 1 };
        }
        self.connect_from(local, lport, remote, port, now, rnd)
    }

    pub fn connect_reserved(&mut self, local: Ip6, remote: Ip6, port: u16, now: u64, rnd: u32) -> Result<Handle, Error> {
        let mut lport = 600 + (rnd % 424) as u16;
        for _ in 0..424 {
            if !self.port_used(lport) {
                return self.connect_from(local, lport, remote, port, now, rnd);
            }
            lport = if lport >= 1023 { 600 } else { lport + 1 };
        }
        Err(Error::Busy)
    }

    fn connect_from(&mut self, local: Ip6, lport: u16, remote: Ip6, port: u16, now: u64, rnd: u32) -> Result<Handle, Error> {
        let Some(idx) = self.free_slot() else { return Err(Error::Busy) };
        self.generation = self.generation.wrapping_add(1);
        let iss = rnd.rotate_left(13) ^ (now as u32);
        let mut t = Tcb {
            generation: self.generation,
            listener: 0,
            state: State::SynSent,
            error: None,
            released: false,
            local,
            lport,
            remote,
            rport: port,
            iss,
            una: iss,
            nxt: iss.wrapping_add(1),
            max: iss.wrapping_add(1),
            wnd: 0,
            rcv_nxt: 0,
            mss: 536,
            send: VecDeque::new(),
            recv: VecDeque::new(),
            fin_queued: false,
            fin_sent: false,
            fin_acked: false,
            peer_fin: false,
            rto: us(RTO_INIT_US),
            timer: None,
            tries: 0,
            cwnd: 10 * MSS,
            ssthresh: CWND_MAX,
            dups: 0,
            retrans: 0,
            rtt: Some((iss.wrapping_add(1), now)),
            srtt: 0,
            rttvar: 0,
            adv: RECV_CAP,
            deadline: 0,
        };
        let s = t.seg(iss, SYN, &[], true);
        self.out.push(s);
        t.timer = Some(now + t.rto);
        self.slots[idx] = Some(t);
        Ok(Handle { idx, generation: self.generation })
    }

    pub fn info(&self, h: Handle) -> Option<Info> {
        let t = self.get(h)?;
        let segs = |bytes: usize| bytes.div_ceil(t.mss.max(1));
        Some(Info {
            state: t.state,
            tries: t.tries,
            rto_us: timer::ticks_to_us(t.rto),
            mss: t.mss,
            unacked: segs(t.in_flight()),
            retrans: t.retrans,
            srtt_us: timer::ticks_to_us(t.srtt),
            rttvar_us: timer::ticks_to_us(t.rttvar),
            ssthresh: segs(t.ssthresh),
            cwnd: segs(t.cwnd),
            snd_wnd: t.wnd,
            rcv_wnd: t.window(),
        })
    }

    pub fn state(&self, h: Handle) -> Result<State, Error> {
        let t = self.get(h).ok_or(Error::Closed)?;
        match t.error {
            Some(e) => Err(e),
            None => Ok(t.state),
        }
    }

    pub fn send(&mut self, h: Handle, data: &[u8], now: u64) -> Result<usize, Error> {
        let mut out = core::mem::take(&mut self.out);
        let result = (|| {
            let t = self.get_mut(h).ok_or(Error::Closed)?;
            if let Some(e) = t.error {
                return Err(e);
            }
            if !matches!(t.state, State::Established | State::CloseWait) || t.fin_queued {
                return Err(Error::Closed);
            }
            let n = (SEND_CAP - t.send.len()).min(data.len());
            t.send.extend(&data[..n]);
            t.output(now, &mut out, false, false);
            Ok(n)
        })();
        self.out = out;
        result
    }

    pub fn recv(&mut self, h: Handle, max: usize) -> Result<Recv, Error> {
        let mut out = core::mem::take(&mut self.out);
        let result = (|| {
            let t = self.get_mut(h).ok_or(Error::Closed)?;
            if !t.recv.is_empty() {
                let n = t.recv.len().min(max);
                let data: Vec<u8> = t.recv.drain(..n).collect();
                if t.window().saturating_sub(t.adv) >= t.mss && !t.peer_fin && t.state != State::Closed {
                    let s = t.ack();
                    out.push(s);
                }
                return Ok(Recv::Data(data));
            }
            if let Some(e) = t.error {
                return Err(e);
            }
            Ok(if t.peer_fin || t.state == State::Closed { Recv::Eof } else { Recv::Empty })
        })();
        self.out = out;
        result
    }

    pub fn close(&mut self, h: Handle, now: u64) {
        let mut out = core::mem::take(&mut self.out);
        if let Some(t) = self.get_mut(h) {
            match t.state {
                State::SynSent => t.state = State::Closed,
                State::Established | State::CloseWait if !t.fin_queued => {
                    t.fin_queued = true;
                    t.output(now, &mut out, false, false);
                }
                _ => {}
            }
        }
        self.out = out;
    }

    pub fn release(&mut self, h: Handle, now: u64) {
        let Some(t) = self.get_mut(h) else { return };
        t.released = true;
        let graceful = t.peer_fin && t.recv.is_empty() && t.error.is_none();
        if t.state == State::Closed || t.state == State::TimeWait {
            self.slots[h.idx] = None;
        } else if graceful {
            self.close(h, now);
        } else {
            let t = self.get_mut(h).unwrap();
            if t.state != State::SynSent {
                let s = t.seg(t.nxt, RST | ACK, &[], false);
                self.out.push(s);
            }
            self.slots[h.idx] = None;
        }
    }

    pub fn input(&mut self, src: Ip6, dst: Ip6, seg: &[u8], now: u64, rnd: u32) {
        if seg.len() < 20 || seg_checksum(&src, &dst, 6, seg) != 0 {
            return;
        }
        let (sport, dport) = (be16(seg, 0), be16(seg, 2));
        let (seq, ack) = (be32(seg, 4), be32(seg, 8));
        let off = (seg[12] >> 4) as usize * 4;
        let flags = seg[13];
        let window = be16(seg, 14) as usize;
        if off < 20 || off > seg.len() {
            return;
        }
        let header = Header { seq, ack, flags, window, options: &seg[20..off] };
        let at = self.slots.iter().position(|s| s.as_ref().is_some_and(|t| t.local == dst && t.lport == dport && t.remote == src && t.rport == sport));
        if at.is_none() && flags & (SYN | ACK | RST) == SYN && self.listeners.iter().any(|l| l.takes(dport, &dst)) {
            self.passive((src, sport), (dst, dport), &header, now, rnd);
            return;
        }
        let mut out = core::mem::take(&mut self.out);
        match at {
            Some(i) => {
                let t = self.slots[i].as_mut().unwrap();
                let was = t.state;
                t.segment(&header, &seg[off..], now, &mut out);
                if was == State::SynReceived && t.state != State::SynReceived && t.state != State::Closed {
                    let h = Handle { idx: i, generation: t.generation };
                    if let Some(l) = self.listeners.iter_mut().find(|l| l.takes(t.listener, &t.local)) {
                        t.released = false;
                        l.queue.push_back(h);
                    }
                }
            }
            None if flags & RST == 0 => {
                let len = (seg.len() - off) as u32 + (flags & SYN != 0) as u32 + (flags & FIN != 0) as u32;
                let mut r = vec![0u8; 20];
                r[0..2].copy_from_slice(&dport.to_be_bytes());
                r[2..4].copy_from_slice(&sport.to_be_bytes());
                if flags & ACK != 0 {
                    r[4..8].copy_from_slice(&ack.to_be_bytes());
                    r[13] = RST;
                } else {
                    r[8..12].copy_from_slice(&seq.wrapping_add(len).to_be_bytes());
                    r[13] = RST | ACK;
                }
                r[12] = 5 << 4;
                let c = seg_checksum(&dst, &src, 6, &r);
                r[16..18].copy_from_slice(&c.to_be_bytes());
                out.push((dst, src, r));
            }
            None => {}
        }
        self.out = out;
    }

    pub fn ends(&self, h: Handle) -> Option<((Ip6, u16), (Ip6, u16))> {
        self.get(h).map(|t| ((t.local, t.lport), (t.remote, t.rport)))
    }

    pub fn unreachable(&mut self, (local, lport): (Ip6, u16), (remote, rport): (Ip6, u16), e: Error) -> bool {
        let found = self.slots.iter_mut().flatten().find(|t| t.state == State::SynSent && t.local == local && t.lport == lport && t.remote == remote && t.rport == rport);
        found.map(|t| t.fail(e)).is_some()
    }

    pub fn connections(&self) -> Vec<(End, End, bool)> {
        self.slots.iter().flatten().filter(|t| t.state != State::Closed).map(|t| ((t.local, t.lport), (t.remote, t.rport), t.listener == 0)).collect()
    }

    pub fn accepts(&self, (local, lport): (&Ip6, u16), (remote, rport): (&Ip6, u16)) -> bool {
        self.listeners.iter().any(|l| l.takes(lport, local)) || self.slots.iter().flatten().any(|t| t.local == *local && t.lport == lport && t.remote == *remote && t.rport == rport)
    }

    pub fn queued(&self, h: Handle) -> usize {
        self.get(h).map_or(0, |t| t.recv.len())
    }

    pub fn readable(&self, h: Handle) -> bool {
        self.get(h).is_none_or(|t| !t.recv.is_empty() || t.peer_fin || t.error.is_some() || t.state == State::Closed)
    }

    pub fn writable(&self, h: Handle) -> bool {
        self.get(h).is_none_or(|t| t.error.is_some() || (matches!(t.state, State::Established | State::CloseWait) && t.send.len() < SEND_CAP))
    }

    pub fn tick(&mut self, now: u64) -> bool {
        let mut out = core::mem::take(&mut self.out);
        let mut fired = false;
        for slot in self.slots.iter_mut() {
            let Some(t) = slot else { continue };
            if t.timer.is_some_and(|at| now >= at) {
                t.on_timer(now, &mut out);
                fired = true;
            }
            if matches!(t.state, State::TimeWait | State::FinWait2) && now >= t.deadline && t.deadline != 0 {
                t.state = State::Closed;
                t.timer = None;
            }
            if t.released && t.state == State::Closed {
                *slot = None;
            }
        }
        self.out = out;
        fired
    }

    pub fn next_wake(&self) -> Option<u64> {
        self.slots
            .iter()
            .flatten()
            .flat_map(|t| [t.timer, matches!(t.state, State::TimeWait | State::FinWait2).then_some(t.deadline)])
            .flatten()
            .min()
    }
}
