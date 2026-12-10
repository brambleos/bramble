use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::Owner;
use super::crypto::{self, Gcm, Sha256};
use crate::sync::SpinLock;
use crate::vfs::{self, Error, Id, Kind, ROOT, Vfs};

pub const DIR: [&str; 2] = ["Library", "Keychains"];
pub const FILE: &str = "network-shares";
const MAGIC: &[u8; 4] = b"BKC1";
const ROUNDS: u32 = 10_000;
const MAX_FILE: usize = 64 << 10;

struct Unlocked {
    uid: u32,
    secret: [u8; 32],
}

static KEYS: SpinLock<Vec<Unlocked>> = SpinLock::new(Vec::new());

struct Hmac {
    inner: Sha256,
    outer: Sha256,
}

impl Hmac {
    fn new(key: &[u8]) -> Self {
        let mut k = [0u8; 64];
        if key.len() > 64 {
            k[..32].copy_from_slice(&crypto::sha256(key));
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let mut inner = Sha256::new();
        let mut outer = Sha256::new();
        inner.update(&k.map(|b| b ^ 0x36));
        outer.update(&k.map(|b| b ^ 0x5c));
        Hmac { inner, outer }
    }

    fn mac(&self, data: &[u8]) -> [u8; 32] {
        let mut i = self.inner.clone();
        i.update(data);
        let mut o = self.outer.clone();
        o.update(&i.finish());
        o.finish()
    }
}

pub fn pbkdf2(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    let h = Hmac::new(password);
    let mut first = Vec::with_capacity(salt.len() + 4);
    first.extend_from_slice(salt);
    first.extend_from_slice(&1u32.to_be_bytes());
    let mut u = h.mac(&first);
    let mut out = u;
    for _ in 1..rounds {
        u = h.mac(&u);
        for (o, x) in out.iter_mut().zip(u.iter()) {
            *o ^= x;
        }
    }
    out
}

pub fn unlock(uid: u32, name: &str, password: &[u8]) {
    let mut salt = Vec::from(&b"bramble network keychain\0"[..]);
    salt.extend_from_slice(name.as_bytes());
    let secret = pbkdf2(password, &salt, ROUNDS);
    let mut keys = KEYS.lock();
    keys.retain(|k| k.uid != uid);
    keys.push(Unlocked { uid, secret });
}

fn file_key(uid: u32, salt: &[u8]) -> Option<[u8; 16]> {
    let keys = KEYS.lock();
    let k = keys.iter().find(|k| k.uid == uid)?;
    let m = crypto::hmac_sha256(&k.secret, &[b"file key", salt]);
    let mut out = [0u8; 16];
    out.copy_from_slice(&m[..16]);
    Some(out)
}

fn child(fs: &Vfs, dir: Id, name: &str) -> Result<Option<Id>, Error> {
    match fs.lookup(dir, name) {
        Ok(id) if fs.is_link(id) => Err(Error::Permission),
        Ok(id) => Ok(Some(id)),
        Err(Error::NotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

fn folder(fs: &Vfs, owner: &Owner, make: bool) -> Result<Option<Id>, Error> {
    let mut dir = fs.resolve(ROOT, &owner.home)?;
    for name in DIR {
        dir = match child(fs, dir, name)? {
            Some(id) if fs.node(id).is_some_and(|n| n.kind == Kind::Dir) => id,
            Some(_) => return Err(Error::NotDirectory),
            None if make => {
                let id = fs.create(dir, name, true, owner.uid, owner.gid)?;
                fs.set_mode(id, 0o700)?;
                id
            }
            None => return Ok(None),
        };
    }
    Ok(Some(dir))
}

fn load(owner: &Owner) -> Result<Vec<u8>, Error> {
    vfs::with(|fs| {
        let Some(dir) = folder(fs, owner, false)? else { return Ok(Vec::new()) };
        let Some(id) = child(fs, dir, FILE)? else { return Ok(Vec::new()) };
        let n = fs.node(id).ok_or(Error::NotFound)?;
        if n.kind != Kind::File || n.nlink != 1 || n.len as usize > MAX_FILE {
            return Err(Error::Permission);
        }
        fs.read(id)
    })
    .unwrap_or(Err(Error::Busy))
}

fn store(owner: &Owner, data: &[u8]) -> Result<(), Error> {
    vfs::with(|fs| {
        let dir = folder(fs, owner, true)?.ok_or(Error::NotFound)?;
        let temp = alloc::format!("{FILE}.new");
        if let Ok(old) = fs.lookup(dir, &temp) {
            fs.remove(old, false)?;
        }
        let id = fs.create(dir, &temp, false, 0, 0)?;
        fs.set_owner(id, 0, 0)?;
        fs.set_mode(id, 0o600)?;
        fs.write(id, data, false)?;
        fs.flush(id)?;
        if let Ok(old) = fs.lookup(dir, FILE) {
            fs.remove(old, false)?;
        }
        fs.rename(id, dir, FILE)
    })
    .unwrap_or(Err(Error::Busy))
}

fn open(owner: &Owner) -> Result<Vec<(String, String, String)>, &'static str> {
    let raw = load(owner).map_err(|e| e.text())?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    if raw.len() < 4 + 16 + 12 + 16 || &raw[..4] != MAGIC {
        return Err("the keychain file is not one this system wrote");
    }
    let (salt, rest) = raw[4..].split_at(16);
    let (nonce, rest) = rest.split_at(12);
    let (tag, body) = rest.split_at(16);
    let key = file_key(owner.uid, salt).ok_or("the keychain is locked; log in again with your password")?;
    let mut text = body.to_vec();
    if !Gcm::new(&key).open(nonce, MAGIC, &mut text, tag) {
        return Err("the keychain was made with another login password");
    }
    let s = String::from_utf8(text).map_err(|_| "the keychain is damaged")?;
    Ok(s.lines().filter_map(|l| {
        let mut p = l.splitn(3, '\t');
        Some((unescape(p.next()?), unescape(p.next()?), unescape(p.next()?)))
    }).collect())
}

fn seal(owner: &Owner, entries: &[(String, String, String)]) -> Result<(), &'static str> {
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    super::sys::random(&mut salt);
    super::sys::random(&mut nonce);
    let key = file_key(owner.uid, &salt).ok_or("the keychain is locked; log in again with your password")?;
    let mut text = String::new();
    for (s, u, p) in entries {
        text += &alloc::format!("{}\t{}\t{}\n", escape(s), escape(u), escape(p));
    }
    let mut body = text.into_bytes();
    let tag = Gcm::new(&key).seal(&nonce, MAGIC, &mut body);
    let mut out = Vec::with_capacity(48 + body.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&tag);
    out.extend_from_slice(&body);
    store(owner, &out).map_err(|e| e.text())
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n")
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn find(owner: &Owner, server: &str, user: &str) -> Option<String> {
    open(owner).ok()?.into_iter().find(|(s, u, _)| s.eq_ignore_ascii_case(server) && u.eq_ignore_ascii_case(user)).map(|e| e.2)
}

pub fn save(owner: &Owner, server: &str, user: &str, password: &str) -> Result<(), &'static str> {
    let mut list = open(owner).unwrap_or_default();
    list.retain(|(s, u, _)| !(s.eq_ignore_ascii_case(server) && u.eq_ignore_ascii_case(user)));
    list.push((server.to_string(), user.to_string(), password.to_string()));
    seal(owner, &list)
}

pub fn forget(owner: &Owner, server: &str, user: Option<&str>) -> Result<usize, &'static str> {
    let mut list = open(owner)?;
    let before = list.len();
    list.retain(|(s, u, _)| !(s.eq_ignore_ascii_case(server) && user.is_none_or(|n| u.eq_ignore_ascii_case(n))));
    let gone = before - list.len();
    if gone > 0 {
        seal(owner, &list)?;
    }
    Ok(gone)
}

pub fn list(owner: &Owner) -> Result<Vec<(String, String)>, &'static str> {
    Ok(open(owner)?.into_iter().map(|(s, u, _)| (s, u)).collect())
}
