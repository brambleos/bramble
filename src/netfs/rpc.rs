use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use super::link::{Fail, Link, Stream, Wait};

const RECORD_MAX: usize = 8 << 20;

pub struct Xdr(pub Vec<u8>);

impl Xdr {
    pub fn new() -> Self {
        Xdr(Vec::with_capacity(128))
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.u32(v as u32)
    }

    pub fn fixed(&mut self, d: &[u8]) -> &mut Self {
        self.0.extend_from_slice(d);
        while !self.0.len().is_multiple_of(4) {
            self.0.push(0);
        }
        self
    }

    pub fn opaque(&mut self, d: &[u8]) -> &mut Self {
        self.u32(d.len() as u32);
        self.fixed(d)
    }

    pub fn string(&mut self, s: &str) -> &mut Self {
        self.opaque(s.as_bytes())
    }
}

pub struct Dec<'a> {
    pub b: &'a [u8],
    pub at: usize,
}

impl<'a> Dec<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Dec { b, at: 0 }
    }

    pub fn u32(&mut self) -> Result<u32, Fail> {
        let v = self.b.get(self.at..self.at + 4).ok_or(Fail::Rpc("short reply"))?;
        self.at += 4;
        Ok(u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
    }

    pub fn u64(&mut self) -> Result<u64, Fail> {
        Ok((self.u32()? as u64) << 32 | self.u32()? as u64)
    }

    pub fn bool(&mut self) -> Result<bool, Fail> {
        Ok(self.u32()? != 0)
    }

    pub fn fixed(&mut self, n: usize) -> Result<&'a [u8], Fail> {
        let v = self.b.get(self.at..self.at + n).ok_or(Fail::Rpc("short reply"))?;
        self.at += n.next_multiple_of(4);
        Ok(v)
    }

    pub fn opaque(&mut self) -> Result<&'a [u8], Fail> {
        let n = self.u32()? as usize;
        self.fixed(n)
    }

    pub fn string(&mut self) -> Result<String, Fail> {
        Ok(String::from_utf8_lossy(self.opaque()?).into_owned())
    }

    pub fn skip(&mut self, n: usize) -> Result<(), Fail> {
        self.fixed(n).map(|_| ())
    }
}

#[derive(Clone)]
pub enum Cred {
    None,
    Sys { uid: u32, gid: u32, gids: Vec<u32>, host: String },
}

impl Cred {
    fn encode(&self, x: &mut Xdr) {
        match self {
            Cred::None => {
                x.u32(0).u32(0);
            }
            Cred::Sys { uid, gid, gids, host } => {
                let mut body = Xdr::new();
                body.u32(super::sys::unix_time() as u32).string(host).u32(*uid).u32(*gid).u32(gids.len().min(16) as u32);
                for g in gids.iter().take(16) {
                    body.u32(*g);
                }
                x.u32(1).opaque(&body.0);
            }
        }
    }
}

pub struct Rpc {
    io: Stream,
    xid: u32,
    pub prog: u32,
    pub vers: u32,
    pub cred: Cred,
}

impl Rpc {
    pub fn new(link: Box<dyn Link>, prog: u32, vers: u32, cred: Cred) -> Self {
        let mut seed = [0u8; 4];
        super::sys::random(&mut seed);
        Rpc { io: Stream::new(link), xid: u32::from_le_bytes(seed), prog, vers, cred }
    }

    pub fn send(&mut self, proc_: u32, args: &[u8], w: Wait) -> Result<u32, Fail> {
        self.xid = self.xid.wrapping_add(1);
        let mut x = Xdr::new();
        x.u32(0).u32(self.xid).u32(0).u32(2).u32(self.prog).u32(self.vers).u32(proc_);
        self.cred.encode(&mut x);
        x.u32(0).u32(0);
        x.0.extend_from_slice(args);
        let len = (x.0.len() - 4) as u32;
        x.0[..4].copy_from_slice(&(0x8000_0000 | len).to_be_bytes());
        self.io.send(&x.0, w)?;
        Ok(self.xid)
    }

    pub fn receive(&mut self, w: Wait) -> Result<(u32, Vec<u8>), Fail> {
        let mut msg = Vec::new();
        loop {
            let h = self.io.exact(4, w)?;
            let word = u32::from_be_bytes([h[0], h[1], h[2], h[3]]);
            let len = (word & 0x7fff_ffff) as usize;
            if msg.len() + len > RECORD_MAX {
                return Err(Fail::Rpc("reply too long"));
            }
            msg.extend_from_slice(&self.io.exact(len, w)?);
            if word & 0x8000_0000 != 0 {
                break;
            }
        }
        let mut d = Dec::new(&msg);
        let xid = d.u32()?;
        if d.u32()? != 1 {
            return Err(Fail::Rpc("not a reply"));
        }
        match d.u32()? {
            0 => {}
            1 => {
                return Err(match d.u32()? {
                    0 => Fail::Rpc("the server does not speak RPC version 2"),
                    _ => match d.u32()? {
                        1 | 2 => Fail::Rpc("bad credentials"),
                        3 | 4 => Fail::Rpc("the server rejected the credentials"),
                        5 => Fail::Rpc("the server wants stronger authentication (Kerberos?)"),
                        _ => Fail::Rpc("authentication failed"),
                    },
                });
            }
            _ => return Err(Fail::Rpc("bad reply")),
        }
        let _flavor = d.u32()?;
        let _ = d.opaque()?;
        let status = d.u32()?;
        let err = match status {
            0 => None,
            1 => Some("the program is not available on the server"),
            2 => Some("the server does not support this version"),
            3 => Some("the procedure is not available"),
            4 => Some("the server could not decode the call"),
            _ => Some("the server failed"),
        };
        if let Some(e) = err {
            return Err(Fail::Rpc(e));
        }
        let at = d.at;
        Ok((xid, msg.split_off(at)))
    }

    pub fn call(&mut self, proc_: u32, args: &[u8], w: Wait) -> Result<Vec<u8>, Fail> {
        let id = self.send(proc_, args, w)?;
        loop {
            let (xid, body) = self.receive(w)?;
            if xid == id {
                return Ok(body);
            }
        }
    }
}

pub fn getport(link: Box<dyn Link>, prog: u32, vers: u32, w: Wait) -> Result<u16, Fail> {
    let mut r = Rpc::new(link, 100000, 2, Cred::None);
    let mut a = Xdr::new();
    a.u32(prog).u32(vers).u32(6).u32(0);
    let body = r.call(3, &a.0, w)?;
    let port = Dec::new(&body).u32()?;
    if port == 0 || port > 65535 {
        return Err(Fail::Rpc("the service is not registered with the server's portmapper"));
    }
    Ok(port as u16)
}
