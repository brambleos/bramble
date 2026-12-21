pub type Ip = [u8; 4];

#[derive(Clone, Copy)]
pub struct Link<'a> {
    pub wired: bool,
    pub up: bool,
    pub addr: Option<(Ip, u8)>,
    pub gateway: Option<Ip>,
    /// Prefixes routed through this interface by its owner. A tunnel keeps a list of
    /// them (the AllowedIPs of its configuration); a physical link holds the ones an
    /// `ip route add` named, with the next hop to use. An empty list costs this walk nothing.
    pub routes: &'a [(Ip, u8)],
    /// Static routes with a next hop of their own, the `ip route add NET via GW dev IF`
    /// rows. A tunnel never has one (its packets leave by the tunnel itself), a physical
    /// link answers for its neighbours' gateway. The address in the third slot is the
    /// hop, and it replaces the packet's destination as the next address to reach.
    pub static_routes: &'a [(Ip, u8, Ip)],
    /// Whether the interface answers for its routes itself: a layer-3 interface sends
    /// the packet as it is, so a match here needs no gateway and no address resolution.
    pub l3: bool,
}

fn same_net(a: Ip, b: Ip, prefix: u8) -> bool {
    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix.min(32) as u32) };
    u32::from_be_bytes(a) & mask == u32::from_be_bytes(b) & mask
}

pub fn ranked(n: usize, wired: impl Fn(usize) -> bool + Copy) -> impl Iterator<Item = usize> {
    (0..n).filter(move |&i| wired(i)).chain((0..n).filter(move |&i| !wired(i)))
}

/// The interface a packet leaves by, its next hop and its own source address. Of every
/// interface that could carry the packet the one with the longest matching prefix wins,
/// which is what lets a tunnel hold `0.0.0.0/0` while a `/32` added for one host still
/// leaves by the link that has that host, and what lets a tunnel's own subnet lose to
/// the physical net the same machine also stands on. A tie goes to the better-ranked
/// interface, wired before wireless, as it did when only on-link nets were known.
pub fn choose<'a>(n: usize, link: impl Fn(usize) -> Link<'a> + Copy, src: Option<Ip>, dst: Ip) -> Option<(usize, Ip, Ip)> {
    let mut best: Option<(u8, bool, usize, Ip, Ip)> = None;
    for i in ranked(n, move |i| link(i).wired) {
        let l = link(i);
        let Some((ip, prefix)) = l.addr.filter(|_| l.up) else { continue };
        if src.is_some_and(|s| s != ip) {
            continue;
        }
        let mut cand: Option<(u8, Ip, bool)> = None;
        if same_net(dst, ip, prefix) {
            cand = Some((prefix, dst, false));
        }
        if !l.l3 && dst == [255; 4] {
            cand = Some((prefix.max(cand.map_or(0, |c| c.0)), dst, false));
        }
        // A written route is admitted when it is longer, or when it is as long as
        // and steadier than what the link had, a `/0` included, which matches every
        // address and would never win a `>` contest with an on-link prefix of the
        // same written length. A gateway stays the last choice of the link.
        let better = |len: u8, from_gw: bool, cur: Option<(u8, Ip, bool)>| -> bool {
            match cur {
                None => true,
                Some((cl, _, cg)) => len > cl || (len == cl && cg && !from_gw),
            }
        };
        for &(net, len) in l.routes {
            if better(len, false, cand) && same_net(dst, net, len) {
                cand = Some((len, dst, false));
            }
        }
        for &(net, len, hop) in l.static_routes {
            if better(len, false, cand) && same_net(dst, net, len) {
                cand = Some((len, hop, false));
            }
        }
        if cand.is_none()
            && let Some(g) = l.gateway
        {
            // A gateway is only a guess of where anything unseen goes, so it loses
            // a tie against any written route, and it was written by an owner.
            cand = Some((0, g, true));
        }
        if let Some((len, hop, from_gw)) = cand
            && best.as_ref().is_none_or(|(bl, bg, _, _, _)| len > *bl || (len == *bl && !from_gw && *bg))
        {
            best = Some((len, from_gw, i, hop, ip));
        }
    }
    best.map(|(_, _, i, hop, ip)| (i, hop, ip))
}
