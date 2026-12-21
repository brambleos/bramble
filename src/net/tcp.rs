use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use super::wire::{be16, be32, seg_checksum};
use super::{Error, Ip6};
use crate::timer;

const SLOTS: usize = 1024;
const MSS: usize = 1460;
const MSS6: usize = 1440;
const RECV_CAP: usize = 256 << 10;
const SEND_CAP: usize = 256 << 10;
const WSCALE: u8 = 3;
const OOO_MAX: usize = 256;
const SACK_BLOCKS: usize = 4;
const SACKED_MAX: usize = 64;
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
    // A tunnel that is up caps the segment: with none the load is one atomic and the
    // answer is the full 1460 or 1440. The cap is the smallest tunnel MTU, so a
    // connection that could carry the full size over the physical link is one MSS
    // shorter while the tunnel is up, and the ordinary size the moment it is down.
    let mtu = super::tun::min_mtu() as usize;
    if mtu >= 1500 {
        return if super::ipv6::v4(remote).is_some() { MSS } else { MSS6 };
    }
    // The reserve is the IP header and a full 60-byte TCP header, the largest there is
    // with timestamps and selective acknowledgements on it. Counting a bare 20-byte one
    // makes segments the tunnel cannot take, and it drops those without a word.
    if super::ipv6::v4(remote).is_some() {
        MSS.min(mtu.saturating_sub(80).max(88))
    } else {
        MSS6.min(mtu.saturating_sub(100).max(1220))
    }
}

/// What a program asked of a connection's end: SO_KEEPALIVE with the three TCP_KEEP values (`idle`
/// and `every` in seconds, `count` probes), TCP_USER_TIMEOUT (`patience`, in milliseconds, 0 for
/// none), and SO_LINGER with no time (`reset`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Care {
    pub keep: bool,
    pub idle: u32,
    pub every: u32,
    pub count: u32,
    pub patience: u32,
    pub reset: bool,
}

impl Care {
    pub const NONE: Self = Self { keep: false, idle: 7200, every: 75, count: 9, patience: 0, reset: false };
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
    /// The listener it came in by, or 0 for a connection made from here.
    listener: u32,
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
    ooo: VecDeque<(u32, Vec<u8>, bool)>,
    recent: u32,
    sack_ok: bool,
    snd_shift: u8,
    rcv_shift: u8,
    recover: Option<u32>,
    owed: bool,
    counted: usize,
    sacked: Vec<(u32, u32)>,
    high_rxt: u32,
    rcv_mss: usize,
    care: Care,
    /// When the peer was last heard of, and the probes sent since.
    heard: u64,
    probes: u32,
    /// When the peer last took something, or when there began to be something for it to take.
    moved: u64,
}

impl Tcb {
    fn window(&self) -> usize {
        (RECV_CAP - self.recv.len()).min(0xFFFF << self.rcv_shift)
    }

    fn options(&self, flags: u8, syn: bool) -> ([u8; 40], usize) {
        let mut o = [0u8; 40];
        let mut n = 0;
        let mut put = |b: &[u8]| {
            o[n..n + b.len()].copy_from_slice(b);
            n += b.len();
        };
        if syn {
            let mss = mss_cap(&self.remote);
            put(&[2, 4, (mss >> 8) as u8, mss as u8]);
            if self.rcv_shift > 0 {
                put(&[1, 3, 3, self.rcv_shift]);
            }
            if self.state == State::SynSent || self.sack_ok {
                put(&[1, 1, 4, 2]);
            }
        } else if flags & ACK != 0 && flags & RST == 0 && self.sack_ok && !self.ooo.is_empty() {
            let blocks = self.sacks();
            put(&[1, 1, 5, 2 + 8 * blocks.len() as u8]);
            for (l, r) in blocks {
                put(&l.to_be_bytes());
                put(&r.to_be_bytes());
            }
        }
        (o, n)
    }

