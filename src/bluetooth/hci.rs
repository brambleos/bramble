use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

pub const COMMAND: u8 = 0x01;
pub const ACL: u8 = 0x02;
pub const EVENT: u8 = 0x04;

pub const INQUIRY: u16 = 0x0401;
pub const INQUIRY_CANCEL: u16 = 0x0402;
pub const CREATE_CONNECTION: u16 = 0x0405;
pub const DISCONNECT: u16 = 0x0406;
pub const ACCEPT_CONNECTION: u16 = 0x0409;
pub const REJECT_CONNECTION: u16 = 0x040A;
pub const LINK_KEY_REPLY: u16 = 0x040B;
pub const LINK_KEY_NEGATIVE: u16 = 0x040C;
pub const PIN_CODE_REPLY: u16 = 0x040D;
pub const PIN_CODE_NEGATIVE: u16 = 0x040E;
pub const AUTHENTICATION_REQUESTED: u16 = 0x0411;
pub const SET_ENCRYPTION: u16 = 0x0413;
pub const REMOTE_NAME_REQUEST: u16 = 0x0419;
pub const REMOTE_NAME_CANCEL: u16 = 0x041A;
pub const IO_CAPABILITY_REPLY: u16 = 0x042B;
pub const USER_CONFIRM_REPLY: u16 = 0x042C;
pub const USER_CONFIRM_NEGATIVE: u16 = 0x042D;
pub const USER_PASSKEY_REPLY: u16 = 0x042E;
pub const USER_PASSKEY_NEGATIVE: u16 = 0x042F;
pub const IO_CAPABILITY_NEGATIVE: u16 = 0x0434;
pub const WRITE_LINK_POLICY_DEFAULT: u16 = 0x080F;
pub const SET_EVENT_MASK: u16 = 0x0C01;
pub const RESET: u16 = 0x0C03;
pub const WRITE_LOCAL_NAME: u16 = 0x0C13;
pub const READ_LOCAL_NAME: u16 = 0x0C14;
pub const WRITE_SCAN_ENABLE: u16 = 0x0C1A;
pub const WRITE_CLASS_OF_DEVICE: u16 = 0x0C24;
pub const WRITE_INQUIRY_MODE: u16 = 0x0C45;
pub const WRITE_SIMPLE_PAIRING_MODE: u16 = 0x0C56;
pub const WRITE_LE_HOST_SUPPORT: u16 = 0x0C6D;
pub const READ_LOCAL_VERSION: u16 = 0x1001;
pub const READ_BUFFER_SIZE: u16 = 0x1005;
pub const READ_BD_ADDR: u16 = 0x1009;
pub const LE_SET_EVENT_MASK: u16 = 0x2001;
pub const LE_READ_BUFFER_SIZE: u16 = 0x2002;
pub const LE_SET_SCAN_PARAMETERS: u16 = 0x200B;
pub const LE_SET_SCAN_ENABLE: u16 = 0x200C;
pub const LE_CREATE_CONNECTION: u16 = 0x200D;
pub const LE_CREATE_CONNECTION_CANCEL: u16 = 0x200E;
pub const LE_CONNECTION_UPDATE: u16 = 0x2013;
pub const LE_RAND: u16 = 0x2018;
pub const LE_START_ENCRYPTION: u16 = 0x2019;
pub const LE_LTK_NEGATIVE: u16 = 0x201B;
pub const BCM_DOWNLOAD_MINIDRIVER: u16 = 0xFC2E;
pub const BCM_LAUNCH_RAM: u16 = 0xFC4E;

