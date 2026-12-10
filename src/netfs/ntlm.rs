use alloc::string::String;
use alloc::vec::Vec;

use super::crypto::{hmac_md5, md4, rc4};
use super::link::{Fail, le16, le32, utf16};

const SPNEGO_OID: [u8; 6] = [0x2b, 0x06, 0x01, 0x05, 0x05, 0x02];
const NTLM_OID: [u8; 10] = [0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0a];

const UNICODE: u32 = 0x1;
const REQUEST_TARGET: u32 = 0x4;
const SIGN: u32 = 0x10;
const NTLM: u32 = 0x200;
const ANONYMOUS: u32 = 0x800;
const ALWAYS_SIGN: u32 = 0x8000;
const EXTENDED: u32 = 0x80000;
const VERSION: u32 = 0x0200_0000;
const B128: u32 = 0x2000_0000;
const KEY_EXCH: u32 = 0x4000_0000;
const B56: u32 = 0x8000_0000;
const OURS: u32 = UNICODE | REQUEST_TARGET | SIGN | NTLM | ALWAYS_SIGN | EXTENDED | VERSION | B128 | KEY_EXCH | B56;

#[derive(Clone, PartialEq, Debug)]
pub enum Login {
    Anonymous,
    Guest,
    User { user: String, domain: String, password: String },
}

impl Login {
    pub fn is_user(&self) -> bool {
        matches!(self, Login::User { .. })
    }
}

pub struct Challenge {
    flags: u32,
    server: [u8; 8],
    info: Vec<u8>,
    stamp: Option<[u8; 8]>,
}

pub struct Auth {
    pub token: Vec<u8>,
    pub key: Option<[u8; 16]>,
}

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut v = Vec::with_capacity(len + 6);
    v.push(tag);
    if len < 0x80 {
        v.push(len as u8);
    } else if len < 0x100 {
        v.extend_from_slice(&[0x81, len as u8]);
    } else {
        v.extend_from_slice(&[0x82, (len >> 8) as u8, len as u8]);
    }
    for p in parts {
        v.extend_from_slice(p);
    }
    v
}

fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *b.first()?;
    let first = *b.get(1)? as usize;
    let (len, head) = if first < 0x80 {
        (first, 2)
    } else {
        let n = first & 0x7f;
        if n == 0 || n > 3 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = len << 8 | *b.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let body = b.get(head..head + len)?;
    Some((tag, body, &b[head + len..]))
}

fn version() -> [u8; 8] {
    [10, 0, 0x61, 0x4a, 0, 0, 0, 0x0f]
}

pub fn mech_types() -> Vec<u8> {
    der(0x30, &[&der(0x06, &[&NTLM_OID])])
}

pub fn negotiate() -> Vec<u8> {
    let mut m = Vec::with_capacity(40);
    m.extend_from_slice(b"NTLMSSP\0");
    m.extend_from_slice(&1u32.to_le_bytes());
    m.extend_from_slice(&OURS.to_le_bytes());
    m.extend_from_slice(&[0; 16]);
    m.extend_from_slice(&version());
    let inner = der(0x30, &[&der(0xa0, &[&mech_types()]), &der(0xa2, &[&der(0x04, &[&m])])]);
    der(0x60, &[&der(0x06, &[&SPNEGO_OID]), &der(0xa0, &[&inner])])
}

fn ntlm_in(token: &[u8]) -> Option<&[u8]> {
    if token.starts_with(b"NTLMSSP\0") {
        return Some(token);
    }
    let (tag, body, _) = tlv(token)?;
    if tag != 0xa1 {
        return None;
    }
    let (tag, mut seq, _) = tlv(body)?;
    if tag != 0x30 {
        return None;
    }
    while !seq.is_empty() {
        let (tag, field, rest) = tlv(seq)?;
        if tag == 0xa0 {
            let (_, state, _) = tlv(field)?;
            if state.first() == Some(&2) {
                return None;
            }
        }
        if tag == 0xa2 {
            let (t, inner, _) = tlv(field)?;
            return (t == 0x04).then_some(inner);
        }
        seq = rest;
    }
    None
}

pub fn rejected(token: &[u8]) -> bool {
    let Some((0xa1, body, _)) = tlv(token) else { return false };
    let Some((0x30, mut seq, _)) = tlv(body) else { return false };
    while let Some((tag, field, rest)) = tlv(seq) {
        if tag == 0xa0 {
            return tlv(field).is_some_and(|(_, s, _)| s.first() == Some(&2));
        }
        seq = rest;
    }
    false
}

fn field(m: &[u8], at: usize) -> Option<&[u8]> {
    let len = le16(m, at) as usize;
    let off = le32(m, at + 4) as usize;
    if len == 0 {
        return Some(&[]);
    }
    m.get(off..off.checked_add(len)?)
}

