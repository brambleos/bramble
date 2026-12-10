use alloc::vec;
use alloc::vec::Vec;

pub const ERROR_RESPONSE: u8 = 0x01;
pub const EXCHANGE_MTU_REQUEST: u8 = 0x02;
pub const EXCHANGE_MTU_RESPONSE: u8 = 0x03;
pub const FIND_INFORMATION_REQUEST: u8 = 0x04;
pub const FIND_INFORMATION_RESPONSE: u8 = 0x05;
pub const READ_BY_TYPE_REQUEST: u8 = 0x08;
pub const READ_BY_TYPE_RESPONSE: u8 = 0x09;
pub const READ_REQUEST: u8 = 0x0A;
pub const READ_RESPONSE: u8 = 0x0B;
pub const READ_BLOB_REQUEST: u8 = 0x0C;
pub const READ_BLOB_RESPONSE: u8 = 0x0D;
pub const READ_BY_GROUP_TYPE_REQUEST: u8 = 0x10;
pub const READ_BY_GROUP_TYPE_RESPONSE: u8 = 0x11;
pub const WRITE_REQUEST: u8 = 0x12;
pub const WRITE_RESPONSE: u8 = 0x13;
pub const HANDLE_VALUE_NOTIFICATION: u8 = 0x1B;
pub const HANDLE_VALUE_INDICATION: u8 = 0x1D;
pub const HANDLE_VALUE_CONFIRMATION: u8 = 0x1E;
pub const WRITE_COMMAND: u8 = 0x52;

pub const ERR_NOT_SUPPORTED: u8 = 0x06;
pub const ERR_NOT_FOUND: u8 = 0x0A;
pub const ERR_ATTRIBUTE_NOT_LONG: u8 = 0x0B;
pub const ERR_INSUFFICIENT_AUTHENTICATION: u8 = 0x05;
pub const ERR_INSUFFICIENT_ENCRYPTION: u8 = 0x0F;

pub const PRIMARY_SERVICE: u16 = 0x2800;
pub const CHARACTERISTIC: u16 = 0x2803;
pub const CCCD: u16 = 0x2902;
pub const REPORT_REFERENCE: u16 = 0x2908;
pub const HID_SERVICE: u16 = 0x1812;
pub const REPORT_MAP: u16 = 0x2A4B;
pub const REPORT: u16 = 0x2A4D;

pub const PROP_NOTIFY: u8 = 0x10;
pub const DEFAULT_MTU: u16 = 23;
pub const OUR_MTU: u16 = 247;

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

const BASE_UUID_TAIL: [u8; 12] = [0xFB, 0x34, 0x9B, 0x5F, 0x80, 0x00, 0x00, 0x80, 0x00, 0x10, 0x00, 0x00];

pub fn uuid16(b: &[u8]) -> Option<u16> {
    match b.len() {
        2 => le16(b, 0),
        16 if b[..12] == BASE_UUID_TAIL && b[14..] == [0, 0] => le16(b, 12),
        _ => None,
    }
}

pub fn mtu_request() -> Vec<u8> {
    let mut p = vec![EXCHANGE_MTU_REQUEST];
    p.extend_from_slice(&OUR_MTU.to_le_bytes());
    p
}

pub fn range_request(op: u8, start: u16, end: u16, uuid: Option<u16>) -> Vec<u8> {
    let mut p = vec![op];
    p.extend_from_slice(&start.to_le_bytes());
    p.extend_from_slice(&end.to_le_bytes());
    if let Some(u) = uuid {
        p.extend_from_slice(&u.to_le_bytes());
    }
    p
}

pub fn read(handle: u16) -> Vec<u8> {
    let mut p = vec![READ_REQUEST];
    p.extend_from_slice(&handle.to_le_bytes());
    p
}

