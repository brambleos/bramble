use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use super::crypto::{Ccm, Cmac, Gcm, hmac_sha256, kdf, same};
use super::link::{Fail, Link, Stream, Wait, from_utf16, le16, le32, le64, utf16};
use super::ntlm::{self, Login};
use crate::sha512;

pub const D202: u16 = 0x0202;
pub const D210: u16 = 0x0210;
pub const D300: u16 = 0x0300;
pub const D302: u16 = 0x0302;
pub const D311: u16 = 0x0311;
const DIALECTS: [u16; 5] = [D202, D210, D300, D302, D311];

const NEGOTIATE: u16 = 0;
const SESSION_SETUP: u16 = 1;
const LOGOFF: u16 = 2;
const TREE_CONNECT: u16 = 3;
const TREE_DISCONNECT: u16 = 4;
const CREATE: u16 = 5;
const CLOSE: u16 = 6;
const READ: u16 = 8;
const WRITE: u16 = 9;
const ECHO: u16 = 13;
const QUERY_DIRECTORY: u16 = 14;
const QUERY_INFO: u16 = 16;
const SET_INFO: u16 = 17;

const RESPONSE: u32 = 0x1;
const ASYNC: u32 = 0x2;
const SIGNED: u32 = 0x8;

pub const PENDING: u32 = 0x0000_0103;
pub const MORE_PROCESSING: u32 = 0xC000_0016;
pub const NO_MORE_FILES: u32 = 0x8000_0006;
pub const END_OF_FILE: u32 = 0xC000_0011;
pub const BUFFER_OVERFLOW: u32 = 0x8000_0005;
pub const LOGON_FAILURE: u32 = 0xC000_006D;

pub const READ_DATA: u32 = 0x1;
pub const WRITE_DATA: u32 = 0x2;
pub const APPEND_DATA: u32 = 0x4;
pub const READ_EA: u32 = 0x8;
pub const WRITE_EA: u32 = 0x10;
pub const READ_ATTRIBUTES: u32 = 0x80;
pub const WRITE_ATTRIBUTES: u32 = 0x100;
pub const DELETE: u32 = 0x10000;
pub const READ_CONTROL: u32 = 0x20000;
pub const SYNCHRONIZE: u32 = 0x100000;

pub const SHARE_ALL: u32 = 7;

pub const OPEN: u32 = 1;
pub const CREATE_NEW: u32 = 2;

pub const DIRECTORY_FILE: u32 = 0x1;
pub const NON_DIRECTORY_FILE: u32 = 0x40;

pub const ATTR_READONLY: u32 = 0x1;
pub const ATTR_DIRECTORY: u32 = 0x10;
pub const ATTR_NORMAL: u32 = 0x80;

const FRAME_MAX: usize = 16 << 20;
const CHUNK: u32 = 65536;
pub const IO_MAX: u32 = 1 << 20;
const WANT_CREDITS: u16 = 256;
const WINDOW: usize = 4;
const STASH: usize = 32;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cipher {
    Ccm,
    Gcm,
}

struct Seal {
    cipher: Cipher,
    enc: [u8; 16],
    dec: [u8; 16],
}

#[derive(Clone, Copy, Debug)]
pub struct Tree {
    pub id: u32,
    pub encrypt: bool,
    pub kind: u8,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Fid(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Default)]
pub struct Info {
    pub dir: bool,
    pub size: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub attrs: u32,
}

impl Info {
    fn at(b: &[u8], times: usize, eof: usize, attrs: usize) -> Self {
        let a = le32(b, attrs);
        Info { dir: a & ATTR_DIRECTORY != 0, size: le64(b, eof), mtime: le64(b, times + 16), ctime: le64(b, times), attrs: a }
    }
}

pub struct Entry {
    pub name: String,
    pub info: Info,
}

pub struct Smb {
    io: Stream,
    pub dialect: u16,
    next: u64,
    credits: u32,
    session: u64,
    session_key: Option<[u8; 16]>,
    cmac: Option<Cmac>,
    seal: Option<Seal>,
    encrypt_all: bool,
    cipher: Option<Cipher>,
    preauth: [u8; 64],
    pub max_read: u32,
    pub max_write: u32,
    pub max_trans: u32,
    large: bool,
    pub signing_required: bool,
    pub signing: bool,
    pub guest: bool,
    nonce: u64,
    salt: [u8; 4],
    server: String,
    stash: Vec<(u64, Vec<u8>, bool)>,
}

