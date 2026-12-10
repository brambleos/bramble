use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

pub const CID_SIGNALLING: u16 = 0x0001;
pub const CID_ATT: u16 = 0x0004;
pub const CID_LE_SIGNALLING: u16 = 0x0005;
pub const CID_SMP: u16 = 0x0006;
pub const CID_DYNAMIC: u16 = 0x0040;

pub const PSM_HID_CONTROL: u16 = 0x0011;
pub const PSM_HID_INTERRUPT: u16 = 0x0013;

pub const REJECT: u8 = 0x01;
pub const CONNECTION_REQUEST: u8 = 0x02;
pub const CONNECTION_RESPONSE: u8 = 0x03;
pub const CONFIGURE_REQUEST: u8 = 0x04;
pub const CONFIGURE_RESPONSE: u8 = 0x05;
pub const DISCONNECTION_REQUEST: u8 = 0x06;
pub const DISCONNECTION_RESPONSE: u8 = 0x07;
pub const ECHO_REQUEST: u8 = 0x08;
pub const ECHO_RESPONSE: u8 = 0x09;
pub const INFORMATION_REQUEST: u8 = 0x0A;
pub const INFORMATION_RESPONSE: u8 = 0x0B;
pub const PARAMETER_UPDATE_REQUEST: u8 = 0x12;
pub const PARAMETER_UPDATE_RESPONSE: u8 = 0x13;

pub const RESULT_SUCCESS: u16 = 0x0000;
pub const RESULT_PENDING: u16 = 0x0001;
pub const RESULT_NO_PSM: u16 = 0x0002;

pub const OPTION_MTU: u8 = 0x01;
pub const MTU: u16 = 672;

pub fn frame(cid: u16, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(4 + payload.len());
    f.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    f.extend_from_slice(&cid.to_le_bytes());
    f.extend_from_slice(payload);
    f
}

pub fn unframe(pdu: &[u8]) -> Option<(u16, &[u8])> {
    let len = u16::from_le_bytes([*pdu.first()?, *pdu.get(1)?]) as usize;
    let cid = u16::from_le_bytes([*pdu.get(2)?, *pdu.get(3)?]);
    Some((cid, pdu.get(4..4 + len)?))
}

pub fn fragments(pdu: &[u8], size: usize) -> Vec<&[u8]> {
    if pdu.is_empty() {
        return vec![pdu];
    }
    pdu.chunks(size.max(1)).collect()
}

#[derive(Default)]
pub struct Reassembly {
    parts: BTreeMap<u16, Vec<u8>>,
}

pub fn acl_header(packet: &[u8]) -> Option<(u16, bool, &[u8])> {
    let h = u16::from_le_bytes([*packet.first()?, *packet.get(1)?]);
    let len = u16::from_le_bytes([*packet.get(2)?, *packet.get(3)?]) as usize;
    Some((h & 0x0FFF, (h >> 12) & 3 != 0b01, packet.get(4..4 + len)?))
}

impl Reassembly {
    pub fn push(&mut self, packet: &[u8]) -> Option<(u16, Vec<u8>)> {
        let (handle, start, data) = acl_header(packet)?;
        let buf = self.parts.entry(handle).or_default();
        if start {
            buf.clear();
        } else if buf.is_empty() {
            return None;
        }
        buf.extend_from_slice(data);
        if buf.len() < 4 {
            return None;
        }
        let want = 4 + u16::from_le_bytes([buf[0], buf[1]]) as usize;
        if buf.len() < want {
            return None;
        }
        let mut pdu = core::mem::take(buf);
        pdu.truncate(want);
        Some((handle, pdu))
    }

    pub fn drop_handle(&mut self, handle: u16) {
        self.parts.remove(&handle);
    }
}

#[derive(Debug, PartialEq, Clone)]
pub struct Command<'a> {
    pub code: u8,
    pub id: u8,
    pub data: &'a [u8],
}

pub fn commands(payload: &[u8]) -> Vec<Command<'_>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 4 <= payload.len() {
        let len = u16::from_le_bytes([payload[at + 2], payload[at + 3]]) as usize;
        let Some(data) = payload.get(at + 4..at + 4 + len) else { break };
        out.push(Command { code: payload[at], id: payload[at + 1], data });
        at += 4 + len;
    }
    out
}

pub fn command(code: u8, id: u8, data: &[u8]) -> Vec<u8> {
    let mut c = vec![code, id];
    c.extend_from_slice(&(data.len() as u16).to_le_bytes());
    c.extend_from_slice(data);
    c
}

pub fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b.get(at).copied().unwrap_or(0), b.get(at + 1).copied().unwrap_or(0)])
}

