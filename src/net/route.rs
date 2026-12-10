pub type Ip = [u8; 4];

#[derive(Clone, Copy, Debug)]
pub struct Link {
    pub wired: bool,
    pub up: bool,
    pub addr: Option<(Ip, u8)>,
    pub gateway: Option<Ip>,
}

fn same_net(a: Ip, b: Ip, prefix: u8) -> bool {
    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix.min(32) as u32) };
    u32::from_be_bytes(a) & mask == u32::from_be_bytes(b) & mask
}

pub fn ranked(n: usize, wired: impl Fn(usize) -> bool + Copy) -> impl Iterator<Item = usize> {
    (0..n).filter(move |&i| wired(i)).chain((0..n).filter(move |&i| !wired(i)))
}

pub fn choose(n: usize, link: impl Fn(usize) -> Link + Copy, src: Option<Ip>, dst: Ip) -> Option<(usize, Ip, Ip)> {
    let mut via_gateway = None;
    for i in ranked(n, move |i| link(i).wired) {
        let l = link(i);
        let Some((ip, prefix)) = l.addr.filter(|_| l.up) else { continue };
        if src.is_some_and(|s| s != ip) {
            continue;
        }
        if same_net(dst, ip, prefix) || dst == [255; 4] {
            return Some((i, dst, ip));
        }
        if via_gateway.is_none()
            && let Some(g) = l.gateway
        {
            via_gateway = Some((i, g, ip));
        }
    }
    via_gateway
}
