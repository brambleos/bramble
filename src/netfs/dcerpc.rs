use alloc::string::String;
use alloc::vec::Vec;

use super::link::{Fail, Wait, from_utf16, le16, le32, utf16};
use super::smb::{self, BUFFER_OVERFLOW, Smb, Tree};

const SRVSVC: [u8; 16] = [0xc8, 0x4f, 0x32, 0x4b, 0x70, 0x16, 0xd3, 0x01, 0x12, 0x78, 0x5a, 0x47, 0xbf, 0x6e, 0xe1, 0x88];
const NDR: [u8; 16] = [0x04, 0x5d, 0x88, 0x8a, 0xeb, 0x1c, 0xc9, 0x11, 0x9f, 0xe8, 0x08, 0x00, 0x2b, 0x10, 0x48, 0x60];
const FRAG: u16 = 4280;

#[derive(Clone, Debug, PartialEq)]
pub struct Share {
    pub name: String,
    pub kind: u32,
    pub comment: String,
}

impl Share {
    pub fn kind_name(&self) -> &'static str {
        match self.kind & 0xffff {
            0 => "Disk",
            1 => "Printer",
            2 => "Device",
            3 => "Pipe",
            _ => "Other",
        }
    }

    pub fn hidden(&self) -> bool {
        self.kind & 0x8000_0000 != 0 || self.name.ends_with('$')
    }

    pub fn disk(&self) -> bool {
        self.kind & 0xffff == 0
    }
}

fn header(kind: u8, len: usize, call: u32) -> Vec<u8> {
    let mut h = Vec::with_capacity(len);
    h.extend_from_slice(&[5, 0, kind, 3, 0x10, 0, 0, 0]);
    h.extend_from_slice(&(len as u16).to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes());
    h.extend_from_slice(&call.to_le_bytes());
    h
}

fn bind() -> Vec<u8> {
    let mut b = header(11, 72, 1);
    b.extend_from_slice(&FRAG.to_le_bytes());
    b.extend_from_slice(&FRAG.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&[1, 0, 0, 0]);
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&[1, 0]);
    b.extend_from_slice(&SRVSVC);
    b.extend_from_slice(&3u32.to_le_bytes());
    b.extend_from_slice(&NDR);
    b.extend_from_slice(&2u32.to_le_bytes());
    b
}

fn string(out: &mut Vec<u8>, s: &str) {
    let mut u = utf16(s);
    u.extend_from_slice(&[0, 0]);
    let n = (u.len() / 2) as u32;
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&u);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn request(server: &str) -> Vec<u8> {
    let mut stub = Vec::new();
    stub.extend_from_slice(&0x0002_0000u32.to_le_bytes());
    string(&mut stub, &alloc::format!("\\\\{server}"));
    stub.extend_from_slice(&1u32.to_le_bytes());
    stub.extend_from_slice(&1u32.to_le_bytes());
    stub.extend_from_slice(&0x0002_0004u32.to_le_bytes());
    stub.extend_from_slice(&0u32.to_le_bytes());
    stub.extend_from_slice(&0u32.to_le_bytes());
    stub.extend_from_slice(&u32::MAX.to_le_bytes());
    stub.extend_from_slice(&0x0002_0008u32.to_le_bytes());
    stub.extend_from_slice(&0u32.to_le_bytes());
    let mut r = header(0, 24 + stub.len(), 2);
    r.extend_from_slice(&(stub.len() as u32).to_le_bytes());
    r.extend_from_slice(&0u16.to_le_bytes());
    r.extend_from_slice(&15u16.to_le_bytes());
    r.extend_from_slice(&stub);
    r
}

struct Pipe<'a> {
    smb: &'a mut Smb,
    tree: Tree,
    fid: smb::Fid,
    pending: Vec<u8>,
}

impl Pipe<'_> {
    fn pdu(&mut self, w: Wait) -> Result<Vec<u8>, Fail> {
        loop {
            if self.pending.len() >= 16 {
                let len = le16(&self.pending, 8) as usize;
                if len < 16 {
                    return Err(Fail::Rpc("bad fragment"));
                }
                if self.pending.len() >= len {
                    let rest = self.pending.split_off(len);
                    return Ok(core::mem::replace(&mut self.pending, rest));
                }
            }
            match self.smb.read(&self.tree, &self.fid, 0, 65536, w) {
                Ok(d) if d.is_empty() => return Err(Fail::Rpc("the pipe closed")),
                Ok(d) => self.pending.extend_from_slice(&d),
                Err(Fail::Status(BUFFER_OVERFLOW)) => return Err(Fail::Rpc("reply too long")),
                Err(e) => return Err(e),
            }
        }
    }
}