pub fn words(w: &[u16]) -> Vec<u8> {
    w.iter().flat_map(|v| v.to_le_bytes()).collect()
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ChannelState {
    Connecting,
    Config { ours: bool, theirs: bool },
    Open,
    Closing,
}

#[derive(Clone, Debug)]
pub struct Channel {
    pub handle: u16,
    pub psm: u16,
    pub local: u16,
    pub remote: u16,
    pub state: ChannelState,
    pub mtu: u16,
}

#[derive(Debug, PartialEq)]
pub enum Signal {
    Send(u16, Vec<u8>),
    Opened(u16, u16),
    Closed(u16, u16),
    ParamUpdate(u16, [u16; 4]),
}

#[derive(Default)]
pub struct Signalling {
    pub channels: Vec<Channel>,
    next_id: u8,
    next_cid: u16,
}

fn config_options(data: &[u8]) -> Option<u16> {
    let mut at = 0;
    let mut mtu = None;
    while at + 2 <= data.len() {
        let kind = data[at] & 0x7F;
        let len = data[at + 1] as usize;
        if kind == OPTION_MTU && len == 2 {
            mtu = Some(u16_at(data, at + 2));
        }
        at += 2 + len;
    }
    mtu
}

impl Signalling {
    fn id(&mut self) -> u8 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    fn cid(&mut self) -> u16 {
        loop {
            self.next_cid = self.next_cid.wrapping_add(1).max(CID_DYNAMIC);
            let c = self.next_cid;
            if !self.channels.iter().any(|ch| ch.local == c) {
                return c;
            }
        }
    }

    pub fn open(&mut self, handle: u16, psm: u16) -> Signal {
        let local = self.cid();
        self.channels.push(Channel { handle, psm, local, remote: 0, state: ChannelState::Connecting, mtu: MTU });
        let id = self.id();
        Signal::Send(handle, command(CONNECTION_REQUEST, id, &words(&[psm, local])))
    }

    pub fn find(&self, handle: u16, psm: u16) -> Option<&Channel> {
        self.channels.iter().find(|c| c.handle == handle && c.psm == psm)
    }

    pub fn by_local(&self, handle: u16, local: u16) -> Option<&Channel> {
        self.channels.iter().find(|c| c.handle == handle && c.local == local)
    }

    pub fn is_open(&self, handle: u16, psm: u16) -> bool {
        self.find(handle, psm).is_some_and(|c| c.state == ChannelState::Open)
    }

    pub fn close_link(&mut self, handle: u16) {
        self.channels.retain(|c| c.handle != handle);
    }

    pub fn close(&mut self, handle: u16, psm: u16) -> Option<Signal> {
        let id = self.id();
        let ch = self.channels.iter_mut().find(|c| c.handle == handle && c.psm == psm)?;
        ch.state = ChannelState::Closing;
        Some(Signal::Send(handle, command(DISCONNECTION_REQUEST, id, &words(&[ch.remote, ch.local]))))
    }

    fn configured(&mut self, handle: u16, local: u16, out: &mut Vec<Signal>) {
        if let Some(ch) = self.channels.iter_mut().find(|c| c.handle == handle && c.local == local)
            && ch.state == (ChannelState::Config { ours: true, theirs: true })
        {
            ch.state = ChannelState::Open;
            out.push(Signal::Opened(handle, ch.psm));
        }
    }

    fn send_config(&mut self, handle: u16, local: u16, out: &mut Vec<Signal>) {
        let id = self.id();
        if let Some(ch) = self.channels.iter().find(|c| c.handle == handle && c.local == local) {
            let mut data = words(&[ch.remote, 0]);
            data.extend_from_slice(&[OPTION_MTU, 2]);
            data.extend_from_slice(&MTU.to_le_bytes());
            out.push(Signal::Send(handle, command(CONFIGURE_REQUEST, id, &data)));
        }
    }

    pub fn on_signal(&mut self, handle: u16, payload: &[u8], accept: impl Fn(u16) -> bool) -> Vec<Signal> {
        let mut out = Vec::new();
        for c in commands(payload) {
            let d = c.data;
            match c.code {
                CONNECTION_REQUEST => {
                    let (psm, scid) = (u16_at(d, 0), u16_at(d, 2));
                    if !accept(psm) {
                        out.push(Signal::Send(handle, command(CONNECTION_RESPONSE, c.id, &words(&[0, scid, RESULT_NO_PSM, 0]))));
                        continue;
                    }
                    self.channels.retain(|ch| !(ch.handle == handle && ch.psm == psm));
                    let local = self.cid();
                    self.channels.push(Channel { handle, psm, local, remote: scid, state: ChannelState::Config { ours: false, theirs: false }, mtu: MTU });
                    out.push(Signal::Send(handle, command(CONNECTION_RESPONSE, c.id, &words(&[local, scid, RESULT_SUCCESS, 0]))));
                    self.send_config(handle, local, &mut out);
                }
                CONNECTION_RESPONSE => {
                    let (dcid, scid, result) = (u16_at(d, 0), u16_at(d, 2), u16_at(d, 4));
                    if result == RESULT_PENDING {
                        continue;
                    }
                    let Some(ch) = self.channels.iter_mut().find(|ch| ch.handle == handle && ch.local == scid) else { continue };
                    if result != RESULT_SUCCESS {
                        let psm = ch.psm;
                        self.channels.retain(|ch| !(ch.handle == handle && ch.local == scid));
                        out.push(Signal::Closed(handle, psm));
                        continue;
                    }
                    ch.remote = dcid;
                    ch.state = ChannelState::Config { ours: false, theirs: false };
                    self.send_config(handle, scid, &mut out);
                }
                CONFIGURE_REQUEST => {
                    let (dcid, flags) = (u16_at(d, 0), u16_at(d, 2));
                    let Some(ch) = self.channels.iter_mut().find(|ch| ch.handle == handle && ch.local == dcid) else {
                        out.push(Signal::Send(handle, command(REJECT, c.id, &words(&[0x0002, dcid, 0]))));
                        continue;
                    };
                    if let Some(mtu) = config_options(d.get(4..).unwrap_or(&[])) {
                        ch.mtu = mtu.max(48);
                    }
                    let remote = ch.remote;
                    out.push(Signal::Send(handle, command(CONFIGURE_RESPONSE, c.id, &words(&[remote, flags & 1, RESULT_SUCCESS]))));
                    if flags & 1 == 0
                        && let ChannelState::Config { ours, .. } = ch.state
                    {
                        ch.state = ChannelState::Config { ours, theirs: true };
                        self.configured(handle, dcid, &mut out);
                    }
                }
                CONFIGURE_RESPONSE => {
                    let (scid, result) = (u16_at(d, 0), u16_at(d, 4));
                    let Some(ch) = self.channels.iter_mut().find(|ch| ch.handle == handle && ch.local == scid) else { continue };
                    if result != RESULT_SUCCESS {
                        let psm = ch.psm;
                        out.extend(self.close(handle, psm));
                        out.push(Signal::Closed(handle, psm));
                        continue;
                    }
                    if let ChannelState::Config { theirs, .. } = ch.state {
                        ch.state = ChannelState::Config { ours: true, theirs };
                        self.configured(handle, scid, &mut out);
                    }
                }
                DISCONNECTION_REQUEST => {
                    let (dcid, scid) = (u16_at(d, 0), u16_at(d, 2));
                    out.push(Signal::Send(handle, command(DISCONNECTION_RESPONSE, c.id, &words(&[dcid, scid]))));
                    if let Some(i) = self.channels.iter().position(|ch| ch.handle == handle && ch.local == dcid) {
                        out.push(Signal::Closed(handle, self.channels.remove(i).psm));
                    }
                }
                DISCONNECTION_RESPONSE => {
                    let scid = u16_at(d, 2);
                    if let Some(i) = self.channels.iter().position(|ch| ch.handle == handle && ch.local == scid) {
                        out.push(Signal::Closed(handle, self.channels.remove(i).psm));
                    }
                }
                ECHO_REQUEST => out.push(Signal::Send(handle, command(ECHO_RESPONSE, c.id, d))),
                INFORMATION_REQUEST => {
                    let kind = u16_at(d, 0);
                    let reply = match kind {
                        0x0002 => {
                            let mut r = words(&[kind, 0]);
                            r.extend_from_slice(&[0, 0, 0, 0]);
                            r
                        }
                        0x0003 => {
                            let mut r = words(&[kind, 0]);
                            r.extend_from_slice(&[0x02, 0, 0, 0, 0, 0, 0, 0]);
                            r
                        }
                        _ => words(&[kind, 1]),
                    };
                    out.push(Signal::Send(handle, command(INFORMATION_RESPONSE, c.id, &reply)));
                }
                REJECT | ECHO_RESPONSE | INFORMATION_RESPONSE => {}
                _ => out.push(Signal::Send(handle, command(REJECT, c.id, &[0, 0]))),
            }
        }
        out
    }

    pub fn on_le_signal(&mut self, handle: u16, payload: &[u8]) -> Vec<Signal> {
        let mut out = Vec::new();
        for c in commands(payload) {
            match c.code {
                PARAMETER_UPDATE_REQUEST if c.data.len() >= 8 => {
                    let p = [u16_at(c.data, 0), u16_at(c.data, 2), u16_at(c.data, 4), u16_at(c.data, 6)];
                    let ok = p[0] >= 6 && p[0] <= p[1] && p[1] <= 3200 && p[2] < 500 && (10..=3200).contains(&p[3]);
                    out.push(Signal::Send(handle, command(PARAMETER_UPDATE_RESPONSE, c.id, &words(&[!ok as u16]))));
                    if ok {
                        out.push(Signal::ParamUpdate(handle, p));
                    }
                }
                REJECT | PARAMETER_UPDATE_RESPONSE => {}
                _ => out.push(Signal::Send(handle, command(REJECT, c.id, &[0, 0]))),
            }
        }
        out
    }
}