    fn sacks(&self) -> Vec<(u32, u32)> {
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for (seq, data, _) in &self.ooo {
            let end = seq.wrapping_add(data.len() as u32);
            match runs.last_mut() {
                Some(last) if last.1 == *seq => last.1 = end,
                _ if data.is_empty() => {}
                _ => runs.push((*seq, end)),
            }
        }
        if let Some(i) = runs.iter().position(|&(l, r)| le(l, self.recent) && lt(self.recent, r)) {
            let first = runs.remove(i);
            runs.insert(0, first);
        }
        runs.truncate(SACK_BLOCKS);
        runs
    }

    fn seg(&mut self, seq: u32, flags: u8, data: &[u8], syn: bool) -> Segment {
        let (opts, n) = self.options(flags, syn);
        let hdr = 20 + n;
        let mut s = vec![0u8; hdr];
        s[0..2].copy_from_slice(&self.lport.to_be_bytes());
        s[2..4].copy_from_slice(&self.rport.to_be_bytes());
        s[4..8].copy_from_slice(&seq.to_be_bytes());
        if flags & ACK != 0 {
            s[8..12].copy_from_slice(&self.rcv_nxt.to_be_bytes());
            self.owed = false;
        }
        s[12] = ((hdr / 4) << 4) as u8;
        s[13] = flags;
        let wnd = self.window();
        let field = if syn { wnd.min(0xFFFF) } else { wnd >> self.rcv_shift };
        self.adv = if syn { field } else { field << self.rcv_shift };
        s[14..16].copy_from_slice(&(field as u16).to_be_bytes());
        s[20..hdr].copy_from_slice(&opts[..n]);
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

    /// Whether the peer has yet to take something: data, or the end of it.
    fn owes(&self) -> bool {
        matches!(self.state, State::Established | State::CloseWait | State::FinWait1 | State::Closing | State::LastAck)
            && (!self.send.is_empty() || (self.fin_queued && !self.fin_acked))
    }

    /// When `look_after` next has something to do, if ever. While the peer owes an answer the
    /// segments sent again ask after it, and only TCP_USER_TIMEOUT is watched; a quiet connection
    /// is probed when it asked for that.
    fn care_at(&self) -> Option<u64> {
        let c = &self.care;
        if self.owes() {
            return (c.patience > 0).then(|| self.moved + us(c.patience as u64 * 1000));
        }
        let quiet = c.keep && matches!(self.state, State::Established | State::CloseWait);
        quiet.then(|| self.heard + us((c.idle as u64 + self.probes as u64 * c.every as u64) * 1_000_000))
    }

    /// Send a keep-alive probe, or give up on a peer that has been silent for too long (RFC 9293,
    /// 3.8.3 and 3.8.4). A probe is an empty segment one byte behind, which a live peer answers.
    fn look_after(&mut self, now: u64, out: &mut Vec<Segment>) -> bool {
        if self.care_at().is_none_or(|at| now < at) {
            return false;
        }
        let gone = match self.care.patience {
            _ if self.owes() => true,
            0 => self.probes >= self.care.count,
            ms => self.probes > 0 && now.saturating_sub(self.heard) >= us(ms as u64 * 1000),
        };
        if gone {
            out.push(self.seg(self.nxt, RST | ACK, &[], false));
            self.fail(Error::TimedOut);
        } else {
            self.probes = self.probes.saturating_add(1);
            out.push(self.seg(self.nxt.wrapping_sub(1), ACK, &[], false));
        }
        true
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
            if n == 0 || (n < self.mss && n < unsent && in_flight > 0) {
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

    fn resend(&mut self, seq: u32, out: &mut Vec<Segment>) {
        let off = seq.wrapping_sub(self.una) as usize;
        let end = self.in_flight().min(self.send.len());
        if off >= end {
            return;
        }
        let mut n = (end - off).min(self.mss);
        if let Some(&(l, _)) = self.sacked.iter().find(|&&(l, _)| lt(seq, l)) {
            n = n.min(l.wrapping_sub(seq) as usize);
        }
        let data: Vec<u8> = self.send.range(off..off + n).copied().collect();
        let s = self.seg(seq, ACK | PSH, &data, false);
        out.push(s);
        self.high_rxt = seq.wrapping_add(n as u32);
        self.retrans += 1;
        self.rtt = None;
    }

    fn hole(&self) -> Option<u32> {
        let mut at = if lt(self.una, self.high_rxt) { self.high_rxt } else { self.una };
        for &(l, r) in &self.sacked {
            if lt(at, l) {
                return Some(at);
            }
            if lt(at, r) {
                at = r;
            }
        }
        None
    }

    fn note_sacks(&mut self, blocks: &[(u32, u32)]) {
        for &(l, r) in blocks {
            if !lt(l, r) || !lt(self.una, r) || lt(self.max, r) {
                continue;
            }
            let (mut nl, mut nr) = (if lt(l, self.una) { self.una } else { l }, r);
            self.sacked.retain(|&(a, b)| {
                if le(a, nr) && le(nl, b) {
                    nl = if lt(a, nl) { a } else { nl };
                    nr = if lt(nr, b) { b } else { nr };
                    false
                } else {
                    true
                }
            });
            if self.sacked.len() < SACKED_MAX {
                let at = self.sacked.iter().position(|&(a, _)| lt(nl, a)).unwrap_or(self.sacked.len());
                self.sacked.insert(at, (nl, nr));
            }
        }
    }

    fn on_ack(&mut self, ack: u32, window: usize, quiet: bool, now: u64, out: &mut Vec<Segment>) -> bool {
        let sent = self.nxt.wrapping_add(self.fin_sent as u32);
        let max = if lt(self.max, sent) { sent } else { self.max };
        if lt(max, ack) {
            out.push(self.ack());
            return false;
        }
        if lt(self.una, ack) {
            self.moved = now;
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
            self.wnd = window;
            self.sacked.retain(|&(_, r)| lt(ack, r));
            match self.recover {
                Some(r) if lt(ack, r) => {
                    let hole = if self.sack_ok { self.hole() } else { None };
                    if let Some(at) = hole.or((!lt(self.una, self.high_rxt)).then_some(self.una)) {
                        self.resend(at, out);
                    }
                    self.cwnd = self.cwnd.saturating_sub(data).max(self.mss) + if data >= self.mss { self.mss } else { 0 };
                }
                Some(_) => {
                    self.recover = None;
                    self.cwnd = self.ssthresh.max(self.mss);
                }
                None if self.cwnd < self.ssthresh => self.cwnd = (self.cwnd + data.min(2 * self.mss)).min(CWND_MAX),
                None => {
                    self.counted += data;
                    if self.counted >= self.cwnd {
                        self.counted -= self.cwnd;
                        self.cwnd = (self.cwnd + self.mss).min(CWND_MAX);
                    }
                }
            }
            let outstanding = self.in_flight() > 0 || (self.fin_sent && !self.fin_acked);
            self.timer = if outstanding { Some(now + self.rto) } else { None };
        } else if ack == self.una {
            if quiet && self.in_flight() > 0 && window == self.wnd {
                self.dups = self.dups.saturating_add(1);
                if self.dups == 3 && self.recover.is_none() {
                    let half = (self.in_flight() / 2).max(2 * self.mss);
                    self.ssthresh = half;
                    self.cwnd = half + 3 * self.mss;
                    self.recover = Some(self.nxt);
                    self.high_rxt = self.una;
                    self.resend(self.una, out);
                } else if self.dups > 3 && self.recover.is_some() {
                    match self.hole().filter(|_| self.sack_ok) {
                        Some(at) => self.resend(at, out),
                        None => self.cwnd = (self.cwnd + self.mss).min(CWND_MAX),
                    }
                }
            }
            self.wnd = window;
        }
        if self.wnd == 0 && self.send.len() > self.in_flight() && self.timer.is_none() {
            self.timer = Some(now + self.rto);
        }
        true
    }

    fn queue(&mut self, seq: u32, data: &[u8], fin: bool) {
        let room = self.window();
        let off = seq.wrapping_sub(self.rcv_nxt) as usize;
        if off >= room {
            return;
        }
        let n = data.len().min(room - off);
        let fin = fin && n == data.len();
        let (mut start, end) = (off, off + n);
        let mut i = 0;
        while i < self.ooo.len() && start < end {
            let (s, ref d, _) = self.ooo[i];
            let so = s.wrapping_sub(self.rcv_nxt) as usize;
            let eo = so + d.len();
            if eo <= start {
                i += 1;
                continue;
            }
            if so >= end {
                break;
            }
            if so > start && self.ooo.len() < OOO_MAX {
                let piece = data[start - off..so - off].to_vec();
                self.ooo.insert(i, (self.rcv_nxt.wrapping_add(start as u32), piece, false));
                i += 1;
            }
            start = start.max(eo);
            i += 1;
        }
        if (start < end || fin) && self.ooo.len() < OOO_MAX {
            let at = self.ooo.iter().position(|(s, _, _)| s.wrapping_sub(self.rcv_nxt) as usize > start).unwrap_or(self.ooo.len());
            let piece = data[start.min(end) - off..n].to_vec();
            self.ooo.insert(at, (self.rcv_nxt.wrapping_add(start.min(end) as u32), piece, fin));
        }
        self.recent = seq;
    }

    fn take(&mut self, data: &[u8]) -> usize {
        let take = data.len().min(self.window());
        self.recv.extend(&data[..take]);
        self.rcv_nxt = self.rcv_nxt.wrapping_add(take as u32);
        take
    }

    fn finish(&mut self, now: u64) {
        self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
        self.peer_fin = true;
        self.ooo.clear();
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

    fn drain(&mut self, now: u64) {
        while let Some(&(seq, _, _)) = self.ooo.front() {
            if self.peer_fin || lt(self.rcv_nxt, seq) {
                break;
            }
            let Some((seq, data, fin)) = self.ooo.pop_front() else { break };
            let skip = self.rcv_nxt.wrapping_sub(seq) as usize;
            if skip > data.len() {
                continue;
            }
            let take = self.take(&data[skip..]);
            if fin && skip + take == data.len() {
                self.finish(now);
            }
        }
    }

    /// Whether a new SYN with this number may take the addresses and ports of this entry:
    /// a finished connection in TIME-WAIT for a later number (RFC 9293, 3.10.7.4), a half-open
    /// one for a different number. Never a connection that is up, not even one that is closing:
    /// a single forged packet could cut it. That SYN is acknowledged (RFC 5961, 4), and a peer
    /// that really did start again answers with the reset that ends the old connection.
    fn gives_way(&self, seq: u32) -> bool {
        self.released
            && match self.state {
                State::TimeWait => lt(self.rcv_nxt, seq),
                State::SynReceived => seq.wrapping_add(1) != self.rcv_nxt,
                _ => false,
            }
    }

    fn segment(&mut self, h: &Header, payload: &[u8], now: u64, out: &mut Vec<Segment>) {
        let Header { seq, ack, flags, window, options } = *h;
        let window = if flags & SYN != 0 { window } else { window << self.snd_shift };
        if self.state == State::Closed {
            return;
        }
        self.heard = now;
        self.probes = 0;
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
                let o = Opts::parse(options);
                self.rcv_nxt = seq.wrapping_add(1);
                self.mss = o.mss.map_or(536, |m| m.clamp(64, mss_cap(&self.remote)));
                self.sack_ok = o.sack_ok;
                match o.shift {
                    Some(s) => self.snd_shift = s,
                    None => self.rcv_shift = 0,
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
                self.output(now, out, true, false);
            }
            return;
        }
        let len = payload.len() as u32 + (flags & SYN != 0) as u32 + (flags & FIN != 0) as u32;
        let in_order = seq == self.rcv_nxt;
        let overlaps = lt(seq, self.rcv_nxt) && lt(self.rcv_nxt, seq.wrapping_add(len));
        let ahead = !in_order && !overlaps && lt(self.rcv_nxt, seq) && (seq.wrapping_sub(self.rcv_nxt) as usize) < self.window();
        if !in_order && !overlaps && !ahead {
            if flags & RST == 0 {
                out.push(self.ack());
            }
            return;
        }
        if flags & RST != 0 {
            if ahead {
                out.push(self.ack());
            } else {
                self.fail(Error::Reset);
            }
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
        if self.sack_ok && !options.is_empty() {
            let o = Opts::parse(options);
            self.note_sacks(&o.sacks[..o.blocks]);
        }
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
        let receiving = matches!(self.state, State::Established | State::FinWait1 | State::FinWait2);
        if ahead {
            if len > 0 {
                if receiving && !self.peer_fin {
                    self.queue(seq, payload, flags & FIN != 0);
                }
                out.push(self.ack());
            }
            if self.state != State::TimeWait {
                self.output(now, out, false, false);
            }
            return;
        }
        let skip = self.rcv_nxt.wrapping_sub(seq) as usize;
        let data = payload.get(skip.min(payload.len())..).unwrap_or(&[]);
        let take = if receiving { self.take(data) } else { 0 };
        let mut need_ack = !data.is_empty();
        self.rcv_mss = self.rcv_mss.max(take.min(self.mss));
        let mut quick = take < self.rcv_mss || take < data.len() || !self.ooo.is_empty();
        if flags & FIN != 0 && take == data.len() && !self.peer_fin {
            self.finish(now);
            need_ack = true;
            quick = true;
        }
        if take > 0 {
            self.drain(now);
        }
        if self.state == State::TimeWait {
            if need_ack {
                out.push(self.ack());
            }
            return;
        }
        let defer = need_ack && !quick && !self.owed;
        if defer {
            self.owed = true;
        }
        self.output(now, out, need_ack && !defer, false);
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
        self.recover = None;
        self.dups = 0;
        self.sacked.clear();
        self.high_rxt = self.una;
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

#[derive(Default)]
struct Opts {
    mss: Option<usize>,
    shift: Option<u8>,
    sack_ok: bool,
    sacks: [(u32, u32); SACK_BLOCKS],
    blocks: usize,
}

impl Opts {
    fn parse(mut o: &[u8]) -> Self {
        let mut r = Opts::default();
        while let Some(&kind) = o.first() {
            match kind {
                0 => break,
                1 => o = &o[1..],
                _ => {
                    let Some(&len) = o.get(1) else { break };
                    let len = len as usize;
                    if len < 2 || len > o.len() {
                        break;
                    }
                    match (kind, len) {
                        (2, 4) => r.mss = Some(be16(o, 2) as usize),
                        (3, 3) => r.shift = Some(o[2].min(14)),
                        (4, 2) => r.sack_ok = true,
                        (5, _) => {
                            for b in o[2..len].as_chunks::<8>().0.iter().take(SACK_BLOCKS) {
                                r.sacks[r.blocks] = (be32(b, 0), be32(b, 4));
                                r.blocks += 1;
                            }
                        }
                        _ => {}
                    }
                    o = &o[len..];
                }
            }
        }
        r
    }
}

struct Listener {
    port: u16,
    id: u32,
    addr: Option<Ip6>,
    queue: VecDeque<Handle>,
    backlog: usize,
    v4: bool,
    v6: bool,
}

impl Listener {
    fn takes(&self, port: u16, dst: &Ip6) -> bool {
        self.port == port && self.addr.is_none_or(|a| a == *dst) && if super::ipv6::v4(dst).is_some() { self.v4 } else { self.v6 }
    }
}

/// A port a socket has bound and neither listens nor connects on yet. It stands beside the
/// listeners and connections, so that bind(2) can refuse the same address and port to a second one.
struct Bound {
    id: u32,
    addr: Option<Ip6>,
    port: u16,
    v4: bool,
    v6: bool,
}

pub struct Table {
    slots: Vec<Option<Tcb>>,
    generation: u32,
    listeners: Vec<Listener>,
    bounds: Vec<Bound>,
    pub out: Vec<Segment>,
    owed: bool,
    /// The last port handed out for a listener that named none.
    given: u16,
}

/// Whether two bound addresses collide: the same address, or one of them the
/// wildcard, which covers every address.
pub(crate) fn overlaps(a: Option<Ip6>, b: Option<Ip6>) -> bool {
    a.is_none() || b.is_none() || a == b
}

impl Table {
    pub const fn new() -> Self {
        Self { slots: Vec::new(), generation: 0, listeners: Vec::new(), bounds: Vec::new(), out: Vec::new(), owed: false, given: 0 }
    }

    fn free_slot(&mut self) -> Option<usize> {
        match self.slots.iter().position(Option::is_none) {
            Some(i) => Some(i),
            None if self.slots.len() < SLOTS => {
                self.slots.push(None);
                Some(self.slots.len() - 1)
            }
            None => self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| s.as_ref().filter(|t| t.released && t.state == State::TimeWait).map(|t| (i, t.deadline)))
                .min_by_key(|&(_, d)| d)
                .map(|(i, _)| i),
        }
    }

    fn port_used(&self, port: u16) -> bool {
        self.listeners.iter().any(|l| l.port == port)
            || self.bounds.iter().any(|b| b.port == port)
            || self.slots.iter().flatten().any(|t| t.lport == port)
    }

    /// Hold a port for a socket that binds, or a free one for port 0. Busy when a listener or
    /// another hold covers the address, which no option excuses, or when a connection still has
    /// the port and the socket did not ask for SO_REUSEADDR: a server that starts again finds the
    /// connections of the one before it, finished or not.
    pub fn hold(&mut self, (addr, port): (Option<Ip6>, u16), (v4, v6): (bool, bool), reuse: bool, rnd: u32) -> Result<(u16, u32), Error> {
        let port = if port == 0 {
            self.pick_port(rnd)
        } else if self.claimed(addr, port, (v4, v6), 0) || !reuse && self.connected(addr, port, (v4, v6)) {
            return Err(Error::Busy);
        } else {
            port
        };
        let id = self.number();
        self.bounds.push(Bound { id, addr, port, v4, v6 });
        Ok((port, id))
    }

    pub fn unhold(&mut self, id: u32) {
        self.bounds.retain(|b| b.id != id);
    }

    /// Whether a listener, or a hold other than `mine`, covers this address and port.
    fn claimed(&self, addr: Option<Ip6>, port: u16, (v4, v6): (bool, bool), mine: u32) -> bool {
        self.listeners.iter().any(|l| l.port == port && (l.v4 && v4 || l.v6 && v6) && overlaps(l.addr, addr))
            || self.bounds.iter().any(|b| b.id != mine && b.port == port && (b.v4 && v4 || b.v6 && v6) && overlaps(b.addr, addr))
    }

    fn connected(&self, addr: Option<Ip6>, port: u16, (v4, v6): (bool, bool)) -> bool {
        self.slots.iter().flatten().any(|t| t.lport == port && if super::ipv6::v4(&t.local).is_some() { v4 } else { v6 } && overlaps(Some(t.local), addr))
    }

    /// A number for a listener, a hold or a connection; never 0, which stands for none.
    fn number(&mut self) -> u32 {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.generation
    }

    /// A free port for a listener: a random one the first time, then always the
    /// next, so that two sockets bound one after the other never get the same.
    pub fn pick_port(&mut self, rnd: u32) -> u16 {
        loop {
            self.given = match self.given {
                0 => 49152 + (rnd % 16384) as u16,
                u16::MAX => 49152,
                p => p + 1,
            };
            if !self.port_used(self.given) {
                return self.given;
            }
        }
    }

    pub fn listens(&self, port: u16) -> bool {
        self.listeners.iter().any(|l| l.port == port)
    }

    /// Take connections on a port, or on a free one for port 0. `hold` is what the socket already
    /// holds (`hold`), or 0; the listener stands in its place from here on.
    pub fn listen(&mut self, (addr, port): (Option<Ip6>, u16), backlog: usize, rnd: u32, (v4, v6): (bool, bool), hold: u32) -> Result<(u16, u32), Error> {
        let port = if port == 0 {
            self.pick_port(rnd)
        } else if self.claimed(addr, port, (v4, v6), hold) {
            return Err(Error::Busy);
        } else {
            port
        };
        self.unhold(hold);
        let id = self.number();
        self.listeners.push(Listener { port, id, addr, queue: VecDeque::new(), backlog: backlog.clamp(1, SLOTS), v4, v6 });
        Ok((port, id))
    }

    pub fn unlisten(&mut self, id: u32, now: u64) {
        let Some(at) = self.listeners.iter().position(|l| l.id == id) else { return };
        let l = self.listeners.remove(at);
        for slot in self.slots.iter_mut() {
            if slot.as_ref().is_some_and(|t| t.listener == id && t.state == State::SynReceived) {
                *slot = None;
            }
        }
        for h in l.queue {
            self.release(h, now);
        }
    }

    pub fn accept(&mut self, id: u32) -> Option<Handle> {
        self.listeners.iter_mut().find(|l| l.id == id)?.queue.pop_front()
    }

    pub fn waiting(&self, id: u32) -> Option<bool> {
        self.listeners.iter().find(|l| l.id == id).map(|l| !l.queue.is_empty())
    }

    fn passive(&mut self, (src, sport): (Ip6, u16), (dst, dport): (Ip6, u16), h: &Header, now: u64, rnd: u32) {
        let Some(l) = self.listeners.iter().find(|l| l.takes(dport, &dst)) else { return };
        let listener = l.id;
        let waiting = |t: &Tcb| t.listener == listener && t.state == State::SynReceived;
        let half = self.slots.iter().flatten().filter(|t| waiting(t)).count();
        if l.queue.len() + half >= l.backlog {
            // A full queue drops the SYN and the other side tries again. The exception is an
            // entry that has not answered us for two rounds: it makes room for the newcomer.
            match self.slots.iter().position(|s| s.as_ref().is_some_and(|t| waiting(t) && t.tries > 1)) {
                Some(i) => self.slots[i] = None,
                None => return,
            }
        }
        let Some(idx) = self.free_slot() else { return };
        self.number();
        let iss = rnd.rotate_left(7) ^ (now as u32);
        let o = Opts::parse(h.options);
        let mut t = Tcb {
            generation: self.generation,
            listener,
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
            mss: o.mss.map_or(536, |m| m.clamp(64, mss_cap(&src))),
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
            adv: 0,
            deadline: 0,
            ooo: VecDeque::new(),
            recent: 0,
            sack_ok: o.sack_ok,
            snd_shift: o.shift.unwrap_or(0),
            rcv_shift: if o.shift.is_some() { WSCALE } else { 0 },
            recover: None,
            owed: false,
            counted: 0,
            sacked: Vec::new(),
            high_rxt: iss,
            rcv_mss: 0,
            care: Care::NONE,
            heard: now,
            probes: 0,
            moved: now,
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

    /// Connect from the port a socket is bound to. Busy when a connection from there to the same
    /// place still stands.
    pub fn connect_at(&mut self, local: Ip6, lport: u16, remote: Ip6, port: u16, now: u64, rnd: u32) -> Result<Handle, Error> {
        if self.slots.iter().flatten().any(|t| t.lport == lport && t.local == local && t.rport == port && t.remote == remote) {
            return Err(Error::Busy);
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
        self.number();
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
            adv: 0,
            deadline: 0,
            ooo: VecDeque::new(),
            recent: 0,
            sack_ok: false,
            snd_shift: 0,
            rcv_shift: WSCALE,
            recover: None,
            owed: false,
            counted: 0,
            sacked: Vec::new(),
            high_rxt: iss,
            rcv_mss: 0,
            care: Care::NONE,
            heard: now,
            probes: 0,
            moved: now,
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
            if t.send.is_empty() {
                t.moved = now;
            }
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
                    if t.send.is_empty() {
                        t.moved = now;
                    }
                    t.fin_queued = true;
                    t.output(now, &mut out, false, false);
                }
                _ => {}
            }
        }
        self.out = out;
    }

    pub fn care(&mut self, h: Handle, care: Care, now: u64) {
        if let Some(t) = self.get_mut(h) {
            if care.keep && !t.care.keep {
                t.heard = now;
            }
            t.probes = 0;
            t.care = care;
        }
    }

    /// Whether the peer has taken everything, or never will: what SO_LINGER waits for.
    pub fn settled(&self, h: Handle) -> bool {
        self.get(h).is_none_or(|t| !t.owes())
    }

    /// The most one segment of the connection carries.
    pub fn mss(&self, h: Handle) -> Option<usize> {
        self.get(h).map(|t| t.mss)
    }

    pub fn release(&mut self, h: Handle, now: u64) {
        let Some(t) = self.get_mut(h) else { return };
        t.released = true;
        let graceful = !t.care.reset && t.recv.is_empty() && t.error.is_none() && !matches!(t.state, State::SynSent | State::SynReceived);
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
        let mut at = self.slots.iter().position(|s| s.as_ref().is_some_and(|t| t.local == dst && t.lport == dport && t.remote == src && t.rport == sport));
        if flags & (SYN | ACK | RST) == SYN {
            if let Some(i) = at.filter(|&i| self.slots[i].as_ref().is_some_and(|t| t.gives_way(seq))) {
                self.slots[i] = None;
                at = None;
            }
        }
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
                self.owed |= t.owed;
                if was == State::SynReceived && t.state != State::SynReceived && t.state != State::Closed {
                    let h = Handle { idx: i, generation: t.generation };
                    if let Some(l) = self.listeners.iter_mut().find(|l| l.id == t.listener) {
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

    pub fn peek(&self, h: Handle, max: usize) -> Result<Recv, Error> {
        let t = self.get(h).ok_or(Error::Closed)?;
        if !t.recv.is_empty() {
            return Ok(Recv::Data(t.recv.iter().take(max).copied().collect()));
        }
        if let Some(e) = t.error {
            return Err(e);
        }
        Ok(if t.peer_fin || t.state == State::Closed { Recv::Eof } else { Recv::Empty })
    }

    pub fn recv_with(&mut self, h: Handle, max: usize, copy: impl FnOnce(&[u8], &[u8]) -> bool) -> Option<usize> {
        let mut out = core::mem::take(&mut self.out);
        let got = (|| {
            let t = self.get_mut(h)?;
            let n = t.recv.len().min(max);
            let (a, b) = t.recv.as_slices();
            let first = n.min(a.len());
            if n == 0 || !copy(&a[..first], &b[..n - first]) {
                return None;
            }
            t.recv.drain(..n);
            if t.window().saturating_sub(t.adv) >= t.mss && !t.peer_fin && t.state != State::Closed {
                let s = t.ack();
                out.push(s);
            }
            Some(n)
        })();
        self.out = out;
        got
    }

    pub fn poll(&self, h: Handle) -> Option<(bool, bool, bool)> {
        let t = self.get(h)?;
        let failed = t.error.is_some();
        let readable = !t.recv.is_empty() || t.peer_fin || failed || t.state == State::Closed;
        let writable = failed || (matches!(t.state, State::Established | State::CloseWait) && t.send.len() < SEND_CAP);
        Some((readable, writable && (failed || t.state != State::SynSent), failed || t.state == State::Closed))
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
            fired |= t.look_after(now, &mut out);
            if matches!(t.state, State::TimeWait | State::FinWait2) && now >= t.deadline && t.deadline != 0 {
                t.state = State::Closed;
                t.timer = None;
            }
            if t.released && t.state == State::Closed {
                *slot = None;
            }
        }
        while self.slots.last().is_some_and(Option::is_none) {
            self.slots.pop();
        }
        self.out = out;
        fired
    }

    pub fn send_owed(&mut self) {
        if !core::mem::take(&mut self.owed) {
            return;
        }
        for t in self.slots.iter_mut().flatten() {
            if t.owed {
                let s = t.ack();
                self.out.push(s);
            }
        }
    }

    #[cfg(test)]
    pub fn slots_in_use(&self) -> usize {
        self.slots.iter().flatten().count()
    }

    pub fn next_wake(&self) -> Option<u64> {
        self.slots
            .iter()
            .flatten()
            .flat_map(|t| [t.timer, matches!(t.state, State::TimeWait | State::FinWait2).then_some(t.deadline), t.care_at()])
            .flatten()
            .min()
    }
}
