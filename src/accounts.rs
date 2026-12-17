use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::crypt;
use crate::sync::SpinLock;

static TEXT: &str = include_str!(concat!(env!("OUT_DIR"), "/accounts"));
static DEFAULT: &str = include_str!(concat!(env!("OUT_DIR"), "/default-accounts"));
const DUMMY: &str = "$6$rounds=20000$NoSuchAccount000$";
const ROUNDS: u32 = 20000;
const SALT: usize = 16;
const ALPHABET: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
pub const FILE: &str = "accounts";
pub const MIN_PASSWORD: usize = 8;
const MAX_ACCOUNTS: usize = 64;
const FIRST_UID: u32 = 1000;

/// The user the kernel decoders run as. It has no entry in the account store,
/// so it never appears in Users and Groups; this is the one uid that every
/// place that shows a user name maps back to the word instead of the number.
pub const NOBODY_UID: u32 = 65534;

/// The name to show for a uid: the account's name, `nobody` for the decoder
/// uid, and the number for anything else.
pub fn name_for(uid: u32) -> String {
    if uid == NOBODY_UID {
        return String::from("nobody");
    }
    list().iter().find(|a| a.uid == uid).map_or_else(|| uid.to_string(), |a| a.name.to_string())
}
pub const SHELL: &str = "/bin/zsh";
const HEADER: &str = "# Bramble accounts: name:hash:uid:gid:comment:home:shell, the shell as set with chsh. Delete this file to go back to the accounts built into the kernel.\n";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Account {
    pub name: &'static str,
    pub uid: u32,
    pub gid: u32,
    pub home: &'static str,
}

impl Account {
    pub fn has_default_password(&self) -> bool {
        let Some(hash) = hash_of(self.name) else { return false };
        DEFAULT.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split(':').nth(1)).any(|h| h == hash)
    }

    pub fn is_admin(&self) -> bool {
        self.uid == 0
    }
}

struct Entry {
    account: Account,
    hash: String,
    comment: String,
    shell: String,
}

struct Store {
    entries: Vec<Entry>,
    ready: bool,
}

static STORE: SpinLock<Store> = SpinLock::new(Store { entries: Vec::new(), ready: false });
static INTERNED: SpinLock<Vec<&'static str>> = SpinLock::new(Vec::new());
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn intern(s: &str) -> &'static str {
    let mut pool = INTERNED.lock();
    if let Some(found) = pool.iter().find(|p| **p == s) {
        return found;
    }
    let leaked: &'static str = alloc::boxed::Box::leak(s.to_string().into_boxed_str());
    pool.push(leaked);
    leaked
}

fn parse_line(line: &str, chosen: bool) -> Option<Entry> {
    let f: Vec<&str> = line.split(':').collect();
    if f.len() != 7 || !valid_name(f[0]) || !f[1].starts_with("$6$") {
        return None;
    }
    let uid = f[2].parse().ok()?;
    let gid = f[3].parse().ok()?;
    let home = if f[5].starts_with('/') && !f[5].split('/').any(|c| c == "..") { f[5] } else { "/" };
    Some(Entry {
        account: Account { name: intern(f[0]), uid, gid, home: intern(home) },
        hash: f[1].to_string(),
        comment: f[4].to_string(),
        shell: if chosen || f[6] != "/bin/sh" { f[6].to_string() } else { SHELL.to_string() },
    })
}

fn parse(text: &str) -> Result<Vec<Entry>, String> {
    let mut out: Vec<Entry> = Vec::new();
    let chosen = text.starts_with(HEADER);
    for (n, line) in text.lines().map(str::trim).enumerate() {
        if line.is_empty() || line.starts_with('#') || line == "end" {
            continue;
        }
        let e = parse_line(line, chosen).ok_or_else(|| format!("line {} is damaged", n + 1))?;
        if out.iter().any(|o| o.account.name == e.account.name || o.account.uid == e.account.uid) {
            return Err(format!("line {} repeats a name or uid", n + 1));
        }
        out.push(e);
        if out.len() > MAX_ACCOUNTS {
            return Err(format!("more than {MAX_ACCOUNTS} accounts"));
        }
    }
    if !out.iter().any(|e| e.account.uid == 0) {
        return Err("there is no root account".to_string());
    }
    Ok(out)
}

fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    let mut s = STORE.lock();
    if !s.ready {
        s.entries = TEXT.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).filter_map(|l| parse_line(l, false)).collect();
        s.ready = true;
    }
    f(&mut s)
}

pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && (b[0].is_ascii_lowercase() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

fn changed() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn list() -> Vec<Account> {
    with(|s| s.entries.iter().map(|e| e.account).collect())
}

pub fn count() -> usize {
    with(|s| s.entries.len())
}

pub fn each(mut f: impl FnMut(&Account)) {
    for a in list() {
        f(&a);
    }
}

pub fn find(name: &str) -> Option<Account> {
    with(|s| s.entries.iter().find(|e| e.account.name == name).map(|e| e.account))
}

pub fn by_uid(uid: u32) -> Option<Account> {
    with(|s| s.entries.iter().find(|e| e.account.uid == uid).map(|e| e.account))
}

pub fn shell(uid: u32) -> String {
    with(|s| s.entries.iter().find(|e| e.account.uid == uid).map(|e| e.shell.clone())).filter(|s| !s.is_empty()).unwrap_or_else(|| SHELL.to_string())
}

pub fn set_shell(name: &str, shell: &str) -> Result<(), String> {
    with(|s| {
        let e = s.entries.iter_mut().find(|e| e.account.name == name).ok_or_else(|| format!("there is no user {name}"))?;
        e.shell = shell.to_string();
        Ok::<(), String>(())
    })?;
    changed();
    Ok(())
}

pub fn shadow_text() -> String {
    with(|s| s.entries.iter().map(|e| format!("{}:{}:19000:0:99999:7:::\n", e.account.name, e.hash)).collect())
}

fn hash_of(name: &str) -> Option<String> {
    with(|s| s.entries.iter().find(|e| e.account.name == name).map(|e| e.hash.clone()))
}

// The Wyse starts its loop before its disk has answered: the volume with the
// saved accounts arrives over USB or SATA seconds later. Until then only the
// accounts built into the kernel are known, with their default passwords, so
// nobody may log in on them. The Pi's card is attached before its first prompt.
#[cfg(feature = "wyse")]
static SETTLED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The accounts in force are the ones to use: the startup volume has been read,
/// or has been given up on.
pub fn settle() {
    #[cfg(feature = "wyse")]
    SETTLED.store(true, core::sync::atomic::Ordering::Release);
}

/// Whether a password may be checked yet (see [`settle`]).
pub fn settled() -> bool {
    #[cfg(feature = "wyse")]
    return SETTLED.load(core::sync::atomic::Ordering::Acquire);
    #[cfg(not(feature = "wyse"))]
    true
}

pub fn login(name: &str, password: &[u8]) -> Option<Account> {
    if !settled() {
        return None;
    }
    let found = with(|s| s.entries.iter().find(|e| e.account.name == name).map(|e| (e.account, e.hash.clone())));
    let ok = crypt::verify(password, found.as_ref().map_or(DUMMY, |f| f.1.as_str()));
    let (account, hash) = found.filter(|_| ok)?;
    let account = (hash_of(account.name).as_deref() == Some(hash.as_str())).then_some(account)?;
    crate::netfs::keychain::unlock(account.uid, account.name, password);
    Some(account)
}

pub const SUDOERS: &str = "sudoers";
static ADMINS: crate::sync::SpinLock<Vec<String>> = crate::sync::SpinLock::new(Vec::new());

pub fn load_sudoers(text: &str) -> usize {
    let names: Vec<String> = text.lines().map(str::trim).filter(|l| !l.starts_with('#') && valid_name(l)).map(String::from).collect();
    let n = names.len();
    *ADMINS.lock() = names;
    changed();
    n
}

pub fn listed_sudoer(name: &str) -> bool {
    ADMINS.lock().iter().any(|n| n == name)
}

pub fn may_sudo(a: &Account) -> bool {
    a.uid == 0 || listed_sudoer(a.name)
}

pub fn set_sudoer(name: &str, on: bool) -> Result<Saved, String> {
    if find(name).is_none() && on {
        return Err(format!("there is no user {name}"));
    }
    let before = ADMINS.lock().clone();
    let text = {
        let mut list = ADMINS.lock();
        list.retain(|n| n != name);
        if on {
            list.push(String::from(name));
        }
        let mut t = String::from("# Users who may run commands as root with sudo, one per line.\n");
        for n in list.iter() {
            t.push_str(n);
            t.push('\n');
        }
        t
    };
    let can = crate::vfs::with(|v| v.can_save()).unwrap_or(false);
    if can {
        let result = crate::vfs::with(|v| v.save(SUDOERS, text.as_bytes())).unwrap_or(Err(crate::vfs::Error::Busy));
        if let Err(e) = result {
            *ADMINS.lock() = before;
            return Err(crate::shell::unavail::write_refused(e.text()));
        }
    }
    changed();
    Ok(if can { Saved::Card } else { Saved::Memory })
}

pub fn load_card(text: &str) -> Result<usize, String> {
    let entries = parse(text)?;
    let n = entries.len();
    with(|s| s.entries = entries);
    changed();
    Ok(n)
}

pub fn to_text() -> String {
    let mut out = String::from(HEADER);
    with(|s| {
        for e in &s.entries {
            out.push_str(&format!("{}:{}:{}:{}:{}:{}:{}\n", e.account.name, e.hash, e.account.uid, e.account.gid, e.comment, e.account.home, e.shell));
        }
    });
    out.push_str("end\n");
    out
}

pub fn new_hash(password: &[u8]) -> Result<String, String> {
    check_password(password)?;
    let mut raw = [0u8; SALT];
    crate::syscall::getrandom(&mut raw);
    let salt: String = raw.iter().map(|b| ALPHABET[(*b & 63) as usize] as char).collect();
    let setting = format!("$6$rounds={ROUNDS}${salt}$");
    let hash = crypt::crypt(password, &setting).ok_or("the password could not be hashed")?;
    core::str::from_utf8(hash.as_bytes()).map(str::to_string).map_err(|_| "the password could not be hashed".to_string())
}

pub fn check_password(password: &[u8]) -> Result<(), String> {
    if password.len() < MIN_PASSWORD {
        return Err(format!("use at least {MIN_PASSWORD} characters"));
    }
    if password.len() > crypt::MAX_PASSWORD {
        return Err(format!("use at most {} characters", crypt::MAX_PASSWORD));
    }
    if password.iter().any(|b| !(0x20..0x7F).contains(b)) {
        return Err("use letters, digits, spaces and punctuation only".to_string());
    }
    Ok(())
}

pub fn set_hash(name: &str, hash: String) -> Result<(), String> {
    with(|s| {
        let e = s.entries.iter_mut().find(|e| e.account.name == name).ok_or_else(|| format!("there is no user {name}"))?;
        e.hash = hash;
        Ok::<(), String>(())
    })?;
    changed();
    Ok(())
}

pub fn add(name: &str, hash: String) -> Result<Account, String> {
    if !valid_name(name) {
        return Err(format!("{name} is not a valid user name: use lower-case letters, digits, - and _, starting with a letter"));
    }
    let account = with(|s| {
        if s.entries.iter().any(|e| e.account.name == name) {
            return Err(format!("{name} already exists"));
        }
        if s.entries.len() >= MAX_ACCOUNTS {
            return Err(format!("there are already {MAX_ACCOUNTS} users"));
        }
        let uid = s.entries.iter().map(|e| e.account.uid.max(e.account.gid)).filter(|u| *u >= FIRST_UID).max().map_or(FIRST_UID, |u| u + 1);
        let account = Account { name: intern(name), uid, gid: uid, home: intern(&format!("/home/{name}")) };
        s.entries.push(Entry { account, hash, comment: name.to_string(), shell: SHELL.to_string() });
        Ok(account)
    })?;
    changed();
    Ok(account)
}

pub fn remove(name: &str) -> Result<Account, String> {
    let account = with(|s| {
        let i = s.entries.iter().position(|e| e.account.name == name).ok_or_else(|| format!("there is no user {name}"))?;
        if s.entries[i].account.uid == 0 {
            return Err("the root account cannot be deleted".to_string());
        }
        Ok(s.entries.remove(i).account)
    })?;
    changed();
    Ok(account)
}

fn restore(text: &str) {
    if let Ok(entries) = parse(text) {
        with(|s| s.entries = entries);
        changed();
    }
}

pub enum Saved {
    Card,
    Memory,
}

pub fn change(f: impl FnOnce() -> Result<(), String>) -> Result<Saved, String> {
    let before = to_text();
    f()?;
    let text = to_text();
    let can = crate::vfs::with(|v| v.can_save()).unwrap_or(false);
    if can {
        let result = crate::vfs::with(|v| v.save(FILE, text.as_bytes())).unwrap_or(Err(crate::vfs::Error::Busy));
        if let Err(e) = result {
            restore(&before);
            return Err(crate::shell::unavail::write_refused(e.text()));
        }
    }
    crate::ramfs::refresh_accounts();
    crate::vfs::with(|v| v.bind_homes());
    Ok(if can { Saved::Card } else { Saved::Memory })
}
