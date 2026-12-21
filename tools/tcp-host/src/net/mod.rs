pub mod tun {
    //! No tunnel on the host: the cap the TCP MSS bows to is the plain Ethernet size.
    pub fn min_mtu() -> u16 {
        1500
    }
}

#[path = "../../../../src/net/tcp.rs"]
pub mod tcp;
#[path = "../../../../src/net/udp.rs"]
pub mod udp;
#[path = "../../../../src/net/wire.rs"]
pub mod wire;
#[path = "../../../../src/net/mcast.rs"]
pub mod mcast;

pub type Ip = [u8; 4];
pub type Ip6 = [u8; 16];

pub mod ipv6 {
    use super::{Ip, Ip6};

    pub fn v4(a: &Ip6) -> Option<Ip> {
        (a[..10] == [0; 10] && a[10] == 0xFF && a[11] == 0xFF).then(|| [a[12], a[13], a[14], a[15]])
    }

    pub fn mapped(ip: Ip) -> Ip6 {
        let mut a = [0u8; 16];
        a[10] = 0xFF;
        a[11] = 0xFF;
        a[12..].copy_from_slice(&ip);
        a
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Reset,
    Refused,
    TimedOut,
    Closed,
    Busy,
}

#[derive(Clone)]
pub struct Packet {
    pub from: Ip6,
    pub port: u16,
    pub scope: u32,
    pub hops: u8,
    pub data: Vec<u8>,
    pub to: Ip6,
    pub link: u32,
    pub tos: u8,
}