pub fn path_of(path: &str) -> String {
    path.trim_matches('/').replace('/', "\\")
}

fn sha512_2(a: &[u8], b: &[u8]) -> [u8; 64] {
    let mut h = sha512::Sha512::new();
    h.update(a);
    h.update(b);
    h.finish()
}

impl Smb {
    pub fn connect(link: Box<dyn Link>, server: &str, login: &Login, max: u16, w: Wait) -> Result<Smb, Fail> {
        let mut salt = [0u8; 4];
        super::sys::random(&mut salt);
        let mut s = Smb {
            io: Stream::new(link),
            dialect: 0,
            next: 0,
            credits: 1,
            session: 0,
            session_key: None,
            cmac: None,
            seal: None,
            encrypt_all: false,
            cipher: None,
            preauth: [0; 64],
            max_read: CHUNK,
            max_write: CHUNK,
            max_trans: CHUNK,
            large: false,
            signing_required: false,
            signing: false,
            guest: false,
            nonce: 0,
            salt,
            server: String::from(server),
            stash: Vec::new(),
        };
        s.negotiate(max, w)?;
        match login {
            Login::Guest => match s.session_setup(login, w) {
                Err(Fail::Status(LOGON_FAILURE)) | Err(Fail::Auth) => {
                    s.session = 0;
                    s.session_setup(&Login::Anonymous, w)?
                }
                r => r?,
            },
            _ => s.session_setup(login, w)?,
        }
        Ok(s)
    }