pub fn challenge(token: &[u8]) -> Result<Challenge, Fail> {
    let m = ntlm_in(token).ok_or(Fail::Proto("the server did not offer NTLM"))?;
    if m.len() < 48 || &m[..8] != b"NTLMSSP\0" || le32(m, 8) != 2 {
        return Err(Fail::Proto("not an NTLM challenge"));
    }
    let flags = le32(m, 20);
    let mut server = [0u8; 8];
    server.copy_from_slice(&m[24..32]);
    let info = if flags & 0x0080_0000 != 0 { field(m, 40).ok_or(Fail::Proto("bad NTLM target info"))?.to_vec() } else { Vec::new() };
    let mut stamp = None;
    let mut i = 0;
    while i + 4 <= info.len() {
        let (id, len) = (le16(&info, i), le16(&info, i + 2) as usize);
        if id == 0 {
            break;
        }
        if id == 7 && len == 8 && i + 12 <= info.len() {
            let mut t = [0u8; 8];
            t.copy_from_slice(&info[i + 4..i + 12]);
            stamp = Some(t);
        }
        i += 4 + len;
    }
    Ok(Challenge { flags, server, info, stamp })
}

pub fn ntowfv2(user: &str, domain: &str, password: &str) -> [u8; 16] {
    let key = md4(&utf16(password));
    let who = [utf16(&user.to_uppercase()), utf16(domain)].concat();
    hmac_md5(&key, &[&who])
}

pub struct V2 {
    pub nt: Vec<u8>,
    pub lm: Vec<u8>,
    pub base: [u8; 16],
}

pub fn v2(key: &[u8; 16], server: &[u8; 8], client: &[u8; 8], stamp: &[u8; 8], info: &[u8], lm_zero: bool) -> V2 {
    let mut temp = Vec::with_capacity(32 + info.len());
    temp.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 0]);
    temp.extend_from_slice(stamp);
    temp.extend_from_slice(client);
    temp.extend_from_slice(&[0; 4]);
    temp.extend_from_slice(info);
    temp.extend_from_slice(&[0; 4]);
    let proof = hmac_md5(key, &[server, &temp]);
    let base = hmac_md5(key, &[&proof]);
    let lm = if lm_zero { alloc::vec![0u8; 24] } else { [&hmac_md5(key, &[server, client])[..], client].concat() };
    V2 { nt: [&proof[..], &temp].concat(), lm, base }
}

pub fn authenticate(ch: &Challenge, login: &Login, workstation: &str) -> Auth {
    let mut flags = OURS & ch.flags | UNICODE;
    let (user, domain, lm, nt, key, enc) = match login {
        Login::User { user, domain, password } => {
            let mut client = [0u8; 8];
            super::sys::random(&mut client);
            let stamp = ch.stamp.unwrap_or_else(|| super::sys::filetime().to_le_bytes());
            let k = ntowfv2(user, domain, password);
            let r = v2(&k, &ch.server, &client, &stamp, &ch.info, ch.stamp.is_some());
            let (key, enc) = if flags & KEY_EXCH != 0 {
                let mut exported = [0u8; 16];
                super::sys::random(&mut exported);
                let mut e = exported;
                rc4(&r.base, &mut e);
                (exported, e.to_vec())
            } else {
                (r.base, Vec::new())
            };
            (user.clone(), domain.clone(), r.lm, r.nt, Some(key), enc)
        }
        Login::Guest => {
            flags &= !KEY_EXCH;
            let k = ntowfv2("Guest", "", "");
            let mut client = [0u8; 8];
            super::sys::random(&mut client);
            let stamp = ch.stamp.unwrap_or_else(|| super::sys::filetime().to_le_bytes());
            let r = v2(&k, &ch.server, &client, &stamp, &ch.info, ch.stamp.is_some());
            (String::from("Guest"), String::new(), r.lm, r.nt, None, Vec::new())
        }
        Login::Anonymous => {
            flags = (flags | ANONYMOUS) & !KEY_EXCH;
            (String::new(), String::new(), alloc::vec![0u8], Vec::new(), None, Vec::new())
        }
    };
    let host = utf16(workstation);
    let fields: [&[u8]; 6] = [&lm, &nt, &utf16(&domain), &utf16(&user), &host, &enc];
    let mut m = Vec::with_capacity(160);
    m.extend_from_slice(b"NTLMSSP\0");
    m.extend_from_slice(&3u32.to_le_bytes());
    let mut at = 72usize;
    let mut payload = Vec::new();
    for f in fields {
        m.extend_from_slice(&(f.len() as u16).to_le_bytes());
        m.extend_from_slice(&(f.len() as u16).to_le_bytes());
        m.extend_from_slice(&(at as u32).to_le_bytes());
        payload.extend_from_slice(f);
        at += f.len();
    }
    m.extend_from_slice(&flags.to_le_bytes());
    m.extend_from_slice(&version());
    m.extend_from_slice(&payload);
    let token = der(0xa1, &[&der(0x30, &[&der(0xa2, &[&der(0x04, &[&m])])])]);
    Auth { token, key }
}
