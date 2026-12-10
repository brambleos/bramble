use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use crate::link::{Fail, Link, Wait};

pub struct HostLink(pub TcpStream);

impl HostLink {
    pub fn open(addr: &str) -> Box<dyn crate::link::Link> {
        let s = TcpStream::connect(addr).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.set_nodelay(true).unwrap();
        Box::new(HostLink(s))
    }
}

impl Link for HostLink {
    fn send(&mut self, data: &[u8], _w: Wait) -> Result<(), Fail> {
        self.0.write_all(data).map_err(|_| Fail::Lost)
    }

    fn recv(&mut self, max: usize, _w: Wait) -> Result<Vec<u8>, Fail> {
        let mut b = vec![0u8; max];
        match self.0.read(&mut b) {
            Ok(0) => Err(Fail::Lost),
            Ok(n) => {
                b.truncate(n);
                Ok(b)
            }
            Err(_) => Err(Fail::TimedOut),
        }
    }
}