    fn negotiate(&mut self, max: u16, w: Wait) -> Result<(), Fail> {
        let offer: Vec<u16> = DIALECTS.iter().copied().filter(|&d| d <= max.max(D202)).collect();
        let contexts = offer.contains(&D311);
        let mut guid = [0u8; 16];
        super::sys::random(&mut guid);
        let mut salt = [0u8; 32];
        super::sys::random(&mut salt);
        let mut b = Vec::with_capacity(160);
        b.extend_from_slice(&36u16.to_le_bytes());
        b.extend_from_slice(&(offer.len() as u16).to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&(0x4u32 | 0x40).to_le_bytes());
        b.extend_from_slice(&guid);
        let ctx_at = (64 + 36 + offer.len() * 2).next_multiple_of(8);
        if contexts {
            b.extend_from_slice(&(ctx_at as u32).to_le_bytes());
            b.extend_from_slice(&2u16.to_le_bytes());
            b.extend_from_slice(&0u16.to_le_bytes());
        } else {
            b.extend_from_slice(&[0; 8]);
        }
        for d in &offer {
            b.extend_from_slice(&d.to_le_bytes());
        }
        if !contexts {
            return self.negotiated(&b, &offer, w);
        }
        b.resize(ctx_at - 64, 0);
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&38u16.to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&32u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&salt);
        b.resize((b.len() + 64).next_multiple_of(8) - 64, 0);
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&6u16.to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        self.negotiated(&b, &offer, w)
    }

    fn negotiated(&mut self, b: &[u8], offer: &[u16], w: Wait) -> Result<(), Fail> {
        let (req, id) = self.send(NEGOTIATE, None, b, 0, w)?;
        let m = self.wait_for(id, w)?;
        let status = le32(&m, 8);
        if status != 0 {
            return Err(Fail::Status(status));
        }
        let r = &m[64..];
        if r.len() < 64 {
            return Err(Fail::Proto("short negotiate reply"));
        }
        self.dialect = le16(r, 4);
        if !offer.contains(&self.dialect) {
            return Err(Fail::Proto("the server chose an SMB dialect it was not offered (SMB 1 only?)"));
        }
        let mode = le16(r, 2);
        self.signing_required = mode & 2 != 0;
        let caps = le32(r, 24);
        self.large = self.dialect >= D210 && caps & 0x4 != 0;
        let cap = if self.large { IO_MAX } else { CHUNK };
        self.max_trans = le32(r, 28).clamp(4096, cap);
        self.max_read = le32(r, 32).clamp(4096, cap);
        self.max_write = le32(r, 36).clamp(4096, cap);
        if self.dialect == D311 {
            let count = le16(r, 6) as usize;
            let mut at = le32(r, 60) as usize;
            for _ in 0..count {
                let kind = le16(&m, at);
                let len = le16(&m, at + 2) as usize;
                let data = m.get(at + 8..at + 8 + len).ok_or(Fail::Proto("bad negotiate context"))?;
                match kind {
                    1 if le16(data, 0) != 1 || le16(data, 4) != 1 => return Err(Fail::Proto("the server wants a preauth hash other than SHA-512")),
                    2 if le16(data, 0) >= 1 => {
                        self.cipher = match le16(data, 2) {
                            1 => Some(Cipher::Ccm),
                            2 => Some(Cipher::Gcm),
                            _ => None,
                        }
                    }
                    _ => {}
                }
                at = (at + 8 + len).next_multiple_of(8);
            }
            self.preauth = sha512_2(&[0; 64], &req);
            self.preauth = sha512_2(&self.preauth, &m);
        } else if self.dialect >= D300 && caps & 0x40 != 0 {
            self.cipher = Some(Cipher::Ccm);
        }
        Ok(())
    }

    fn session_setup(&mut self, login: &Login, w: Wait) -> Result<(), Fail> {
        let mut hash = self.preauth;
        let mut token = ntlm::negotiate();
        let mut challenge = None;
        loop {
            let mut b = Vec::with_capacity(24 + token.len());
            b.extend_from_slice(&25u16.to_le_bytes());
            b.push(0);
            b.push(1);
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&88u16.to_le_bytes());
            b.extend_from_slice(&(token.len() as u16).to_le_bytes());
            b.extend_from_slice(&0u64.to_le_bytes());
            b.extend_from_slice(&token);
            let (req, id) = self.send(SESSION_SETUP, None, &b, 1, w)?;
            if self.dialect == D311 {
                hash = sha512_2(&hash, &req);
            }
            let m = self.wait_for_raw(id, w)?;
            let status = le32(&m, 8);
            if self.session == 0 {
                self.session = le64(&m, 40);
            }
            let r = &m[64..];
            let sec = m.get(le16(r, 4) as usize..le16(r, 4) as usize + le16(r, 6) as usize).unwrap_or(&[]);
            match status {
                MORE_PROCESSING if challenge.is_none() => {
                    if self.dialect == D311 {
                        hash = sha512_2(&hash, &m);
                    }
                    let ch = ntlm::challenge(sec)?;
                    let auth = ntlm::authenticate(&ch, login, "BRAMBLE");
                    token = auth.token;
                    challenge = Some(auth.key);
                }
                0 if challenge.is_some() => {
                    if !sec.is_empty() && ntlm::rejected(sec) {
                        return Err(Fail::Auth);
                    }
                    let flags = le16(r, 2);
                    self.guest = flags & 3 != 0;
                    let key = challenge.flatten();
                    if !self.guest
                        && let Some(k) = key
                    {
                        self.keys(&k, &hash);
                        self.signing = true;
                        if le32(&m, 16) & SIGNED != 0 && !self.verify(&m) {
                            return Err(Fail::Signature);
                        }
                    } else if self.signing_required && login.is_user() {
                        return Err(Fail::Proto("the server requires signing but gave no session key"));
                    }
                    if flags & 4 != 0 {
                        if self.seal.is_none() {
                            return Err(Fail::Proto("the server requires encryption this connection can't do"));
                        }
                        self.encrypt_all = true;
                    }
                    return Ok(());
                }
                LOGON_FAILURE => return Err(Fail::Auth),
                0 | MORE_PROCESSING => return Err(Fail::Proto("unexpected session setup step")),
                s => return Err(Fail::Status(s)),
            }
        }
    }

    fn keys(&mut self, key: &[u8; 16], hash: &[u8; 64]) {
        self.session_key = Some(*key);
        match self.dialect {
            D202 | D210 => {}
            D300 | D302 => {
                self.cmac = Some(Cmac::new(&kdf(key, b"SMB2AESCMAC\0", b"SmbSign\0")));
                if self.cipher.is_some() {
                    self.seal = Some(Seal {
                        cipher: Cipher::Ccm,
                        enc: kdf(key, b"SMB2AESCCM\0", b"ServerIn \0"),
                        dec: kdf(key, b"SMB2AESCCM\0", b"ServerOut\0"),
                    });
                }
            }
            _ => {
                self.cmac = Some(Cmac::new(&kdf(key, b"SMBSigningKey\0", hash)));
                if let Some(c) = self.cipher {
                    self.seal = Some(Seal { cipher: c, enc: kdf(key, b"SMBC2SCipherKey\0", hash), dec: kdf(key, b"SMBS2CCipherKey\0", hash) });
                }
            }
        }
    }

    fn signature(&self, m: &[u8]) -> [u8; 16] {
        let mut z = [0u8; 16];
        if let Some(c) = &self.cmac {
            return c.mac(&[&m[..48], &z, &m[64..]]);
        }
        if let Some(k) = &self.session_key {
            let full = hmac_sha256(k, &[&m[..48], &z, &m[64..]]);
            z.copy_from_slice(&full[..16]);
        }
        z
    }

    fn verify(&self, m: &[u8]) -> bool {
        m.len() >= 64 && same(&self.signature(m), &m[48..64])
    }

    fn charge(&self, len: u32) -> u16 {
        if self.large { len.div_ceil(CHUNK).max(1) as u16 } else { 1 }
    }

    pub fn room(&self) -> u32 {
        if self.large { self.credits.max(1) * CHUNK } else { CHUNK }
    }

    fn send(&mut self, cmd: u16, tree: Option<&Tree>, body: &[u8], charge: u16, w: Wait) -> Result<(Vec<u8>, u64), Fail> {
        let id = self.next;
        let cost = charge.max(1) as u64;
        let mut m = Vec::with_capacity(64 + body.len());
        m.extend_from_slice(&[0xfe, b'S', b'M', b'B']);
        m.extend_from_slice(&64u16.to_le_bytes());
        m.extend_from_slice(&(if self.dialect == D202 { 0 } else { charge }).to_le_bytes());
        m.extend_from_slice(&0u32.to_le_bytes());
        m.extend_from_slice(&cmd.to_le_bytes());
        m.extend_from_slice(&WANT_CREDITS.max(charge).to_le_bytes());
        m.extend_from_slice(&0u32.to_le_bytes());
        m.extend_from_slice(&0u32.to_le_bytes());
        m.extend_from_slice(&id.to_le_bytes());
        m.extend_from_slice(&0xfeffu32.to_le_bytes());
        m.extend_from_slice(&tree.map_or(0, |t| t.id).to_le_bytes());
        m.extend_from_slice(&self.session.to_le_bytes());
        m.extend_from_slice(&[0; 16]);
        m.extend_from_slice(body);
        self.next += cost;
        self.credits = self.credits.saturating_sub(cost as u32);
        let encrypt = cmd != NEGOTIATE && cmd != SESSION_SETUP && (self.encrypt_all || tree.is_some_and(|t| t.encrypt));
        let wire = if encrypt {
            self.wrap(&m)?
        } else {
            if self.signing && cmd != NEGOTIATE && cmd != SESSION_SETUP {
                m[16] |= SIGNED as u8;
                let sig = self.signature(&m);
                m[48..64].copy_from_slice(&sig);
            }
            m.clone()
        };
        let mut frame = Vec::with_capacity(4 + wire.len());
        frame.extend_from_slice(&(wire.len() as u32).to_be_bytes());
        frame.extend_from_slice(&wire);
        self.io.send(&frame, w)?;
        Ok((m, id))
    }

    fn wrap(&mut self, m: &[u8]) -> Result<Vec<u8>, Fail> {
        let seal = self.seal.as_ref().ok_or(Fail::Proto("encryption is required but no keys were agreed"))?;
        self.nonce += 1;
        let mut nonce = [0u8; 16];
        let n = match seal.cipher {
            Cipher::Ccm => 11,
            Cipher::Gcm => 12,
        };
        nonce[..8].copy_from_slice(&self.nonce.to_le_bytes());
        nonce[8..n].copy_from_slice(&self.salt[..n - 8]);
        let mut t = Vec::with_capacity(52 + m.len());
        t.extend_from_slice(&[0xfd, b'S', b'M', b'B']);
        t.extend_from_slice(&[0; 16]);
        t.extend_from_slice(&nonce);
        t.extend_from_slice(&(m.len() as u32).to_le_bytes());
        t.extend_from_slice(&0u16.to_le_bytes());
        t.extend_from_slice(&1u16.to_le_bytes());
        t.extend_from_slice(&self.session.to_le_bytes());
        let mut data = m.to_vec();
        let tag = match seal.cipher {
            Cipher::Ccm => Ccm::new(&seal.enc).seal(&nonce[..11], &t[20..52], &mut data, 16),
            Cipher::Gcm => Gcm::new(&seal.enc).seal(&nonce[..12], &t[20..52], &mut data),
        };
        t[4..20].copy_from_slice(&tag);
        t.extend_from_slice(&data);
        Ok(t)
    }

    fn unwrap(&self, t: Vec<u8>) -> Result<Vec<u8>, Fail> {
        let seal = self.seal.as_ref().ok_or(Fail::Encryption)?;
        if t.len() < 52 || le64(&t, 44) != self.session {
            return Err(Fail::Encryption);
        }
        let size = le32(&t, 36) as usize;
        if size != t.len() - 52 {
            return Err(Fail::Encryption);
        }
        let mut data = t[52..].to_vec();
        let ok = match seal.cipher {
            Cipher::Ccm => Ccm::new(&seal.dec).open(&t[20..31], &t[20..52], &mut data, &t[4..20]),
            Cipher::Gcm => Gcm::new(&seal.dec).open(&t[20..32], &t[20..52], &mut data, &t[4..20]),
        };
        if ok { Ok(data) } else { Err(Fail::Encryption) }
    }

    fn receive(&mut self, w: Wait) -> Result<(Vec<u8>, bool), Fail> {
        loop {
            let head = self.io.exact(4, w)?;
            let len = (head[1] as usize) << 16 | (head[2] as usize) << 8 | head[3] as usize;
            if head[0] != 0 {
                if head[0] == 0x85 && len == 0 {
                    continue;
                }
                return Err(Fail::Proto("bad SMB frame"));
            }
            if !(4..=FRAME_MAX).contains(&len) {
                return Err(Fail::Proto("bad SMB frame length"));
            }
            let m = self.io.exact(len, w)?;
            return match &m[..4] {
                [0xfd, b'S', b'M', b'B'] => Ok((self.unwrap(m)?, true)),
                [0xfe, b'S', b'M', b'B'] if m.len() >= 64 => Ok((m, false)),
                _ => Err(Fail::Proto("not an SMB2 reply")),
            };
        }
    }

    fn wait_for_raw(&mut self, id: u64, w: Wait) -> Result<Vec<u8>, Fail> {
        loop {
            let (m, _) = self.receive(w)?;
            let flags = le32(&m, 16);
            if flags & RESPONSE == 0 {
                continue;
            }
            self.credits = self.credits.saturating_add(le16(&m, 14) as u32);
            let mid = le64(&m, 24);
            if mid != id {
                continue;
            }
            if le32(&m, 8) == PENDING && flags & ASYNC != 0 {
                continue;
            }
            return Ok(m);
        }
    }

    fn wait_for(&mut self, id: u64, w: Wait) -> Result<Vec<u8>, Fail> {
        loop {
            if crate::fiber::due() && w(crate::timer::now()) {
                return Err(Fail::Interrupted);
            }
            let (m, sealed) = match self.stash.iter().position(|s| s.0 == id) {
                Some(i) => {
                    let (_, m, sealed) = self.stash.remove(i);
                    (m, sealed)
                }
                None => {
                    let (m, sealed) = self.receive(w)?;
                    let flags = le32(&m, 16);
                    if flags & RESPONSE == 0 {
                        continue;
                    }
                    self.credits = self.credits.saturating_add(le16(&m, 14) as u32);
                    if le32(&m, 8) == PENDING && flags & ASYNC != 0 {
                        continue;
                    }
                    let mid = le64(&m, 24);
                    if mid != id {
                        if self.stash.len() >= STASH {
                            self.stash.remove(0);
                        }
                        self.stash.push((mid, m, sealed));
                        continue;
                    }
                    (m, sealed)
                }
            };
            let flags = le32(&m, 16);
            let status = le32(&m, 8);
            if !sealed && self.signing {
                if flags & SIGNED != 0 {
                    if !self.verify(&m) {
                        return Err(Fail::Signature);
                    }
                } else if self.signing_required && status == 0 {
                    return Err(Fail::Signature);
                }
            }
            return Ok(m);
        }
    }

    fn call(&mut self, cmd: u16, tree: Option<&Tree>, body: &[u8], charge: u16, w: Wait) -> Result<(u32, Vec<u8>), Fail> {
        let (_, id) = self.send(cmd, tree, body, charge, w)?;
        let m = self.wait_for(id, w)?;
        Ok((le32(&m, 8), m))
    }

    fn ok(&mut self, cmd: u16, tree: Option<&Tree>, body: &[u8], charge: u16, w: Wait) -> Result<Vec<u8>, Fail> {
        match self.call(cmd, tree, body, charge, w)? {
            (0, m) => Ok(m),
            (s, _) => Err(Fail::Status(s)),
        }
    }

    pub fn tree(&mut self, share: &str, w: Wait) -> Result<Tree, Fail> {
        let path = utf16(&alloc::format!("\\\\{}\\{}", self.server, share));
        let mut b = Vec::with_capacity(8 + path.len());
        b.extend_from_slice(&9u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&72u16.to_le_bytes());
        b.extend_from_slice(&(path.len() as u16).to_le_bytes());
        b.extend_from_slice(&path);
        let m = self.ok(TREE_CONNECT, None, &b, 1, w)?;
        let r = &m[64..];
        let flags = le32(r, 4);
        let t = Tree { id: le32(&m, 36), encrypt: flags & 0x8000 != 0, kind: r.get(2).copied().unwrap_or(1) };
        if t.encrypt && self.seal.is_none() {
            return Err(Fail::Proto("the share needs encryption (SMB 3 with a password)"));
        }
        Ok(t)
    }

    pub fn untree(&mut self, t: &Tree, w: Wait) -> Result<(), Fail> {
        self.ok(TREE_DISCONNECT, Some(t), &[4, 0, 0, 0], 1, w).map(|_| ())
    }

    pub fn logoff(&mut self, w: Wait) -> Result<(), Fail> {
        self.ok(LOGOFF, None, &[4, 0, 0, 0], 1, w).map(|_| ())
    }

    pub fn echo(&mut self, w: Wait) -> Result<(), Fail> {
        self.ok(ECHO, None, &[4, 0, 0, 0], 1, w).map(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create(&mut self, t: &Tree, path: &str, access: u32, attrs: u32, share: u32, disposition: u32, options: u32, w: Wait) -> Result<(Fid, Info), Fail> {
        let name = utf16(&path_of(path));
        let mut b = Vec::with_capacity(56 + name.len().max(1));
        b.extend_from_slice(&57u16.to_le_bytes());
        b.push(0);
        b.push(0);
        b.extend_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(&[0; 16]);
        b.extend_from_slice(&access.to_le_bytes());
        b.extend_from_slice(&attrs.to_le_bytes());
        b.extend_from_slice(&share.to_le_bytes());
        b.extend_from_slice(&disposition.to_le_bytes());
        b.extend_from_slice(&options.to_le_bytes());
        b.extend_from_slice(&120u16.to_le_bytes());
        b.extend_from_slice(&(name.len() as u16).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&name);
        if name.is_empty() {
            b.push(0);
        }
        let m = self.ok(CREATE, Some(t), &b, 1, w)?;
        let r = &m[64..];
        if r.len() < 88 {
            return Err(Fail::Proto("short create reply"));
        }
        let mut fid = [0u8; 16];
        fid.copy_from_slice(&r[64..80]);
        Ok((Fid(fid), Info::at(r, 8, 48, 56)))
    }

    pub fn close(&mut self, t: &Tree, f: &Fid, w: Wait) -> Result<(), Fail> {
        let mut b = Vec::with_capacity(24);
        b.extend_from_slice(&24u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&f.0);
        self.ok(CLOSE, Some(t), &b, 1, w).map(|_| ())
    }

    pub fn read(&mut self, t: &Tree, f: &Fid, off: u64, len: u32, w: Wait) -> Result<Vec<u8>, Fail> {
        let len = len.min(self.max_read).min(self.room()).max(1);
        let b = Self::read_body(f, off, len);
        let charge = self.charge(len);
        let (status, m) = self.call(READ, Some(t), &b, charge, w)?;
        Self::read_reply(status, m)
    }

    pub fn read_many(&mut self, t: &Tree, f: &Fid, off: u64, len: usize, w: Wait) -> Result<Vec<u8>, Fail> {
        let mut out = Vec::new();
        out.try_reserve(len).map_err(|_| Fail::Proto("a reply is too big for memory"))?;
        let mut flight: VecDeque<(u64, usize)> = VecDeque::new();
        let (mut asked, mut end, mut failed) = (0usize, false, None);
        loop {
            while !end && failed.is_none() && asked < len && flight.len() < WINDOW {
                let n = ((len - asked).min(u32::MAX as usize) as u32).min(self.max_read).min(self.room()).max(1);
                if !flight.is_empty() && self.credits < self.charge(n) as u32 {
                    break;
                }
                let b = Self::read_body(f, off + asked as u64, n);
                let charge = self.charge(n);
                let (_, id) = self.send(READ, Some(t), &b, charge, w)?;
                flight.push_back((id, n as usize));
                asked += n as usize;
            }
            let Some((id, n)) = flight.pop_front() else { break };
            let m = self.wait_for(id, w)?;
            if end || failed.is_some() {
                continue;
            }
            match Self::read_reply(le32(&m, 8), m) {
                Ok(d) => {
                    end = d.len() < n;
                    out.extend_from_slice(&d);
                }
                Err(e) => failed = Some(e),
            }
        }
        match failed {
            Some(e) if out.is_empty() => Err(e),
            _ => Ok(out),
        }
    }

    fn read_body(f: &Fid, off: u64, len: u32) -> Vec<u8> {
        let mut b = Vec::with_capacity(49);
        b.extend_from_slice(&49u16.to_le_bytes());
        b.push(0x50);
        b.push(0);
        b.extend_from_slice(&len.to_le_bytes());
        b.extend_from_slice(&off.to_le_bytes());
        b.extend_from_slice(&f.0);
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.push(0);
        b
    }

    fn read_reply(status: u32, mut m: Vec<u8>) -> Result<Vec<u8>, Fail> {
        match status {
            0 => {
                let r = &m[64..];
                let at = r.get(2).copied().unwrap_or(0) as usize;
                let n = le32(r, 4) as usize;
                if at < 64 || at + n > m.len() {
                    return Err(Fail::Proto("bad read reply"));
                }
                m.truncate(at + n);
                m.drain(..at);
                Ok(m)
            }
            END_OF_FILE => Ok(Vec::new()),
            s => Err(Fail::Status(s)),
        }
    }

    pub fn write(&mut self, t: &Tree, f: &Fid, off: u64, data: &[u8], w: Wait) -> Result<u32, Fail> {
        let len = (data.len() as u32).min(self.max_write).min(self.room());
        let mut b = Vec::with_capacity(48 + len as usize);
        b.extend_from_slice(&49u16.to_le_bytes());
        b.extend_from_slice(&112u16.to_le_bytes());
        b.extend_from_slice(&len.to_le_bytes());
        b.extend_from_slice(&off.to_le_bytes());
        b.extend_from_slice(&f.0);
        b.extend_from_slice(&[0; 16]);
        b.extend_from_slice(&data[..len as usize]);
        if len == 0 {
            b.push(0);
        }
        let charge = self.charge(len);
        let m = self.ok(WRITE, Some(t), &b, charge, w)?;
        Ok(le32(&m[64..], 4))
    }

    pub fn list(&mut self, t: &Tree, f: &Fid, w: Wait) -> Result<Vec<Entry>, Fail> {
        let pattern = utf16("*");
        let mut out = Vec::new();
        let mut first = true;
        loop {
            let mut b = Vec::with_capacity(34);
            b.extend_from_slice(&33u16.to_le_bytes());
            b.push(1);
            b.push(if first { 1 } else { 0 });
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&f.0);
            b.extend_from_slice(&96u16.to_le_bytes());
            b.extend_from_slice(&(pattern.len() as u16).to_le_bytes());
            b.extend_from_slice(&self.max_trans.min(CHUNK).to_le_bytes());
            b.extend_from_slice(&pattern);
            first = false;
            let m = match self.call(QUERY_DIRECTORY, Some(t), &b, 1, w)? {
                (0, m) => m,
                (NO_MORE_FILES, _) => return Ok(out),
                (s, _) => return Err(Fail::Status(s)),
            };
            let r = &m[64..];
            let off = le16(r, 2) as usize;
            let len = le32(r, 4) as usize;
            let buf = m.get(off..off + len).ok_or(Fail::Proto("bad directory reply"))?;
            let mut at = 0;
            loop {
                let e = buf.get(at..).ok_or(Fail::Proto("bad directory entry"))?;
                if e.len() < 64 {
                    break;
                }
                let next = le32(e, 0) as usize;
                let nlen = le32(e, 60) as usize;
                let name = from_utf16(e.get(64..64 + nlen).ok_or(Fail::Proto("bad directory name"))?);
                if name != "." && name != ".." {
                    out.push(Entry { name, info: Info::at(e, 8, 40, 56) });
                }
                if next == 0 {
                    break;
                }
                at += next;
            }
        }
    }

    pub fn query(&mut self, t: &Tree, f: &Fid, kind: u8, class: u8, max: u32, w: Wait) -> Result<Vec<u8>, Fail> {
        let mut b = Vec::with_capacity(41);
        b.extend_from_slice(&41u16.to_le_bytes());
        b.push(kind);
        b.push(class);
        b.extend_from_slice(&max.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&f.0);
        b.push(0);
        let m = self.ok(QUERY_INFO, Some(t), &b, 1, w)?;
        let r = &m[64..];
        let off = le16(r, 2) as usize;
        let len = le32(r, 4) as usize;
        Ok(m.get(off..off + len).ok_or(Fail::Proto("bad query reply"))?.to_vec())
    }

    pub fn set(&mut self, t: &Tree, f: &Fid, class: u8, data: &[u8], w: Wait) -> Result<(), Fail> {
        let mut b = Vec::with_capacity(32 + data.len());
        b.extend_from_slice(&33u16.to_le_bytes());
        b.push(1);
        b.push(class);
        b.extend_from_slice(&(data.len() as u32).to_le_bytes());
        b.extend_from_slice(&96u16.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&f.0);
        b.extend_from_slice(data);
        self.ok(SET_INFO, Some(t), &b, 1, w).map(|_| ())
    }

    pub fn rename(&mut self, t: &Tree, f: &Fid, to: &str, replace: bool, w: Wait) -> Result<(), Fail> {
        let name = utf16(&path_of(to));
        let mut d = Vec::with_capacity(20 + name.len());
        d.push(replace as u8);
        d.extend_from_slice(&[0; 7]);
        d.extend_from_slice(&0u64.to_le_bytes());
        d.extend_from_slice(&(name.len() as u32).to_le_bytes());
        d.extend_from_slice(&name);
        self.set(t, f, 10, &d, w)
    }

    pub fn set_size(&mut self, t: &Tree, f: &Fid, size: u64, w: Wait) -> Result<(), Fail> {
        self.set(t, f, 20, &size.to_le_bytes(), w)
    }

    pub fn set_times(&mut self, t: &Tree, f: &Fid, mtime: u64, w: Wait) -> Result<(), Fail> {
        let mut d = [0u8; 40];
        d[16..24].copy_from_slice(&mtime.to_le_bytes());
        self.set(t, f, 4, &d, w)
    }

    pub fn space(&mut self, t: &Tree, f: &Fid, w: Wait) -> Result<(u64, u64), Fail> {
        let d = self.query(t, f, 2, 3, 24, w)?;
        let unit = le32(&d, 16) as u64 * le32(&d, 20) as u64;
        Ok((le64(&d, 0).saturating_mul(unit), le64(&d, 8).saturating_mul(unit)))
    }

    pub fn encrypted(&self) -> bool {
        self.encrypt_all
    }

    pub fn dialect_name(&self) -> &'static str {
        match self.dialect {
            D202 => "2.0.2",
            D210 => "2.1",
            D300 => "3.0",
            D302 => "3.0.2",
            D311 => "3.1.1",
            _ => "?",
        }
    }
}

pub fn filetime_to_unix(ft: u64) -> u64 {
    (ft / 10_000_000).saturating_sub(11_644_473_600)
}

pub fn unix_to_filetime(secs: u64) -> u64 {
    (secs + 11_644_473_600) * 10_000_000
}