pub const EV_INQUIRY_COMPLETE: u8 = 0x01;
pub const EV_INQUIRY_RESULT: u8 = 0x02;
pub const EV_CONNECTION_COMPLETE: u8 = 0x03;
pub const EV_CONNECTION_REQUEST: u8 = 0x04;
pub const EV_DISCONNECTION_COMPLETE: u8 = 0x05;
pub const EV_AUTH_COMPLETE: u8 = 0x06;
pub const EV_REMOTE_NAME: u8 = 0x07;
pub const EV_ENCRYPTION_CHANGE: u8 = 0x08;
pub const EV_COMMAND_COMPLETE: u8 = 0x0E;
pub const EV_COMMAND_STATUS: u8 = 0x0F;
pub const EV_HARDWARE_ERROR: u8 = 0x10;
pub const EV_ROLE_CHANGE: u8 = 0x12;
pub const EV_COMPLETED_PACKETS: u8 = 0x13;
pub const EV_PIN_REQUEST: u8 = 0x16;
pub const EV_LINK_KEY_REQUEST: u8 = 0x17;
pub const EV_LINK_KEY_NOTIFICATION: u8 = 0x18;
pub const EV_BUFFER_OVERFLOW: u8 = 0x1A;
pub const EV_INQUIRY_RESULT_RSSI: u8 = 0x22;
pub const EV_EXTENDED_INQUIRY: u8 = 0x2F;
pub const EV_KEY_REFRESH: u8 = 0x30;
pub const EV_IO_CAPABILITY_REQUEST: u8 = 0x31;
pub const EV_IO_CAPABILITY_RESPONSE: u8 = 0x32;
pub const EV_USER_CONFIRM_REQUEST: u8 = 0x33;
pub const EV_USER_PASSKEY_REQUEST: u8 = 0x34;
pub const EV_SIMPLE_PAIRING_COMPLETE: u8 = 0x36;
pub const EV_USER_PASSKEY_NOTIFICATION: u8 = 0x3B;
pub const EV_LE_META: u8 = 0x3E;

pub const LE_CONNECTION_COMPLETE: u8 = 0x01;
pub const LE_ADVERTISING_REPORT: u8 = 0x02;
pub const LE_CONNECTION_UPDATE_COMPLETE: u8 = 0x03;
pub const LE_LTK_REQUEST: u8 = 0x05;

pub const GIAC: [u8; 3] = [0x33, 0x8B, 0x9E];

pub fn event_mask() -> [u8; 8] {
    let codes = [
        EV_INQUIRY_COMPLETE,
        EV_INQUIRY_RESULT,
        EV_CONNECTION_COMPLETE,
        EV_CONNECTION_REQUEST,
        EV_DISCONNECTION_COMPLETE,
        EV_AUTH_COMPLETE,
        EV_REMOTE_NAME,
        EV_ENCRYPTION_CHANGE,
        EV_HARDWARE_ERROR,
        EV_ROLE_CHANGE,
        EV_PIN_REQUEST,
        EV_LINK_KEY_REQUEST,
        EV_LINK_KEY_NOTIFICATION,
        EV_BUFFER_OVERFLOW,
        EV_INQUIRY_RESULT_RSSI,
        EV_EXTENDED_INQUIRY,
        EV_KEY_REFRESH,
        EV_IO_CAPABILITY_REQUEST,
        EV_IO_CAPABILITY_RESPONSE,
        EV_USER_CONFIRM_REQUEST,
        EV_USER_PASSKEY_REQUEST,
        EV_SIMPLE_PAIRING_COMPLETE,
        EV_USER_PASSKEY_NOTIFICATION,
        EV_LE_META,
    ];
    codes.iter().fold(0u64, |m, &c| m | 1 << (c - 1)).to_le_bytes()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Debug)]
pub struct Addr(pub [u8; 6]);

impl Addr {
    pub fn from_wire(b: &[u8]) -> Option<Addr> {
        let b: [u8; 6] = b.get(..6)?.try_into().ok()?;
        Some(Addr(core::array::from_fn(|i| b[5 - i])))
    }

    pub fn wire(&self) -> [u8; 6] {
        core::array::from_fn(|i| self.0[5 - i])
    }

    pub fn parse(s: &str) -> Option<Addr> {
        let mut out = [0u8; 6];
        let mut parts = s.trim().split([':', '-']);
        for b in out.iter_mut() {
            *b = u8::from_str_radix(parts.next()?, 16).ok()?;
        }
        parts.next().is_none().then_some(Addr(out))
    }
}

impl fmt::Display for Addr {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let b = self.0;
        write!(f, "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", b[0], b[1], b[2], b[3], b[4], b[5])
    }
}

pub fn command(op: u16, params: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(4 + params.len());
    p.push(COMMAND);
    p.extend_from_slice(&op.to_le_bytes());
    p.push(params.len() as u8);
    p.extend_from_slice(params);
    p
}