pub fn read_blob(handle: u16, offset: u16) -> Vec<u8> {
    let mut p = vec![READ_BLOB_REQUEST];
    p.extend_from_slice(&handle.to_le_bytes());
    p.extend_from_slice(&offset.to_le_bytes());
    p
}

pub fn write(op: u8, handle: u16, value: &[u8]) -> Vec<u8> {
    let mut p = vec![op];
    p.extend_from_slice(&handle.to_le_bytes());
    p.extend_from_slice(value);
    p
}

pub fn error(request: u8, handle: u16, code: u8) -> Vec<u8> {
    let mut p = vec![ERROR_RESPONSE, request];
    p.extend_from_slice(&handle.to_le_bytes());
    p.push(code);
    p
}

pub fn records(pdu: &[u8]) -> Vec<&[u8]> {
    match (pdu.get(1), pdu.get(2..)) {
        (Some(&n), Some(rest)) if n > 0 => rest.chunks_exact(n as usize).collect(),
        _ => Vec::new(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Characteristic {
    pub decl: u16,
    pub props: u8,
    pub value: u16,
    pub uuid: u16,
    pub end: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Input {
    pub handle: u16,
    pub id: u8,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct HidService {
    pub report_map: Vec<u8>,
    pub inputs: Vec<Input>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Mtu,
    Services(u16),
    Characteristics(u16),
    ReportMap,
    Descriptors(usize),
    Reference(usize),
    Subscribe(usize),
    Done,
}

#[derive(Debug, PartialEq)]
pub enum Gatt {
    Send(Vec<u8>),
    Ready(HidService),
    Failed(&'static str, u8),
    Wait,
}

pub struct Discovery {
    step: Step,
    pub mtu: u16,
    range: Option<(u16, u16)>,
    chars: Vec<Characteristic>,
    map_handle: Option<u16>,
    reports: Vec<(Characteristic, Option<u16>, Option<u16>, u8)>,
    result: HidService,
}

impl Default for Discovery {
    fn default() -> Self {
        Self::new()
    }
}

impl Discovery {
    pub fn new() -> Self {
        Discovery { step: Step::Mtu, mtu: DEFAULT_MTU, range: None, chars: Vec::new(), map_handle: None, reports: Vec::new(), result: HidService::default() }
    }

    pub fn start(&mut self) -> Gatt {
        self.step = Step::Mtu;
        Gatt::Send(mtu_request())
    }

    #[allow(dead_code)]
    pub fn done(&self) -> bool {
        self.step == Step::Done
    }

    fn services(&mut self, from: u16) -> Gatt {
        self.step = Step::Services(from);
        Gatt::Send(range_request(READ_BY_GROUP_TYPE_REQUEST, from, 0xFFFF, Some(PRIMARY_SERVICE)))
    }

    fn characteristics(&mut self, from: u16) -> Gatt {
        let Some((_, end)) = self.range else { return Gatt::Failed("no HID service", 0) };
        if from > end {
            return self.after_characteristics();
        }
        self.step = Step::Characteristics(from);
        Gatt::Send(range_request(READ_BY_TYPE_REQUEST, from, end, Some(CHARACTERISTIC)))
    }

    fn after_characteristics(&mut self) -> Gatt {
        let end = self.range.map_or(0xFFFF, |r| r.1);
        for i in 0..self.chars.len() {
            self.chars[i].end = self.chars.get(i + 1).map_or(end, |n| n.decl - 1);
        }
        self.map_handle = self.chars.iter().find(|c| c.uuid == REPORT_MAP).map(|c| c.value);
        self.reports = self
            .chars
            .iter()
            .filter(|c| c.props & PROP_NOTIFY != 0 && c.uuid == REPORT)
            .map(|c| (*c, None, None, 0))
            .collect();
        match self.map_handle {
            Some(h) => {
                self.step = Step::ReportMap;
                Gatt::Send(read(h))
            }
            None => Gatt::Failed("the device has no report map", 0),
        }
    }

    fn descriptors(&mut self, i: usize) -> Gatt {
        let Some((c, ..)) = self.reports.get(i) else { return self.reference(0) };
        if c.value >= c.end {
            return self.descriptors(i + 1);
        }
        self.step = Step::Descriptors(i);
        Gatt::Send(range_request(FIND_INFORMATION_REQUEST, c.value + 1, c.end, None))
    }

    fn reference(&mut self, i: usize) -> Gatt {
        match self.reports.get(i) {
            None => self.subscribe(0),
            Some((_, _, Some(r), _)) => {
                self.step = Step::Reference(i);
                Gatt::Send(read(*r))
            }
            Some(_) => self.reference(i + 1),
        }
    }

    fn subscribe(&mut self, i: usize) -> Gatt {
        match self.reports.get(i) {
            None => {
                self.step = Step::Done;
                self.result.inputs = self.reports.iter().filter(|r| r.1.is_some()).map(|(c, _, _, id)| Input { handle: c.value, id: *id }).collect();
                if self.result.inputs.is_empty() {
                    return Gatt::Failed("the device has no input reports", 0);
                }
                Gatt::Ready(core::mem::take(&mut self.result))
            }
            Some((_, Some(cccd), ..)) => {
                let cccd = *cccd;
                self.step = Step::Subscribe(i);
                Gatt::Send(write(WRITE_REQUEST, cccd, &[0x01, 0x00]))
            }
            Some(_) => self.subscribe(i + 1),
        }
    }

    pub fn on_pdu(&mut self, pdu: &[u8]) -> Gatt {
        let Some(&op) = pdu.first() else { return Gatt::Wait };
        let err = if op == ERROR_RESPONSE { pdu.get(4).copied() } else { None };
        match self.step {
            Step::Mtu => {
                if op == EXCHANGE_MTU_RESPONSE {
                    self.mtu = le16(pdu, 1).unwrap_or(DEFAULT_MTU).clamp(DEFAULT_MTU, OUR_MTU);
                }
                self.services(1)
            }
            Step::Services(_) if err == Some(ERR_NOT_FOUND) || (op == READ_BY_GROUP_TYPE_RESPONSE && pdu.len() < 6) => {
                match self.range {
                    Some((s, _)) => self.characteristics(s),
                    None => Gatt::Failed("no HID service", 0),
                }
            }
            Step::Services(_) if op == READ_BY_GROUP_TYPE_RESPONSE => {
                let mut last = 0;
                for r in records(pdu) {
                    let (Some(start), Some(end)) = (le16(r, 0), le16(r, 2)) else { continue };
                    if uuid16(&r[4..]) == Some(HID_SERVICE) && self.range.is_none() {
                        self.range = Some((start, end));
                    }
                    last = end;
                }
                if last == 0xFFFF || last == 0 {
                    return match self.range {
                        Some((s, _)) => self.characteristics(s),
                        None => Gatt::Failed("no HID service", 0),
                    };
                }
                if self.range.is_some() {
                    let s = self.range.unwrap().0;
                    return self.characteristics(s);
                }
                self.services(last + 1)
            }
            Step::Characteristics(_) if err == Some(ERR_NOT_FOUND) => self.after_characteristics(),
            Step::Characteristics(_) if op == READ_BY_TYPE_RESPONSE => {
                let mut last = None;
                for r in records(pdu) {
                    let (Some(decl), Some(&props), Some(value)) = (le16(r, 0), r.get(2), le16(r, 3)) else { continue };
                    last = Some(decl);
                    if let Some(uuid) = uuid16(&r[5..]) {
                        self.chars.push(Characteristic { decl, props, value, uuid, end: 0 });
                    }
                }
                match last {
                    Some(d) if d < 0xFFFF => self.characteristics(d + 1),
                    _ => self.after_characteristics(),
                }
            }
            Step::ReportMap if op == READ_RESPONSE || op == READ_BLOB_RESPONSE => {
                let chunk = &pdu[1..];
                self.result.report_map.extend_from_slice(chunk);
                if chunk.len() + 1 >= self.mtu as usize && self.result.report_map.len() < 4096 {
                    Gatt::Send(read_blob(self.map_handle.unwrap_or(0), self.result.report_map.len() as u16))
                } else {
                    self.descriptors(0)
                }
            }
            Step::ReportMap if err == Some(ERR_ATTRIBUTE_NOT_LONG) || (err.is_some() && !self.result.report_map.is_empty()) => self.descriptors(0),
            Step::Descriptors(i) if op == FIND_INFORMATION_RESPONSE => {
                let format = pdu.get(1).copied().unwrap_or(0);
                let size = if format == 1 { 4 } else { 18 };
                let mut last = 0;
                for r in pdu.get(2..).unwrap_or(&[]).chunks_exact(size) {
                    let handle = le16(r, 0).unwrap_or(0);
                    last = handle;
                    match uuid16(&r[2..]) {
                        Some(CCCD) => self.reports[i].1 = Some(handle),
                        Some(REPORT_REFERENCE) => self.reports[i].2 = Some(handle),
                        _ => {}
                    }
                }
                let end = self.reports[i].0.end;
                if last != 0 && last < end {
                    Gatt::Send(range_request(FIND_INFORMATION_REQUEST, last + 1, end, None))
                } else {
                    self.descriptors(i + 1)
                }
            }
            Step::Descriptors(i) if err.is_some() => self.descriptors(i + 1),
            Step::Reference(i) if op == READ_RESPONSE => {
                let id = pdu.get(1).copied().unwrap_or(0);
                let kind = pdu.get(2).copied().unwrap_or(0);
                if kind == 1 {
                    self.reports[i].3 = id;
                } else {
                    self.reports[i].1 = None;
                }
                self.reference(i + 1)
            }
            Step::Reference(i) if err.is_some() => self.reference(i + 1),
            Step::Subscribe(i) if op == WRITE_RESPONSE => self.subscribe(i + 1),
            Step::Subscribe(i) if err.is_some() => {
                self.reports[i].1 = None;
                self.subscribe(i + 1)
            }
            _ if matches!(err, Some(ERR_INSUFFICIENT_AUTHENTICATION | ERR_INSUFFICIENT_ENCRYPTION)) => Gatt::Failed("the device wants a secure link", err.unwrap_or(0)),
            _ if err.is_some() => Gatt::Failed("the device refused a request", err.unwrap_or(0)),
            _ => Gatt::Wait,
        }
    }
}

pub fn server_reply(pdu: &[u8]) -> Option<Vec<u8>> {
    let &op = pdu.first()?;
    match op {
        EXCHANGE_MTU_REQUEST => {
            let mut p = vec![EXCHANGE_MTU_RESPONSE];
            p.extend_from_slice(&OUR_MTU.to_le_bytes());
            Some(p)
        }
        HANDLE_VALUE_INDICATION => Some(vec![HANDLE_VALUE_CONFIRMATION]),
        HANDLE_VALUE_NOTIFICATION | WRITE_COMMAND => None,
        op if op & 0x40 != 0 => None,
        op if op & 1 == 0 && op != ERROR_RESPONSE => Some(error(op, le16(pdu, 1).unwrap_or(0), if matches!(op, READ_BY_GROUP_TYPE_REQUEST | READ_BY_TYPE_REQUEST | FIND_INFORMATION_REQUEST) { ERR_NOT_FOUND } else { ERR_NOT_SUPPORTED })),
        _ => None,
    }
}

pub fn notification(pdu: &[u8]) -> Option<(u16, &[u8])> {
    match pdu.first()? {
        &HANDLE_VALUE_NOTIFICATION | &HANDLE_VALUE_INDICATION => Some((le16(pdu, 1)?, pdu.get(3..)?)),
        _ => None,
    }
}