pub fn shares(smb: &mut Smb, server: &str, w: Wait) -> Result<Vec<Share>, Fail> {
    let tree = smb.tree("IPC$", w)?;
    let access = smb::READ_DATA | smb::WRITE_DATA | smb::APPEND_DATA | smb::READ_EA | smb::WRITE_EA | smb::READ_ATTRIBUTES | smb::WRITE_ATTRIBUTES | smb::READ_CONTROL | smb::SYNCHRONIZE;
    let (fid, _) = smb.create(&tree, "srvsvc", access, 0, 3, smb::OPEN, 0, w)?;
    let result = {
        let mut p = Pipe { smb, tree, fid, pending: Vec::new() };
        enumerate(&mut p, server, w)
    };
    let _ = smb.close(&tree, &fid, w);
    let _ = smb.untree(&tree, w);
    result
}

fn enumerate(p: &mut Pipe, server: &str, w: Wait) -> Result<Vec<Share>, Fail> {
    p.smb.write(&p.tree, &p.fid, 0, &bind(), w)?;
    let ack = p.pdu(w)?;
    if ack[2] != 12 {
        return Err(Fail::Rpc("the server did not accept the share list interface"));
    }
    let sec_len = le16(&ack, 24) as usize;
    let at = (26 + sec_len).next_multiple_of(4);
    if ack.get(at) != Some(&1) || le16(&ack, at + 4) != 0 {
        return Err(Fail::Rpc("the share list interface was refused"));
    }
    p.smb.write(&p.tree, &p.fid, 0, &request(server), w)?;
    let mut stub = Vec::new();
    loop {
        let f = p.pdu(w)?;
        match f[2] {
            2 => {}
            3 => return Err(Fail::Rpc("the server faulted listing shares")),
            _ => return Err(Fail::Rpc("unexpected reply")),
        }
        stub.extend_from_slice(f.get(24..).unwrap_or(&[]));
        if f[3] & 2 != 0 {
            break;
        }
    }
    parse(&stub)
}

struct Cur<'a> {
    b: &'a [u8],
    at: usize,
}

impl Cur<'_> {
    fn u32(&mut self) -> Result<u32, Fail> {
        let v = self.b.get(self.at..self.at + 4).ok_or(Fail::Rpc("short reply"))?;
        self.at += 4;
        Ok(u32::from_le_bytes([v[0], v[1], v[2], v[3]]))
    }

    fn string(&mut self) -> Result<String, Fail> {
        let _max = self.u32()?;
        let _off = self.u32()?;
        let n = self.u32()? as usize;
        let bytes = self.b.get(self.at..self.at + n * 2).ok_or(Fail::Rpc("short string"))?;
        self.at = (self.at + n * 2).next_multiple_of(4);
        Ok(String::from(from_utf16(bytes).trim_end_matches('\0')))
    }
}

pub fn parse(stub: &[u8]) -> Result<Vec<Share>, Fail> {
    let mut c = Cur { b: stub, at: 0 };
    let level = c.u32()?;
    let _ = c.u32()?;
    if level != 1 || c.u32()? == 0 {
        return Err(Fail::Rpc("no share list"));
    }
    let count = c.u32()? as usize;
    if c.u32()? == 0 {
        return Ok(Vec::new());
    }
    let max = c.u32()? as usize;
    if max < count || count > 4096 {
        return Err(Fail::Rpc("bad share count"));
    }
    let mut fixed = Vec::with_capacity(count);
    for _ in 0..max {
        fixed.push((c.u32()?, c.u32()?, c.u32()?));
    }
    let mut out = Vec::with_capacity(count);
    for &(name, kind, remark) in fixed.iter().take(count) {
        let name = if name != 0 { c.string()? } else { String::new() };
        let comment = if remark != 0 { c.string()? } else { String::new() };
        out.push(Share { name, kind, comment });
    }
    let _total = c.u32()?;
    let _ = le32(stub, 0);
    Ok(out)
}