pub fn acl(handle: u16, start: bool, le: bool, data: &[u8]) -> Vec<u8> {
    let pb: u16 = match (start, le) {
        (false, _) => 0b01,
        (true, true) => 0b00,
        (true, false) => 0b10,
    };
    let mut p = Vec::with_capacity(5 + data.len());
    p.push(ACL);
    p.extend_from_slice(&(handle & 0x0FFF | pb << 12).to_le_bytes());
    p.extend_from_slice(&(data.len() as u16).to_le_bytes());
    p.extend_from_slice(data);
    p
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub addr: Addr,
    pub class: u32,
    pub mode: u8,
    pub rssi: Option<i8>,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Advert {
    pub kind: u8,
    pub random: bool,
    pub addr: Addr,
    pub data: Vec<u8>,
    pub rssi: i8,
}

#[derive(Debug, PartialEq)]
pub enum Event<'a> {
    CommandComplete { op: u16, ret: &'a [u8] },
    CommandStatus { op: u16, status: u8 },
    Inquiry(Vec<Found>),
    InquiryComplete,
    Connected { status: u8, handle: u16, addr: Addr, encrypted: bool },
    ConnectRequest { addr: Addr, class: u32, link: u8 },
    Disconnected { status: u8, handle: u16, reason: u8 },
    AuthComplete { status: u8, handle: u16 },
    RemoteName { status: u8, addr: Addr, name: String },
    Encryption { status: u8, handle: u16, on: bool },
    Completed(Vec<(u16, u16)>),
    PinRequest(Addr),
    LinkKeyRequest(Addr),
    LinkKey { addr: Addr, key: [u8; 16], kind: u8 },
    IoRequest(Addr),
    IoResponse { addr: Addr, io: u8, auth: u8 },
    ConfirmRequest { addr: Addr, value: u32 },
    PasskeyRequest(Addr),
    PasskeyNotify { addr: Addr, value: u32 },
    PairingComplete { status: u8, addr: Addr },
    KeyRefresh { status: u8, handle: u16 },
    LeConnected { status: u8, handle: u16, central: bool, random: bool, addr: Addr, interval: u16 },
    LeAdverts(Vec<Advert>),
    LeUpdated { status: u8, handle: u16, interval: u16 },
    LeLtkRequest { handle: u16 },
    HardwareError(u8),
    Other(u8),
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

fn le24(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes([*b.get(at)?, *b.get(at + 1)?, *b.get(at + 2)?, 0]))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

pub fn text(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().chars().filter(|c| !c.is_control()).collect()
}

pub fn ad_fields(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut at = 0;
    core::iter::from_fn(move || {
        let len = *data.get(at)? as usize;
        if len == 0 {
            at = data.len();
            return None;
        }
        let field = data.get(at + 1..at + 1 + len)?;
        at += 1 + len;
        Some((field[0], &field[1..]))
    })
}

pub fn ad_name(data: &[u8]) -> Option<String> {
    let mut short = None;
    for (kind, v) in ad_fields(data) {
        match kind {
            0x09 => return Some(text(v)).filter(|s| !s.is_empty()),
            0x08 => short = Some(text(v)).filter(|s| !s.is_empty()),
            _ => {}
        }
    }
    short
}

pub fn ad_appearance(data: &[u8]) -> Option<u16> {
    ad_fields(data).find(|(k, v)| *k == 0x19 && v.len() >= 2).map(|(_, v)| u16::from_le_bytes([v[0], v[1]]))
}

pub fn ad_has_uuid16(data: &[u8], uuid: u16) -> bool {
    ad_fields(data).any(|(k, v)| (k == 0x02 || k == 0x03) && v.as_chunks::<2>().0.iter().any(|c| u16::from_le_bytes(*c) == uuid))
}

fn found(addr: Addr, class: u32, mode: u8, rssi: Option<i8>, eir: &[u8]) -> Found {
    Found { addr, class, mode, rssi, name: ad_name(eir) }
}

fn inquiry(code: u8, p: &[u8]) -> Option<Vec<Found>> {
    let n = *p.first()? as usize;
    let mut out = Vec::new();
    match code {
        EV_EXTENDED_INQUIRY => {
            let addr = Addr::from_wire(p.get(1..7)?)?;
            let class = le24(p, 9)?;
            let rssi = *p.get(14)? as i8;
            out.push(found(addr, class, *p.get(7)?, Some(rssi), p.get(15..).unwrap_or(&[])));
        }
        EV_INQUIRY_RESULT_RSSI => {
            for i in 0..n {
                let addr = Addr::from_wire(p.get(1 + 6 * i..)?)?;
                let class = le24(p, 1 + 8 * n + 3 * i)?;
                let rssi = *p.get(1 + 13 * n + i)? as i8;
                out.push(found(addr, class, *p.get(1 + 6 * n + i)?, Some(rssi), &[]));
            }
        }
        _ => {
            for i in 0..n {
                let addr = Addr::from_wire(p.get(1 + 6 * i..)?)?;
                let class = le24(p, 1 + 9 * n + 3 * i)?;
                out.push(found(addr, class, *p.get(1 + 6 * n + i)?, None, &[]));
            }
        }
    }
    Some(out)
}

fn adverts(p: &[u8]) -> Option<Vec<Advert>> {
    let n = *p.first()? as usize;
    let mut at = 1;
    let mut out = Vec::new();
    for _ in 0..n {
        let kind = *p.get(at)?;
        let random = *p.get(at + 1)? & 1 != 0;
        let addr = Addr::from_wire(p.get(at + 2..)?)?;
        let len = *p.get(at + 8)? as usize;
        let data = p.get(at + 9..at + 9 + len)?.to_vec();
        let rssi = *p.get(at + 9 + len)? as i8;
        at += 10 + len;
        out.push(Advert { kind, random, addr, data, rssi });
    }
    Some(out)
}

fn le_meta(p: &[u8]) -> Option<Event<'_>> {
    let sub = *p.first()?;
    let p = &p[1..];
    Some(match sub {
        LE_CONNECTION_COMPLETE => Event::LeConnected {
            status: *p.first()?,
            handle: le16(p, 1)? & 0x0FFF,
            central: *p.get(3)? == 0,
            random: *p.get(4)? & 1 != 0,
            addr: Addr::from_wire(p.get(5..)?)?,
            interval: le16(p, 11)?,
        },
        LE_ADVERTISING_REPORT => Event::LeAdverts(adverts(p)?),
        LE_CONNECTION_UPDATE_COMPLETE => Event::LeUpdated { status: *p.first()?, handle: le16(p, 1)? & 0x0FFF, interval: le16(p, 3)? },
        LE_LTK_REQUEST => Event::LeLtkRequest { handle: le16(p, 0)? & 0x0FFF },
        _ => Event::Other(EV_LE_META),
    })
}

pub fn parse_event(packet: &[u8]) -> Option<Event<'_>> {
    let code = *packet.first()?;
    let len = *packet.get(1)? as usize;
    let p = packet.get(2..2 + len)?;
    let addr = |at: usize| Addr::from_wire(p.get(at..)?);
    Some(match code {
        EV_COMMAND_COMPLETE => Event::CommandComplete { op: le16(p, 1)?, ret: p.get(3..)? },
        EV_COMMAND_STATUS => Event::CommandStatus { op: le16(p, 2)?, status: *p.first()? },
        EV_INQUIRY_RESULT | EV_INQUIRY_RESULT_RSSI | EV_EXTENDED_INQUIRY => Event::Inquiry(inquiry(code, p)?),
        EV_INQUIRY_COMPLETE => Event::InquiryComplete,
        EV_CONNECTION_COMPLETE => Event::Connected { status: *p.first()?, handle: le16(p, 1)? & 0x0FFF, addr: addr(3)?, encrypted: *p.get(10)? != 0 },
        EV_CONNECTION_REQUEST => Event::ConnectRequest { addr: addr(0)?, class: le24(p, 6)?, link: *p.get(9)? },
        EV_DISCONNECTION_COMPLETE => Event::Disconnected { status: *p.first()?, handle: le16(p, 1)? & 0x0FFF, reason: *p.get(3)? },
        EV_AUTH_COMPLETE => Event::AuthComplete { status: *p.first()?, handle: le16(p, 1)? & 0x0FFF },
        EV_REMOTE_NAME => Event::RemoteName { status: *p.first()?, addr: addr(1)?, name: text(p.get(7..).unwrap_or(&[])) },
        EV_ENCRYPTION_CHANGE => Event::Encryption { status: *p.first()?, handle: le16(p, 1)? & 0x0FFF, on: *p.get(3)? != 0 },
        EV_COMPLETED_PACKETS => {
            let n = *p.first()? as usize;
            let mut v = Vec::new();
            for i in 0..n {
                v.push((le16(p, 1 + 4 * i)? & 0x0FFF, le16(p, 3 + 4 * i)?));
            }
            Event::Completed(v)
        }
        EV_PIN_REQUEST => Event::PinRequest(addr(0)?),
        EV_LINK_KEY_REQUEST => Event::LinkKeyRequest(addr(0)?),
        EV_LINK_KEY_NOTIFICATION => Event::LinkKey { addr: addr(0)?, key: p.get(6..22)?.try_into().ok()?, kind: *p.get(22)? },
        EV_IO_CAPABILITY_REQUEST => Event::IoRequest(addr(0)?),
        EV_IO_CAPABILITY_RESPONSE => Event::IoResponse { addr: addr(0)?, io: *p.get(6)?, auth: *p.get(8)? },
        EV_USER_CONFIRM_REQUEST => Event::ConfirmRequest { addr: addr(0)?, value: le32(p, 6)? },
        EV_USER_PASSKEY_REQUEST => Event::PasskeyRequest(addr(0)?),
        EV_USER_PASSKEY_NOTIFICATION => Event::PasskeyNotify { addr: addr(0)?, value: le32(p, 6)? },
        EV_SIMPLE_PAIRING_COMPLETE => Event::PairingComplete { status: *p.first()?, addr: addr(1)? },
        EV_KEY_REFRESH => Event::KeyRefresh { status: *p.first()?, handle: le16(p, 1)? & 0x0FFF },
        EV_LE_META => le_meta(p)?,
        EV_HARDWARE_ERROR => Event::HardwareError(*p.first()?),
        other => Event::Other(other),
    })
}

