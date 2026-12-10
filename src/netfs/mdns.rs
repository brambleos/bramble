use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub type Ip = [u8; 4];

pub const PORT: u16 = 5353;
pub const SERVICES: [(&str, &str); 3] = [("smb", "_smb._tcp.local"), ("nfs", "_nfs._tcp.local"), ("device-info", "_device-info._tcp.local")];
pub const T_A: u16 = 1;
pub const T_PTR: u16 = 12;
const T_TXT: u16 = 16;
const T_SRV: u16 = 33;
pub const T_ANY: u16 = 255;

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub name: String,
    pub host: String,
    pub addr: Option<Ip>,
    pub port: u16,
    pub services: Vec<(String, u16)>,
    pub model: Option<String>,
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    A(Ip),
    Ptr(String),
    Srv { port: u16, target: String },
    Txt(Vec<String>),
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub name: String,
    pub kind: u16,
    pub ttl: u32,
    pub data: Data,
}

fn name_at(m: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut end = None;
    let mut jumps = 0;
    loop {
        let len = *m.get(at)? as usize;
        if len & 0xC0 == 0xC0 {
            let ptr = ((len & 0x3F) << 8) | *m.get(at + 1)? as usize;
            if end.is_none() {
                end = Some(at + 2);
            }
            jumps += 1;
            if jumps > 32 || ptr >= m.len() {
                return None;
            }
            at = ptr;
            continue;
        }
        if len & 0xC0 != 0 {
            return None;
        }
        if len == 0 {
            return Some((out, end.unwrap_or(at + 1)));
        }
        let label = m.get(at + 1..at + 1 + len)?;
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&String::from_utf8_lossy(label));
        if out.len() > 1024 {
            return None;
        }
        at += 1 + len;
    }
}

fn be16(m: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*m.get(at)?, *m.get(at + 1)?]))
}

pub fn parse(m: &[u8]) -> Option<Vec<Record>> {
    if m.len() < 12 || m[2] & 0x80 == 0 {
        return None;
    }
    let qd = be16(m, 4)? as usize;
    let rr = be16(m, 6)? as usize + be16(m, 8)? as usize + be16(m, 10)? as usize;
    let mut at = 12;
    for _ in 0..qd {
        at = name_at(m, at)?.1 + 4;
    }
    let mut out = Vec::new();
    for _ in 0..rr.min(256) {
        let (name, next) = name_at(m, at)?;
        let kind = be16(m, next)?;
        let ttl = u32::from_be_bytes(m.get(next + 4..next + 8)?.try_into().ok()?);
        let len = be16(m, next + 8)? as usize;
        let start = next + 10;
        let rd = m.get(start..start + len)?;
        let data = match kind {
            T_A if len == 4 => Data::A([rd[0], rd[1], rd[2], rd[3]]),
            T_PTR => Data::Ptr(name_at(m, start)?.0),
            T_SRV if len >= 7 => Data::Srv { port: u16::from_be_bytes([rd[4], rd[5]]), target: name_at(m, start + 6)?.0 },
            T_TXT => {
                let mut v = Vec::new();
                let mut i = 0;
                while i < rd.len() {
                    let n = rd[i] as usize;
                    if let Some(s) = rd.get(i + 1..i + 1 + n)
                        && n > 0
                    {
                        v.push(String::from_utf8_lossy(s).into_owned());
                    }
                    i += 1 + n;
                }
                Data::Txt(v)
            }
            _ => Data::Other,
        };
        out.push(Record { name, kind, ttl, data });
        at = start + len;
    }
    Some(out)
}

fn put_name(m: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        let b = label.as_bytes();
        let n = b.len().min(63);
        m.push(n as u8);
        m.extend_from_slice(&b[..n]);
    }
    m.push(0);
}

pub fn query(questions: &[(&str, u16)], unicast: bool) -> Vec<u8> {
    let mut m = Vec::with_capacity(64);
    m.extend_from_slice(&[0, 0, 0, 0]);
    m.extend_from_slice(&(questions.len() as u16).to_be_bytes());
    m.extend_from_slice(&[0; 6]);
    for (name, kind) in questions {
        put_name(&mut m, name);
        m.extend_from_slice(&kind.to_be_bytes());
        m.extend_from_slice(&(if unicast { 0x8001u16 } else { 1 }).to_be_bytes());
    }
    m
}

