use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

pub type Wait<'a> = &'a mut dyn FnMut(u64) -> bool;

#[derive(Clone, PartialEq, Debug)]
pub enum Fail {
    Lost,
    TimedOut,
    Interrupted,
    Connect(&'static str),
    Auth,
    Status(u32),
    Nfs(u32),
    Mount(u32),
    Rpc(&'static str),
    Proto(&'static str),
    Signature,
    Encryption,
    Unsupported,
}

impl Fail {
    pub fn text(&self) -> String {
        use alloc::format;
        match self {
            Fail::Lost => String::from("the server closed the connection"),
            Fail::TimedOut => String::from("the server did not answer in time"),
            Fail::Interrupted => String::from("interrupted"),
            Fail::Connect(why) => format!("could not connect: {why}"),
            Fail::Auth => String::from("the user name or password is not correct"),
            Fail::Status(s) => format!("{} (status {s:#010x})", status_text(*s)),
            Fail::Nfs(s) => format!("{} (NFS error {s})", nfs_text(*s)),
            Fail::Mount(s) => format!("{} (mount error {s})", nfs_text(*s)),
            Fail::Rpc(why) => format!("RPC failed: {why}"),
            Fail::Proto(why) => format!("protocol error: {why}"),
            Fail::Signature => String::from("a reply had a bad signature"),
            Fail::Encryption => String::from("a reply could not be decrypted"),
            Fail::Unsupported => String::from("not supported by this kind of server"),
        }
    }

    pub fn dropped(&self) -> bool {
        matches!(self, Fail::Lost | Fail::TimedOut | Fail::Signature | Fail::Encryption | Fail::Proto(_))
            || matches!(self, Fail::Status(s) if [0xC000_0128, 0xC000_00C9, 0xC000_0203, 0xC000_035C].contains(s))
    }
}

pub fn status_text(s: u32) -> &'static str {
    match s {
        0xC000_0022 => "access denied",
        0xC000_006D => "logon failure",
        0xC000_006E => "account restriction",
        0xC000_0072 => "account disabled",
        0xC000_0071 => "password expired",
        0xC000_00CC => "no such share",
        0xC000_0034 | 0xC000_000F => "no such file",
        0xC000_003A => "no such folder",
        0xC000_0035 => "the name is taken",
        0xC000_0101 => "the folder is not empty",
        0xC000_0103 => "not a folder",
        0xC000_00BA => "it is a folder",
        0xC000_0043 => "the file is in use",
        0xC000_007F => "the disk is full",
        0xC000_00A2 => "the share is read-only",
        0xC000_0033 => "the name is not valid",
        0xC000_00BB => "not supported",
        0xC000_0056 => "the file is being deleted",
        0xC000_0128 | 0xC000_00C9 | 0xC000_0203 | 0xC000_035C => "the session ended",
        0xC000_0010 => "invalid device request",
        0xC000_000D => "invalid parameter",
        0xC000_0205 => "the server is out of resources",
        0xC000_015B => "logon type not granted",
        0xC000_0199 => "logon refused for guest",
        0xC000_A000 => "invalid signature",
        _ => "the server refused",
    }
}

pub fn nfs_text(s: u32) -> &'static str {
    match s {
        1 => "not owner",
        2 => "no such file or folder",
        5 => "I/O error",
        6 => "no such device",
        13 => "permission denied",
        17 => "the name is taken",
        18 => "cross-device link",
        20 => "not a folder",
        21 => "it is a folder",
        22 => "invalid argument",
        27 => "file too large",
        28 => "no space left",
        30 => "read-only file system",
        63 => "name too long",
        66 => "the folder is not empty",
        69 => "quota exceeded",
        70 => "stale file handle",
        10001 => "bad file handle",
        10004 => "not supported",
        10006 => "server fault",
        10008 => "the server is busy",
        _ => "the server refused",
    }
}

pub trait Link: Send {
    fn send(&mut self, data: &[u8], w: Wait) -> Result<(), Fail>;
    fn recv(&mut self, max: usize, w: Wait) -> Result<Vec<u8>, Fail>;
}

pub struct Stream {
    link: Box<dyn Link>,
    buf: Vec<u8>,
    at: usize,
}

impl Stream {
    pub fn new(link: Box<dyn Link>) -> Self {
        Self { link, buf: Vec::new(), at: 0 }
    }

    pub fn send(&mut self, data: &[u8], w: Wait) -> Result<(), Fail> {
        self.link.send(data, w)
    }

    pub fn exact(&mut self, n: usize, w: Wait) -> Result<Vec<u8>, Fail> {
        let mut out = Vec::new();
        out.try_reserve(n).map_err(|_| Fail::Proto("a reply is too big for memory"))?;
        while out.len() < n {
            if self.at >= self.buf.len() {
                self.buf = self.link.recv((n - out.len()).clamp(4096, 256 << 10), w)?;
                self.at = 0;
            }
            let take = (n - out.len()).min(self.buf.len() - self.at);
            out.extend_from_slice(&self.buf[self.at..self.at + take]);
            self.at += take;
        }
        Ok(out)
    }
}

pub fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|c| c.to_le_bytes()).collect()
}

pub fn from_utf16(b: &[u8]) -> String {
    let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    char::decode_utf16(units).map(|c| c.unwrap_or('\u{fffd}')).collect()
}

pub fn le16(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}

pub fn le32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

pub fn le64(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8).map_or(0, |s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}