pub const ACL_MAX: usize = 1100;

#[derive(Default)]
pub struct Framer {
    buf: Vec<u8>,
    pub dropped: usize,
}

impl Framer {
    fn total(&self) -> Option<usize> {
        let b = &self.buf;
        match *b.first()? {
            EVENT if b.len() >= 3 => Some(3 + b[2] as usize),
            ACL if b.len() >= 5 => Some(5 + u16::from_le_bytes([b[3], b[4]]) as usize),
            _ => None,
        }
    }

    pub fn push(&mut self, data: &[u8], out: &mut Vec<Vec<u8>>) {
        for &b in data {
            if self.buf.is_empty() && b != EVENT && b != ACL {
                self.dropped += 1;
                continue;
            }
            self.buf.push(b);
            match self.total() {
                Some(n) if n > ACL_MAX + 5 => {
                    self.dropped += self.buf.len();
                    self.buf.clear();
                }
                Some(n) if self.buf.len() >= n => out.push(core::mem::take(&mut self.buf)),
                _ => {}
            }
        }
    }

    #[allow(dead_code)]
    pub fn idle(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn reset(&mut self) {
        self.buf.clear();
    }
}

pub fn patch_records(data: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let op = le16(data, at)?;
        let len = *data.get(at + 2)? as usize;
        out.push((op, data.get(at + 3..at + 3 + len)?));
        at += 3 + len;
    }
    (!out.is_empty() && out.iter().all(|(op, _)| op >> 10 == 0x3F)).then_some(out)
}

pub fn status_text(status: u8) -> &'static str {
    match status {
        0x00 => "success",
        0x02 => "unknown connection",
        0x04 => "page timeout (the device did not answer)",
        0x05 => "authentication failure",
        0x06 => "PIN or key missing",
        0x08 => "connection timeout",
        0x09 => "too many connections",
        0x0B => "connection already exists",
        0x0C => "command disallowed",
        0x0D..=0x0F => "connection rejected",
        0x10 => "connection accept timeout",
        0x12 => "invalid parameters",
        0x13 => "the device disconnected",
        0x14 => "the device is low on resources",
        0x15 => "the device is powering off",
        0x16 => "disconnected by this computer",
        0x18 => "pairing not allowed",
        0x22 | 0x28 => "the link timed out",
        0x29 => "pairing with unit key not supported",
        0x3B => "unacceptable connection parameters",
        0x3D => "the connection failed (MIC failure)",
        0x3E => "the connection could not be established",
        _ => "error",
    }
}