#[derive(Default)]
pub struct Cache {
    ptr: Vec<(String, String, u64)>,
    srv: BTreeMap<String, (u16, String, u64)>,
    txt: BTreeMap<String, (Vec<String>, u64)>,
    a: BTreeMap<String, (Ip, u64)>,
}

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

impl Cache {
    pub fn add(&mut self, recs: &[Record], now_s: u64) {
        for r in recs {
            let until = now_s + r.ttl.max(1) as u64;
            let gone = r.ttl == 0;
            let key = lower(&r.name);
            match &r.data {
                Data::Ptr(target) => {
                    self.ptr.retain(|(s, t, _)| !(*s == key && lower(t) == lower(target)));
                    if !gone {
                        self.ptr.push((key, target.clone(), until));
                    }
                }
                Data::Srv { port, target } => {
                    if gone {
                        self.srv.remove(&key);
                    } else {
                        self.srv.insert(key, (*port, target.clone(), until));
                    }
                }
                Data::Txt(t) => {
                    if gone {
                        self.txt.remove(&key);
                    } else {
                        self.txt.insert(key, (t.clone(), until));
                    }
                }
                Data::A(ip) => {
                    if gone {
                        self.a.remove(&key);
                    } else {
                        self.a.insert(key, (*ip, until));
                    }
                }
                Data::Other => {}
            }
        }
    }

    pub fn expire(&mut self, now_s: u64) {
        self.ptr.retain(|e| e.2 > now_s);
        self.srv.retain(|_, e| e.2 > now_s);
        self.txt.retain(|_, e| e.1 > now_s);
        self.a.retain(|_, e| e.1 > now_s);
    }

    pub fn address(&self, host: &str) -> Option<Ip> {
        self.a.get(&lower(host)).map(|e| e.0)
    }

    pub fn missing(&self) -> Vec<(String, u16)> {
        let mut out = Vec::new();
        for (_, inst, _) in &self.ptr {
            let k = lower(inst);
            match self.srv.get(&k) {
                None => out.push((inst.clone(), T_ANY)),
                Some((_, target, _)) if !self.a.contains_key(&lower(target)) => out.push((target.clone(), T_A)),
                _ => {}
            }
        }
        out.sort();
        out.dedup();
        out
    }

    pub fn servers(&self) -> Vec<Server> {
        let mut by: BTreeMap<String, Server> = BTreeMap::new();
        for (svc, inst, _) in &self.ptr {
            let Some((kind, suffix)) = SERVICES.iter().find(|(_, s)| svc == s) else { continue };
            let lname = lower(inst);
            let Some(label) = lname.strip_suffix(suffix).and_then(|s| s.strip_suffix('.')) else { continue };
            let name = inst[..label.len()].to_string();
            let entry = by.entry(lower(&name)).or_insert_with(|| Server { name: name.clone(), host: String::new(), addr: None, port: 0, services: Vec::new(), model: None, path: None });
            let txt = self.txt.get(&lname).map(|t| t.0.clone()).unwrap_or_default();
            let value = |k: &str| txt.iter().find_map(|t| t.split_once('=').filter(|(a, _)| a.eq_ignore_ascii_case(k)).map(|(_, v)| v.to_string()));
            if *kind == "device-info" {
                entry.model = value("model");
                continue;
            }
            let Some((port, target, _)) = self.srv.get(&lname) else { continue };
            if entry.host.is_empty() || *kind == "smb" {
                entry.host = target.trim_end_matches('.').to_string();
                entry.addr = self.address(target);
                entry.port = *port;
            }
            if *kind == "nfs" {
                entry.path = value("path");
            }
            if !entry.services.iter().any(|(k, _)| k == kind) {
                entry.services.push((kind.to_string(), *port));
            }
        }
        for (k, s) in by.iter_mut() {
            s.services.sort_by_key(|(kind, _)| SERVICES.iter().position(|(n, _)| n == kind));
            if s.model.is_none()
                && let Some((t, _)) = self.txt.get(&alloc::format!("{k}._device-info._tcp.local"))
            {
                s.model = t.iter().find_map(|t| t.strip_prefix("model=").map(str::to_string));
            }
        }
        by.into_values().filter(|s| !s.services.is_empty()).collect()
    }
}
