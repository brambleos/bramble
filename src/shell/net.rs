use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::{Ctx, Out, here, locate, may_add, may_unlink, opts, usage_error, write_file};
use super::pkg::card;
use crate::net::{self, Error, Info, Ip, Ip6, Tcp, dns, ipv6, show, show_any};
use crate::vfs::{self, Kind, Vfs};
use crate::{print, println, smp, timer};

const CONNECT_US: u64 = 15_000_000;
const IO_US: u64 = 30_000_000;
/// How long a transfer may go without handing the loop back: half the pass budget,
/// enforced here rather than as a read timeout, which is a deadline for one read.
const STEP_US: u64 = 5_000;
const HEADER_MAX: usize = 32 << 10;
const REDIRECTS: usize = 10;
/// What a body that stays in memory may grow to. A body written to the volume as it
/// arrives is bounded by the volume instead. A package is the one body fetched with
/// a higher ceiling, `fetch_package`.
const FILE_MAX: usize = 64 << 20;
const CHUNK: usize = 16 << 10;
const PING_LINGER_US: u64 = 2_000_000;
const PING_MAX: usize = 1472;
const PING6_MAX: usize = 1452;

type Fail = (i32, String);

/// How long a command under a shell leaves the core at least when its socket is dry.
const DRY_US: u64 = 500;

fn wait(ctx: &mut Ctx, until: u64) -> bool {
    if ctx.poll() {
        return true;
    }
    if crate::fiber::running() {
        // A command under a shell of its own. While data flows the stack asks to be looked at
        // "now", and sleeping until now is no sleep: the command span through its turns inside
        // one pass, and nothing else ran the network that it was waiting for. Leave the core;
        // the next packet wakes the shell, and so does the time.
        crate::fiber::wait(until.max(timer::deadline_us(DRY_US)));
    } else {
        ctx.sleep_until(until);
    }
    ctx.poll()
}

fn say(ctx: &mut Ctx, out: &mut Out, s: &str) {
    if !ctx.emit(out, s.as_bytes()) {
        print!("{s}");
    }
}

fn mac(m: [u8; 6]) -> String {
    m.map(|b| format!("{b:02x}")).join(":")
}

fn mask(prefix: u8) -> u32 {
    if prefix == 0 { 0 } else { u32::MAX << (32 - prefix.min(32) as u32) }
}

fn net_of(ip: Ip, prefix: u8) -> Ip {
    (u32::from_be_bytes(ip) & mask(prefix)).to_be_bytes()
}

fn broadcast(ip: Ip, prefix: u8) -> Ip {
    (u32::from_be_bytes(ip) | !mask(prefix)).to_be_bytes()
}

fn left(s: Option<u64>) -> String {
    s.map_or_else(|| String::from("forever"), |n| format!("{n}sec"))
}

fn scopeid(a: &Ip6) -> &'static str {
    match ipv6::scope_name(a) {
        "link" => "0x20<link>",
        "site" => "0x40<site>",
        "host" => "0x10<host>",
        _ => "0x0<global>",
    }
}

fn v6_first(f: &Info) -> Vec<&net::Addr6> {
    let mut v: Vec<&net::Addr6> = f.addrs6.iter().collect();
    v.sort_by_key(|a| ipv6::link_local(&a.ip));
    v
}

fn pick(cmd: &str, names: &[String]) -> Option<(Vec<Info>, bool)> {
    let all = net::interfaces();
    if let Some(n) = names.iter().find(|n| *n != "lo" && !all.iter().any(|f| f.name == **n)) {
        println!("{cmd}: {n}: device not found");
        return None;
    }
    let lo = names.is_empty() || names.iter().any(|n| n == "lo");
    Some((all.into_iter().filter(|f| names.is_empty() || names.contains(&f.name)).collect(), lo))
}

fn loopback_ip(n: usize, kind: u8, v4: bool, v6: bool) -> String {
    let mut s = format!("{n}: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536 state UNKNOWN\n    link/loopback 00:00:00:00:00:00 brd 00:00:00:00:00:00\n");
    if kind == 0 && v4 {
        s += "    inet 127.0.0.1/8 scope host lo\n       valid_lft forever\n";
    }
    if kind == 0 && v6 {
        s += "    inet6 ::1/128 scope host\n       valid_lft forever preferred_lft forever\n";
    }
    s
}

pub fn ifconfig(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("ifconfig", a, "a", "") else { return 1 };
    if o.ops.len() > 1 {
        return set_address(ctx, &o.ops, out);
    }
    let Some((list, lo)) = pick("ifconfig", &o.ops) else { return 1 };
    let mut s = String::new();
    for f in list {
        let flags = match (f.up, f.l3) {
            (true, true) => "POINTOPOINT,NOARP,UP,RUNNING",
            (false, true) => "POINTOPOINT,NOARP",
            (true, false) => "UP,BROADCAST,RUNNING",
            (false, false) => "BROADCAST",
        };
        s += &format!("{}: flags=<{flags}>  mtu {}\n", f.name, f.mtu);
        if let Some((ip, p)) = f.addr {
            s += &format!("        inet {}  netmask {}  broadcast {}\n", show(ip), show(mask(p).to_be_bytes()), show(broadcast(ip, p)));
        }
        for a in v6_first(&f) {
            let state = if a.state == ipv6::State::Preferred { String::new() } else { format!("  {}", a.state.name()) };
            s += &format!("        inet6 {}  prefixlen {}  scopeid {}{state}\n", ipv6::show(a.ip), a.prefix, scopeid(&a.ip));
        }
        if f.tun {
            s += "        tun /dev/net/tun";
            if let Some(g) = f.gateway {
                s += &format!("  gateway {}", show(g));
            }
            if !f.dns.is_empty() {
                s += &format!("  dns {}", f.dns.iter().map(|d| show(*d)).collect::<Vec<_>>().join(","));
            }
            s += "\n";
            s += &format!("        RX packets {}  bytes {}\n", f.stats.rx_packets, f.stats.rx_bytes);
            s += &format!("        TX packets {}  bytes {}  dropped {}\n\n", f.stats.tx_packets, f.stats.tx_bytes, f.stats.dropped);
            continue;
        }
        match &f.manual {
            Some(m) => {
                s += "        config manual";
                if let Some(g) = m.gateway {
                    s += &format!("  gateway {}", show(g));
                }
                if !m.dns.is_empty() {
                    s += &format!("  dns {}", m.dns.iter().map(|d| show(*d)).collect::<Vec<_>>().join(","));
                }
                s += "\n";
            }
            None => s += &format!("        config dhcp ({})\n", f.dhcp),
        }
        s += &format!("        ether {}\n", mac(f.mac));
        if let Some(l) = &f.speed {
            s += &format!("        media {}\n", net::link_text(l));
        }
        s += &format!("        RX packets {}  bytes {}\n", f.stats.rx_packets, f.stats.rx_bytes);
        s += &format!("        TX packets {}  bytes {}  dropped {}\n\n", f.stats.tx_packets, f.stats.tx_bytes, f.stats.dropped);
    }
    if lo {
        s += "lo: flags=<UP,LOOPBACK,RUNNING>  mtu 65536\n        inet 127.0.0.1  netmask 255.0.0.0\n        inet6 ::1  prefixlen 128  scopeid 0x10<host>\n        loop (Local Loopback)\n\n";
    }
    ctx.emit(out, s.as_bytes());
    ctx.end(0)
}

fn set_address(ctx: &mut Ctx, ops: &[String], out: &mut Out) -> i32 {
    let name = ops[0].as_str();
    if !ctx.user.is_admin() {
        println!("ifconfig: only an administrator can change network settings");
        return 1;
    }
    if !net::valid_name(name) {
        println!("ifconfig: {name}: not a network device name");
        return 1;
    }
    let manual = if ops.len() == 2 && ops[1] == "dhcp" {
        None
    } else {
        let Some((ip, mut prefix)) = net::parse_cidr(&ops[1]) else {
            println!("ifconfig: {}: not an IPv4 address (like 192.0.2.50/24)", ops[1]);
            return 1;
        };
        let (mut gateway, mut dns) = (None, Vec::new());
        let mut rest = ops[2..].iter();
        while let Some(key) = rest.next() {
            let Some(value) = rest.next() else {
                println!("ifconfig: {key} needs a value");
                return 1;
            };
            match key.as_str() {
                "netmask" | "mask" => match net::parse_ip(value).and_then(net::mask_prefix) {
                    Some(p) => prefix = p,
                    None => {
                        println!("ifconfig: {value}: not a subnet mask (like 255.255.255.0)");
                        return 1;
                    }
                },
                "gateway" | "gw" | "router" => match net::parse_ip(value) {
                    Some(g) => gateway = Some(g),
                    None => {
                        println!("ifconfig: {value}: not an IPv4 address");
                        return 1;
                    }
                },
                "dns" | "nameserver" => {
                    for d in value.split(',').filter(|d| !d.is_empty()) {
                        match net::parse_ip(d) {
                            Some(ip) => dns.push(ip),
                            None => {
                                println!("ifconfig: {d}: not an IPv4 address");
                                return 1;
                            }
                        }
                    }
                }
                _ => {
                    usage_error("ifconfig", "expected netmask, gateway or dns after the address");
                    return 1;
                }
            }
        }
        Some(net::Manual { ip, prefix, gateway, dns })
    };
    let text = match &manual {
        Some(m) => format!("{name}: fixed address {}/{}{}{}", show(m.ip), m.prefix, m.gateway.map_or(String::new(), |g| format!(" via {}", show(g))), if m.dns.is_empty() { String::new() } else { format!(", DNS {}", m.dns.iter().map(|d| show(*d)).collect::<Vec<_>>().join(", ")) }),
        None => format!("{name}: using DHCP"),
    };
    match net::configure(name, manual, true) {
        Ok(saved) => {
            let tail = if saved {
                "saved for the next start"
            } else if cfg!(feature = "wyse") {
                "not saved: no writable disk"
            } else {
                "not saved: no writable SD card"
            };
            ctx.emit(out, format!("{text}; {tail}\n").as_bytes());
            ctx.end(0)
        }
        Err(e) => {
            println!("ifconfig: {e}");
            1
        }
    }
}

pub fn ip(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("ip", a, "46", "") else { return 1 };
    let (v4, v6) = (!o.has('6'), !o.has('4'));
    let what = o.ops.first().map_or("", String::as_str);
    let rest = o.ops.get(1..).unwrap_or(&[]);
    if matches!(what, "r" | "ro" | "route") && matches!(rest.first().map(String::as_str), Some("add") | Some("change") | Some("replace") | Some("del") | Some("delete")) {
        return ip_route(ctx, rest);
    }
    let names: Vec<String> = match rest {
        [] => Vec::new(),
        [s] if matches!(s.as_str(), "show" | "list" | "ls") => Vec::new(),
        [s, d, n] if matches!(s.as_str(), "show" | "list" | "ls") && d == "dev" => alloc::vec![n.clone()],
        [d, n] if d == "dev" => alloc::vec![n.clone()],
        _ => {
            println!("ip: only 'show' is supported; use ifconfig DEVICE ADDRESS/PREFIX or ifconfig DEVICE dhcp to change an address");
            return 1;
        }
    };
    let kind = match what {
        "a" | "addr" | "address" => 0,
        "l" | "link" => 1,
        "r" | "ro" | "route" => 2,
        _ => {
            usage_error("ip", "expected addr, link or route");
            return 1;
        }
    };
    let Some((list, lo)) = pick("ip", &names) else { return 1 };
    let mut s = String::new();
    if lo && kind != 2 {
        s += &loopback_ip(1, kind, v4, v6);
    }
    for (i, f) in list.iter().enumerate() {
        if kind == 2 && o.has('6') {
            for (p, len, until) in &f.prefixes6 {
                s += &format!("{}/{len} dev {} proto ra expires {}\n", ipv6::show(*p), f.name, left(*until));
            }
            if f.addrs6.iter().any(|a| ipv6::link_local(&a.ip) && a.state.usable()) {
                s += &format!("fe80::/64 dev {} proto kernel\n", f.name);
            }
            for (r, until) in &f.routers6 {
                s += &format!("default via {} dev {} proto ra expires {}\n", ipv6::show(*r), f.name, left(*until));
            }
            continue;
        }
        if kind == 2 {
            if let (Some(gw), Some((ip, _))) = (f.gateway, f.addr) {
                s += &format!("default via {} dev {} proto {} src {}\n", show(gw), f.name, if f.manual.is_some() { "static" } else { "dhcp" }, show(ip));
            }
            if let Some((ip, p)) = f.addr {
                s += &format!("{}/{p} dev {} proto kernel scope link src {}\n", show(net_of(ip, p)), f.name, show(ip));
            }
            for (net, len) in &f.routes4 {
                s += &format!("{}/{} dev {} proto static\n", show(*net), len, f.name);
            }
            for (net, len, gw) in &f.static4 {
                s += &format!("{} via {} dev {} proto static\n", if *net == [0; 4] && *len == 0 { String::from("default") } else { format!("{}/{}", show(*net), len) }, show(*gw), f.name);
            }
            for (net, len) in &f.routes6 {
                s += &format!("{}/{} dev {} proto static\n", ipv6::show(*net), len, f.name);
            }
            if f.tun && f.addrs6.iter().any(|a| !a.auto) {
                for a in f.addrs6.iter().filter(|a| !a.auto) {
                    s += &format!("{}/{} dev {} proto kernel src {}\n", ipv6::show(ipv6::mask_addr(&a.ip, a.prefix)), a.prefix, f.name, ipv6::show(a.ip));
                }
            }
            continue;
        }
        let (flags, state) = match (f.up, f.l3) {
            (true, true) => ("POINTOPOINT,NOARP,UP,LOWER_UP", "UNKNOWN"),
            (false, true) => ("POINTOPOINT,NOARP", "DOWN"),
            (true, false) => ("BROADCAST,UP,LOWER_UP", "UP"),
            (false, false) => ("BROADCAST,NO-CARRIER", "DOWN"),
        };
        s += &format!("{}: {}: <{flags}> mtu {} state {state}\n", i + 1 + lo as usize, f.name, f.mtu);
        if f.l3 {
            s += "    link/none\n";
        } else {
            s += &format!("    link/ether {} brd ff:ff:ff:ff:ff:ff\n", mac(f.mac));
        }
        if kind == 1 {
            continue;
        }
        match f.addr.filter(|_| v4) {
            Some((ip, p)) => {
                s += &format!("    inet {}/{p} brd {} scope global {}{}\n", show(ip), show(broadcast(ip, p)), if f.manual.is_some() { "" } else { "dynamic " }, f.name);
                match f.lease_left_s {
                    Some(left) => s += &format!("       valid_lft {left}sec\n"),
                    None => s += "       valid_lft forever\n",
                }
                if !f.dns.is_empty() {
                    s += &format!("       dns {}\n", f.dns.iter().map(|d| show(*d)).collect::<Vec<_>>().join(" "));
                }
            }
            None if f.up && v4 => s += &format!("    dhcp: {}\n", f.dhcp),
            None => {}
        }
        for a in v6_first(f).into_iter().filter(|_| v6) {
            let mut flags = String::new();
            if a.auto {
                flags += " dynamic";
            }
            if a.state != ipv6::State::Preferred {
                flags += " ";
                flags += a.state.name();
            }
            s += &format!("    inet6 {}/{} scope {}{flags}\n", ipv6::show(a.ip), a.prefix, ipv6::scope_name(&a.ip));
            s += &format!("       valid_lft {} preferred_lft {}\n", left(a.valid_s), left(a.preferred_s));
        }
        if v6 && !f.dns6.is_empty() {
            s += &format!("       dns6 {}\n", f.dns6.iter().map(|d| ipv6::show(*d)).collect::<Vec<_>>().join(" "));
        }
    }
    ctx.emit(out, s.as_bytes());
    ctx.end(0)
}

/// `ip route add DEST[/LEN] via GW dev NAME` and `ip route del DEST[/LEN] dev NAME`,
/// the two forms worth carrying on a machine without netlink. The route lives on the
/// interface named, until it goes; nothing writes to disk, as on every other system
/// where a route is a runtime fact.
fn ip_route(ctx: &mut Ctx, a: &[String]) -> i32 {
    if !ctx.user.is_admin() {
        println!("ip: only an administrator can change routes");
        return 1;
    }
    let verb = a[0].as_str();
    let add = verb != "del" && verb != "delete";
    let mut dest = "";
    let mut gw = None;
    let mut dev = "";
    let mut at = 1;
    while at < a.len() {
        match a[at].as_str() {
            "via" => {
                let Some(v) = a.get(at + 1) else {
                    println!("ip: via needs an address");
                    return 1;
                };
                match net::parse_ip(v) {
                    Some(g) => gw = Some(g),
                    None => {
                        println!("ip: {v}: not an address");
                        return 1;
                    }
                }
                at += 2;
            }
            "dev" => {
                let Some(v) = a.get(at + 1) else {
                    println!("ip: dev needs an interface");
                    return 1;
                };
                dev = v;
                at += 2;
            }
            other if dest.is_empty() => {
                dest = other;
                at += 1;
            }
            other => {
                println!("ip: route: unexpected {other}");
                return 1;
            }
        }
    }
    if dest.is_empty() || dev.is_empty() {
        println!("ip: route needs a destination and dev INTERFACE");
        return 1;
    }
    let (net, prefix) = match dest {
        "default" | "0.0.0.0/0" => ([0u8; 4], 0u8),
        d if d.contains('/') => match net::parse_cidr(d) {
            Some(v) => v,
            None => {
                println!("ip: {d}: not a route");
                return 1;
            }
        },
        d => match net::parse_ip(d) {
            Some(ip) => (ip, 32),
            None => {
                println!("ip: {d}: not an address");
                return 1;
            }
        },
    };
    let r = if add {
        net::add_static_route(dev, net, prefix, gw.unwrap_or([0; 4]))
    } else {
        net::del_static_route(dev, net, prefix)
    };
    match r {
        Ok(()) => ctx.end(0),
        Err(why) => {
            println!("ip: {why}");
            1
        }
    }
}

fn find(ctx: &mut Ctx, host: &str, family: u8) -> Result<(Ip6, u32), Error> {
    if let Some((ip, scope)) = net::parse_any(host) {
        return match (family, ipv6::v4(&ip).is_some()) {
            (4, false) | (6, true) => Err(Error::NotFound),
            _ => Ok((ip, scope)),
        };
    }
    let first = if family == 6 { dns::AAAA } else { dns::A };
    match dns::lookup(host, first, &mut |t| wait(ctx, t)) {
        Err(Error::NotFound) if family == 0 => dns::lookup(host, dns::AAAA, &mut |t| wait(ctx, t)).map(|ip| (ip, 0)),
        r => r.map(|ip| (ip, 0)),
    }
}

fn lookup(ctx: &mut Ctx, cmd: &str, host: &str, family: u8) -> Option<(Ip6, u32)> {
    match find(ctx, host, family) {
        Ok(ip) => Some(ip),
        Err(Error::Interrupted) => None,
        Err(e) => {
            println!("{cmd}: {host}: {}", e.text());
            None
        }
    }
}

pub fn ping6(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut args = alloc::vec![String::from("-6")];
    args.extend_from_slice(a);
    ping(ctx, &args, input, out)
}

pub fn ping(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("ping", a, "46", "cs") else { return 1 };
    let family = if o.has('6') { 6 } else if o.has('4') { 4 } else { 0 };
    let count = match o.get('c').map(str::parse::<u32>) {
        None => None,
        Some(Ok(n)) if n > 0 => Some(n),
        _ => {
            usage_error("ping", "invalid count");
            return 1;
        }
    };
    let size = match o.get('s').map(str::parse::<usize>) {
        None => 56,
        Some(Ok(n)) if n <= PING_MAX => n,
        _ => {
            usage_error("ping", &format!("packet size must be 0 to {PING_MAX}"));
            return 1;
        }
    };
    let [host] = o.ops.as_slice() else {
        usage_error("ping", "expected one host");
        return 1;
    };
    let Some((ip, scope)) = lookup(ctx, "ping", host, family) else { return ctx.end(2) };
    let v4 = ipv6::v4(&ip).is_some();
    if !v4 && size > PING6_MAX {
        usage_error("ping", &format!("packet size must be 0 to {PING6_MAX} over IPv6"));
        return 1;
    }
    let header = if v4 { 28 } else { 48 };
    if !ctx.emit(out, format!("PING {host} ({}) {size}({}) bytes of data.\n", show_any(ip), size + header).as_bytes()) {
        return ctx.end(1);
    }
    let id = net::random() as u16;
    let second = timer::us_to_ticks(1_000_000);
    let linger = timer::us_to_ticks(PING_LINGER_US);
    let start = timer::now();
    let mut sent: VecDeque<(u16, u64)> = VecDeque::new();
    let (mut tx, mut rx, mut seq) = (0u32, 0u32, 0u16);
    let (mut lo, mut hi, mut sum) = (u64::MAX, 0u64, 0u64);
    let mut next = start;
    loop {
        let now = timer::now();
        let more = count.is_none_or(|c| tx < c);
        if more && now >= next {
            seq = seq.wrapping_add(1);
            if let Err(e) = net::ping6(ip, scope, id, seq, size) {
                println!("ping: {}", e.text());
            }
            tx += 1;
            if sent.len() >= 128 {
                sent.pop_front();
            }
            sent.push_back((seq, now));
            next = now + second;
        }
        while let Some(e) = net::echo(id) {
            let Some(k) = sent.iter().position(|s| s.0 == e.seq) else { continue };
            let us = timer::ticks_to_us(e.at.saturating_sub(sent[k].1));
            sent.remove(k);
            rx += 1;
            (lo, hi, sum) = (lo.min(us), hi.max(us), sum + us);
            let line = format!("{} bytes from {}: icmp_seq={} ttl={} time={}.{:03} ms\n", e.len, show_any(e.from), e.seq, e.ttl, us / 1000, us % 1000);
            ctx.emit(out, line.as_bytes());
        }
        let more = count.is_none_or(|c| tx < c);
        let until = if more { next } else { next - second + linger };
        if !more && (rx >= tx || now >= until) {
            break;
        }
        if let Err(Error::Interrupted) = net::step(&mut |t| wait(ctx, t), until) {
            break;
        }
    }
    let ms = timer::ticks_to_us(timer::now() - start) / 1000;
    let loss = (tx - rx.min(tx)) as u64 * 100 / tx.max(1) as u64;
    let mut s = format!("\n--- {host} ping statistics ---\n{tx} packets transmitted, {rx} received, {loss}% packet loss, time {ms}ms\n");
    if rx > 0 {
        let avg = sum / rx as u64;
        let f = |v: u64| format!("{}.{:03}", v / 1000, v % 1000);
        s += &format!("rtt min/avg/max = {}/{}/{} ms\n", f(lo), f(avg), f(hi));
    }
    say(ctx, out, &s);
    if rx > 0 { 0 } else { 1 }
}

/// `netstat -r`: the routing table as the stack holds it. Every row is one decision
/// the stack would make, in prefix order: the on-link nets, the statics a tunnel
/// owner installed, and the default routes at the end.
pub fn netstat(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("netstat", a, "rn-i", "") else { return 1 };
    if o.has('i') {
        let mut s = format!("{:<12} {:>8} {:>12} {:>8} {:>12} {:>8}\n", "Iface", "MTU", "RX-packets", "RX-bytes", "TX-packets", "TX-drop");
        for f in net::interfaces() {
            s += &format!("{:<12} {:>8} {:>12} {:>8} {:>12} {:>8}\n", f.name, f.mtu, f.stats.rx_packets, f.stats.rx_bytes, f.stats.tx_packets, f.stats.dropped);
        }
        ctx.emit(out, s.as_bytes());
        return ctx.end(0);
    }
    let want6 = o.has('6') || !o.has('4');
    let want4 = !o.has('6');
    let mut rows: Vec<(u8, String)> = Vec::new();
    for f in net::interfaces() {
        if want4 {
            if let Some((ip, p)) = f.addr {
                rows.push((p, format!("{:<18} {:<18} {:<18} {:<10} {}", format!("{}/{}", show(net_of(ip, p)), p), "On-link", show(mask(p).to_be_bytes()), if f.l3 { "UH" } else { "U" }, f.name)));
            }
            for (net, len) in &f.routes4 {
                rows.push((*len, format!("{:<18} {:<18} {:<18} {:<10} {}", format!("{}/{}", show(*net), len), "On-link", show(mask(*len).to_be_bytes()), if f.l3 { "U" } else { "US" }, f.name)));
            }
            for (net, len, gw) in &f.static4 {
                rows.push((*len, format!("{:<18} {:<18} {:<18} {:<10} {}", if *net == [0; 4] && *len == 0 { String::from("default") } else { format!("{}/{}", show(*net), len) }, show(*gw), "--", "UG", f.name)));
            }
            if let Some(g) = f.gateway.filter(|_| f.addr.is_some()) {
                rows.push((0, format!("{:<18} {:<18} {:<18} {:<10} {}", "0.0.0.0", show(g), "0.0.0.0", "UG", f.name)));
            }
        }
        if want6 {
            for a6 in f.addrs6.iter().filter(|a| !a.auto) {
                rows.push((a6.prefix, format!("{:<34} {:<18} {:<10} {}", format!("{}/{}", ipv6::show(a6.ip), a6.prefix), "::", if f.l3 { "UH" } else { "U" }, f.name)));
            }
            for (net, len, _) in &f.prefixes6 {
                rows.push((*len, format!("{:<34} {:<18} {:<10} {}", format!("{}/{}", ipv6::show(*net), len), "::", "U", f.name)));
            }
            for (net, len) in &f.routes6 {
                rows.push((*len, format!("{:<34} {:<18} {:<10} {}", format!("{}/{}", ipv6::show(*net), len), "::", "U", f.name)));
            }
            for (r, _) in &f.routers6 {
                rows.push((0, format!("{:<34} {:<18} {:<10} {}", "::/0", ipv6::show(*r), "UG", f.name)));
            }
        }
    }
    let mut s = String::from("Destination        Gateway            Route            Flags      Iface\n");
    rows.sort_by_key(|(len, _)| core::cmp::Reverse(*len));
    for (_, row) in rows {
        s += &row;
        s += "\n";
    }
    ctx.emit(out, s.as_bytes());
    ctx.end(0)
}

pub fn host(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("host", a, "", "t") else { return 1 };
    let [name] = o.ops.as_slice() else {
        usage_error("host", "expected one name");
        return 1;
    };
    let kinds: &[u16] = match o.get('t').map(str::to_ascii_uppercase).as_deref() {
        None => &[dns::A, dns::AAAA],
        Some("A") => &[dns::A],
        Some("AAAA") => &[dns::AAAA],
        Some(t) => {
            usage_error("host", &format!("record type {t} is not supported (use A or AAAA)"));
            return 1;
        }
    };
    if net::parse_any(name).is_some() {
        println!("host: reverse lookups are not supported yet");
        return 1;
    }
    let mut found = String::new();
    let mut first = None;
    for &kind in kinds {
        match dns::lookup(name, kind, &mut |t| wait(ctx, t)) {
            Ok(ip) if kind == dns::A => found += &format!("{name} has address {}\n", show_any(ip)),
            Ok(ip) => found += &format!("{name} has IPv6 address {}\n", ipv6::show(ip)),
            Err(Error::NotFound) => {
                first.get_or_insert(Error::NotFound);
            }
            Err(e) => {
                first.get_or_insert(e);
                break;
            }
        }
    }
    if first == Some(Error::Interrupted) {
        return ctx.end(1);
    }
    let result = if found.is_empty() { Err(first.unwrap_or(Error::NotFound)) } else { Ok(found) };
    match result {
        Ok(text) => {
            ctx.emit(out, text.as_bytes());
            ctx.end(0)
        }
        Err(Error::Interrupted) => ctx.end(1),
        Err(Error::NotFound) => {
            println!("Host {name} not found: 3(NXDOMAIN)");
            1
        }
        Err(Error::TimedOut) => {
            println!(";; connection timed out; no servers could be reached");
            1
        }
        Err(e) => {
            println!("host: {name}: {}", e.text());
            1
        }
    }
}

#[derive(Clone)]
struct Url {
    host: String,
    port: u16,
    path: String,
}

impl Url {
    fn authority(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        match self.port {
            80 => host,
            p => format!("{host}:{p}"),
        }
    }

    fn text(&self) -> String {
        format!("http://{}{}", self.authority(), self.path)
    }
}

fn bad_url(s: &str) -> Fail {
    (3, format!("bad URL '{s}'"))
}

fn parse_url(s: &str) -> Result<Url, Fail> {
    let lower = s.to_ascii_lowercase();
    let rest = if lower.starts_with("http://") {
        &s[7..]
    } else if lower.starts_with("https://") {
        return Err((1, "HTTPS is not supported yet".to_string()));
    } else if let Some(i) = s.find("://") {
        return Err((1, format!("'{}' URLs are not supported", &s[..i])));
    } else {
        s
    };
    let rest = rest.split('#').next().unwrap_or("");
    let (authority, path) = match rest.find(['/', '?']) {
        Some(i) if rest.as_bytes()[i] == b'?' => (&rest[..i], format!("/{}", &rest[i..])),
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.contains('@') {
        return Err(bad_url(s));
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(rest) => {
            let (h, after) = rest.split_once(']').ok_or_else(|| bad_url(s))?;
            if net::parse_any(h).is_none_or(|(ip, _)| ipv6::v4(&ip).is_some()) {
                return Err(bad_url(s));
            }
            match after {
                "" => (h, 80),
                p => (h, p.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()).ok_or_else(|| bad_url(s))?),
            }
        }
        None => match authority.rsplit_once(':') {
            Some((h, p)) => (h, p.parse::<u16>().map_err(|_| bad_url(s))?),
            None => (authority, 80),
        },
    };
    if host.is_empty() || path.bytes().any(|b| b <= b' ') {
        return Err(bad_url(s));
    }
    Ok(Url { host: host.to_string(), port, path })
}

fn join(base: &Url, loc: &str) -> Result<Url, Fail> {
    let loc = loc.trim();
    if loc.contains("://") {
        return parse_url(loc);
    }
    if let Some(r) = loc.strip_prefix("//") {
        return parse_url(&format!("http://{r}"));
    }
    let loc = loc.split('#').next().unwrap_or("");
    let path = if loc.starts_with('/') {
        loc.to_string()
    } else {
        let dir = base.path.split('?').next().unwrap_or("/");
        format!("{}{loc}", &dir[..dir.rfind('/').map_or(0, |i| i + 1)])
    };
    if path.bytes().any(|b| b <= b' ') {
        return Err(bad_url(loc));
    }
    Ok(Url { path, ..base.clone() })
}

struct Head {
    status: u16,
    reason: String,
    length: Option<u64>,
    chunked: bool,
    kind: Option<String>,
    location: Option<String>,
    url: Url,
}

fn io_fail(e: Error) -> Fail {
    match e {
        Error::Interrupted => (130, String::new()),
        Error::TimedOut => (28, "the transfer timed out".to_string()),
        e => (56, format!("failure receiving data: {}", e.text())),
    }
}

fn parse_head(raw: &[u8], url: &Url) -> Result<Head, Fail> {
    let text = core::str::from_utf8(raw).map_err(|_| (8, "the server sent a header that is not text".to_string()))?;
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.splitn(3, ' ');
    let (proto, code) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let status = code.parse::<u16>().ok().filter(|_| proto.starts_with("HTTP/")).ok_or((8, format!("not an HTTP reply: '{first}'")))?;
    let mut h = Head {
        status,
        reason: parts.next().unwrap_or("").to_string(),
        length: None,
        chunked: false,
        kind: None,
        location: None,
        url: url.clone(),
    };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => h.length = value.parse().ok(),
            "transfer-encoding" => h.chunked = value.to_ascii_lowercase().contains("chunked"),
            "content-type" => h.kind = Some(value.to_string()),
            "location" => h.location = Some(value.to_string()),
            _ => {}
        }
    }
    Ok(h)
}

fn read_head(ctx: &mut Ctx, conn: &Tcp, url: &Url) -> Result<(Head, Vec<u8>), Fail> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = parse_head(&buf[..i], url)?;
            let rest = buf.split_off(i + 4);
            if (100..200).contains(&head.status) {
                buf = rest;
                continue;
            }
            return Ok((head, rest));
        }
        if buf.len() > HEADER_MAX {
            return Err((8, "the response header is too long".to_string()));
        }
        match conn.read(CHUNK, IO_US, &mut |t| wait(ctx, t)).map_err(io_fail)? {
            Some(d) => buf.extend_from_slice(&d),
            None => return Err((52, "the server closed the connection without a reply".to_string())),
        }
    }
}

fn open(ctx: &mut Ctx, start: &str, agent: &str, verbose: bool, follow: bool) -> Result<(Tcp, Head, Vec<u8>), Fail> {
    let mut url = parse_url(start)?;
    for _ in 0..=REDIRECTS {
        let (ip, scope) = match find(ctx, &url.host, 0) {
            Ok(a) => a,
            Err(Error::Interrupted) => return Err((130, String::new())),
            Err(e) => return Err((6, format!("could not resolve host {}: {}", url.host, e.text()))),
        };
        if verbose {
            print!("Connecting to {} ({}):{}... ", url.host, show_any(ip), url.port);
        }
        let conn = match Tcp::connect6(ip, scope, url.port, CONNECT_US, &mut |t| wait(ctx, t)) {
            Ok(c) => c,
            Err(Error::Interrupted) => return Err((130, String::new())),
            Err(e) => {
                if verbose {
                    println!("failed.");
                }
                return Err((7, format!("failed to connect to {} port {}: {}", url.host, url.port, e.text())));
            }
        };
        if verbose {
            println!("connected.");
        }
        let host = url.authority();
        let req = format!("GET {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {agent}\r\nAccept: */*\r\nConnection: close\r\n\r\n", url.path);
        conn.write_all(req.as_bytes(), IO_US, &mut |t| wait(ctx, t)).map_err(io_fail)?;
        let (head, rest) = read_head(ctx, &conn, &url)?;
        if verbose {
            println!("HTTP request sent, awaiting response... {} {}", head.status, head.reason);
        }
        if let (301 | 302 | 303 | 307 | 308, Some(loc), true) = (head.status, &head.location, follow) {
            url = join(&url, loc)?;
            if verbose {
                println!("Location: {} [following]", url.text());
            }
            continue;
        }
        return Ok((conn, head, rest));
    }
    Err((47, format!("more than {REDIRECTS} redirects")))
}

enum Chunk {
    Size,
    Ext,
    Data,
    End,
    Trailer,
    Done,
}

struct Chunked {
    state: Chunk,
    size: u64,
    digits: u32,
    blank: bool,
}

impl Chunked {
    fn feed(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<bool, Fail> {
        let bad = || (56, "bad chunked encoding from the server".to_string());
        let mut i = 0;
        while i < data.len() {
            let b = data[i];
            match self.state {
                Chunk::Size | Chunk::Ext => {
                    i += 1;
                    match (b as char).to_digit(16) {
                        Some(d) if matches!(self.state, Chunk::Size) => {
                            self.digits += 1;
                            if self.digits > 15 {
                                return Err(bad());
                            }
                            self.size = self.size * 16 + d as u64;
                        }
                        _ if b == b'\n' => {
                            if self.digits == 0 {
                                return Err(bad());
                            }
                            self.state = if self.size == 0 { Chunk::Trailer } else { Chunk::Data };
                            self.blank = true;
                        }
                        _ if b == b'\r' => {}
                        _ if matches!(b, b';' | b' ' | b'\t') || matches!(self.state, Chunk::Ext) => self.state = Chunk::Ext,
                        _ => return Err(bad()),
                    }
                }
                Chunk::Data => {
                    let n = (data.len() - i).min(self.size as usize);
                    out.extend_from_slice(&data[i..i + n]);
                    i += n;
                    self.size -= n as u64;
                    if self.size == 0 {
                        self.state = Chunk::End;
                    }
                }
                Chunk::End => {
                    i += 1;
                    match b {
                        b'\r' => {}
                        b'\n' => {
                            self.state = Chunk::Size;
                            self.digits = 0;
                        }
                        _ => return Err(bad()),
                    }
                }
                Chunk::Trailer => {
                    i += 1;
                    match b {
                        b'\n' if self.blank => self.state = Chunk::Done,
                        b'\n' => self.blank = true,
                        b'\r' => {}
                        _ => self.blank = false,
                    }
                }
                Chunk::Done => break,
            }
        }
        Ok(matches!(self.state, Chunk::Done))
    }
}

type Sink<'a> = &'a mut dyn FnMut(&mut Ctx, &[u8]) -> Result<(), Fail>;

fn body(ctx: &mut Ctx, conn: &Tcp, head: &Head, mut data: Vec<u8>, sink: Sink) -> Result<u64, Fail> {
    if head.status == 204 || head.status == 304 {
        return Ok(0);
    }
    let mut chunked = head.chunked.then_some(Chunked { state: Chunk::Size, size: 0, digits: 0, blank: false });
    let mut left = if chunked.is_some() { None } else { head.length };
    let mut total = 0u64;
    let mut due = timer::deadline_us(STEP_US);
    loop {
        let (piece, done) = match (&mut chunked, &mut left) {
            (Some(c), _) => {
                let mut piece = Vec::new();
                let done = c.feed(&data, &mut piece)?;
                (piece, done)
            }
            (None, Some(n)) => {
                data.truncate((*n).min(data.len() as u64) as usize);
                *n -= data.len() as u64;
                (data, *n == 0)
            }
            (None, None) => (data, false),
        };
        if !piece.is_empty() {
            total += piece.len() as u64;
            let _sink = smp::section(smp::LAP_DL_SINK);
            sink(ctx, &piece)?;
        }
        if done {
            return Ok(total);
        }
        // Hand the loop back every STEP_US, bytes or no bytes: `Tcp::read` waits
        // only when the socket is dry, which a fast link never lets happen, so the
        // transfer would run the file in one pass and hear no Ctrl-C.
        if timer::now() >= due {
            due = timer::deadline_us(STEP_US);
            if ctx.poll() {
                return Err((130, String::new()));
            }
        }
        data = match {
            let _read = smp::section(smp::LAP_DL_READ);
            conn.read(CHUNK, IO_US, &mut |t| wait(ctx, t)).map_err(io_fail)?
        } {
            Some(d) => d,
            None if left.is_none() && chunked.is_none() => return Ok(total),
            None => return Err((18, "the connection closed before the end of the file".to_string())),
        };
    }
}

pub fn fetch(ctx: &mut Ctx, url: &str, max: usize) -> Result<Vec<u8>, String> {
    fetch_seen(ctx, url, max, &mut |_, _| {})
}

/// A package may be larger than FILE_MAX on purpose: that is what `pool/index-large`
/// is for. `pkg install` caps the fetch at the size the signed list names, so the
/// list is the limit and PACKAGE_MAX is only the outer wall against a server that
/// keeps sending. Nothing is installed from the bytes until their checksum matches.
pub const PACKAGE_MAX: usize = 512 << 20;

pub fn fetch_package(ctx: &mut Ctx, url: &str, max: u64, seen: &mut dyn FnMut(&[u8], usize)) -> Result<Vec<u8>, String> {
    fetch_capped(ctx, url, max as usize, PACKAGE_MAX, seen)
}

pub fn fetch_seen(ctx: &mut Ctx, url: &str, max: usize, seen: &mut dyn FnMut(&[u8], usize)) -> Result<Vec<u8>, String> {
    fetch_capped(ctx, url, max, FILE_MAX, seen)
}

/// `seen` gets each piece as it arrives and the count so far, so a checksum is ready when
/// the last byte is: one over the whole of a large package holds the desktop for a second.
fn fetch_capped(ctx: &mut Ctx, url: &str, max: usize, cap: usize, seen: &mut dyn FnMut(&[u8], usize)) -> Result<Vec<u8>, String> {
    let (conn, head, rest) = open(ctx, url, "pkg/1 (Bramble)", false, true).map_err(|(code, msg)| if code == 130 { String::from("interrupted") } else { msg })?;
    if !(200..300).contains(&head.status) {
        return Err(format!("{} answered {} {}", head.url.text(), head.status, head.reason));
    }
    if head.length.is_some_and(|n| n > max as u64) {
        return Err(format!("{} is larger than expected", head.url.text()));
    }
    let mut data = Vec::new();
    let max = max.min(cap);
    // The whole of it at once when the server says how long it is: growing by doubling
    // copies everything that is there already, 100 MB in one pass near the end.
    if let Some(n) = head.length {
        data.try_reserve_exact(n as usize).map_err(|_| String::from("there is not enough memory for the download"))?;
    }
    let result = body(ctx, &conn, &head, rest, &mut |_, d| {
        if data.len() + d.len() > max || data.try_reserve(d.len()).is_err() {
            return Err((23, String::from("the download is larger than expected")));
        }
        data.extend_from_slice(d);
        seen(d, data.len());
        Ok(())
    });
    drop(conn);
    match result {
        Ok(_) => Ok(data),
        Err((130, _)) => Err(String::from("interrupted")),
        Err((_, msg)) => Err(msg),
    }
}

pub type Feed<'a> = &'a mut dyn FnMut(&mut Ctx, &[u8]) -> Result<(), String>;

pub fn fetch_into(ctx: &mut Ctx, url: &str, max: u64, sink: Feed) -> Result<u64, String> {
    let (conn, head, rest) = open(ctx, url, "softwareupdate/1 (Bramble)", false, true).map_err(|(code, msg)| if code == 130 { String::from("interrupted") } else { msg })?;
    if !(200..300).contains(&head.status) {
        return Err(format!("{} answered {} {}", head.url.text(), head.status, head.reason));
    }
    if head.length.is_some_and(|n| n > max) {
        return Err(format!("{} is larger than expected", head.url.text()));
    }
    let mut got = 0u64;
    let result = body(ctx, &conn, &head, rest, &mut |ctx, d| {
        got += d.len() as u64;
        if got > max {
            return Err((23, String::from("the download is larger than expected")));
        }
        sink(ctx, d).map_err(|m| (23, m))
    });
    drop(conn);
    match result {
        Ok(n) => Ok(n),
        Err((130, _)) => Err(String::from("interrupted")),
        Err((_, msg)) => Err(msg),
    }
}

fn file_name(path: &str) -> String {
    let path = path.split('?').next().unwrap_or("");
    match path.rsplit('/').next() {
        Some(n) if !n.is_empty() && n != "." && n != ".." => n.to_string(),
        _ => "index.html".to_string(),
    }
}

/// How much of a download one write carries: the size of a read, so one step of
/// the loop is one write. A smaller piece makes no pass shorter: the long write is the
/// one that grows the file's buffer on a volume in memory.
const WRITE_CHUNK: usize = CHUNK;
const PAGE: usize = 4096;
/// curl's own status for a body that could not be written; wget calls the same thing 3.
const WRITE_FAILED: i32 = 23;

/// A body sink that keeps the file on the volume as it arrives: the bytes go to a
/// `.part` beside the target and become the target in `finish`. A target that is no
/// plain file, or that this user may write but not replace, is written straight.
struct ToFile {
    target: String,
    /// Where the bytes go: the `.part`, or the target itself.
    at: String,
    /// `at` is a file this transfer made, so it may be taken away again.
    tmp: bool,
    buf: Vec<u8>,
    started: bool,
    keep: bool,
    /// The file being written, once there is one, and whether it is in memory.
    file: Option<(vfs::Id, bool)>,
}

impl ToFile {
    fn new(ctx: &Ctx, path: &str) -> ToFile {
        let mut f = ToFile { target: path.to_string(), at: path.to_string(), tmp: false, buf: Vec::with_capacity(WRITE_CHUNK + CHUNK), started: false, keep: false, file: None };
        let (uid, gid) = ctx.ids();
        let _ = vfs::with(|fs| {
            let cwd = here(fs, ctx.cwd);
            let (parent, _) = fs.split(cwd, path).ok()?;
            may_add(fs, parent, uid, gid).ok()?;
            let old = match fs.resolve_link(cwd, path) {
                Ok(id) => {
                    let n = fs.node(id)?;
                    // A file that may not be written is refused by the write, as ever,
                    // and not replaced by way of its folder.
                    if n.kind != Kind::File || !n.allows(uid, gid, 2) || may_unlink(fs, id, uid, gid).is_err() {
                        return None;
                    }
                    Some((n.uid, n.gid, n.mode & !0o6000))
                }
                Err(vfs::Error::NotFound) => None,
                Err(_) => return None,
            };
            // Made now, in the same hold of the volume that found the name free, so two
            // transfers of one file cannot share it.
            let at = part_name(fs, cwd, path)?;
            let name = at.rsplit('/').next()?.to_string();
            let id = fs.create(parent, &name, false, uid, gid).ok()?;
            // Owner and mode of the file it will replace, before a byte is in it.
            if let Some((owner, group, mode)) = old {
                let _ = fs.set_owner(id, owner, group);
                let _ = fs.set_mode(id, mode);
            }
            (f.at, f.tmp) = (at, true);
            Some(())
        });
        f
    }

    fn push(&mut self, ctx: &Ctx, d: &[u8]) -> Result<(), Fail> {
        self.buf.extend_from_slice(d);
        // Whole pages only: the rest of a page written now is a page read back from the disk
        // for the next piece.
        let whole = self.buf.len() & !(PAGE - 1);
        if whole >= WRITE_CHUNK {
            let rest = self.buf.split_off(whole);
            self.write(ctx)?;
            self.buf = rest;
        }
        Ok(())
    }

    /// One piece to the volume. The first is not an append, so it makes or empties
    /// the file; after it the file only grows.
    fn write(&mut self, ctx: &Ctx) -> Result<(), Fail> {
        if self.buf.is_empty() && self.started {
            return Ok(());
        }
        let failed = |e: vfs::Error| (WRITE_FAILED, format!("{}: {}", self.at, e.text()));
        match self.file {
            // At the end of the file, when the disk's queue has room: a piece that finds it full
            // would be written with everybody waiting.
            Some((id, local)) => card::add(id, &self.buf, local).map_err(failed)?,
            None => {
                let _w = smp::section(smp::LAP_DL_WRITE);
                write_file(ctx, &self.at, &self.buf, self.started).map_err(failed)?;
                // A volume over the network keeps to the path, and so does a device.
                self.file = vfs::with(|fs| {
                    let id = locate(fs, ctx.cwd, &self.at).ok()?;
                    let local = fs.volume_of(id).is_none();
                    let plain = fs.node(id)?.kind == Kind::File && (local || vfs::cacheable(id));
                    plain.then_some((id, local))
                })
                .flatten();
            }
        }
        self.started = true;
        self.buf.clear();
        Ok(())
    }

    /// The last of the bytes and, for a `.part`, the move onto the target. From here
    /// the file stays, errors or no errors.
    fn finish(&mut self, ctx: &Ctx) -> Result<(), Fail> {
        self.write(ctx)?;
        if let Some((id, false)) = self.file {
            vfs::with(|fs| fs.written(id));
        }
        if self.tmp {
            self.place(ctx)?;
        }
        self.keep = true;
        Ok(())
    }

    fn place(&self, ctx: &Ctx) -> Result<(), Fail> {
        let (uid, gid) = ctx.ids();
        let _name = smp::section(smp::LAP_DL_NAME);
        let last = self.target.rsplit('/').next().unwrap_or(&self.target).to_string();
        vfs::with(|fs| {
            let id = locate(fs, ctx.cwd, &self.at)?;
            // The folder as the file itself knows it: the split of the path names a
            // bind or an overlay by the id on the other side of it, and the rename
            // then reads as a cross-device move, as it does for `mv`.
            let parent = fs.node(id).ok_or(vfs::Error::NotFound)?.parent;
            may_add(fs, parent, uid, gid)?;
            if let Some(to) = fs.lookup(parent, &last).ok().filter(|&to| to != id) {
                may_unlink(fs, to, uid, gid)?;
            }
            fs.rename(id, parent, &last)
        })
        .unwrap_or(Err(vfs::Error::NotFound))
        .map_err(|e| (WRITE_FAILED, format!("{}: {}", self.target, e.text())))
    }

    /// Take away what this command made, for a transfer that did not finish: only
    /// ever the `.part`, never a target it wrote straight.
    fn discard(&mut self, ctx: &Ctx) {
        if self.tmp && !self.keep {
            erase(ctx, &self.at);
            self.tmp = false;
        }
        self.buf.clear();
    }
}

/// Take away a file a download made and had no use for, asking the folder's leave.
/// Silent when the file is already gone.
fn erase(ctx: &Ctx, path: &str) {
    let (uid, gid) = ctx.ids();
    let _ = vfs::with(|fs| match locate(fs, ctx.cwd, path).and_then(|id| may_unlink(fs, id, uid, gid).map(|()| id)) {
        Ok(id) => fs.remove(id, false),
        Err(e) => Err(e),
    });
}

/// `NAME.part`, or the next free number after it. A name that is taken is a reason
/// to write straight into the target instead.
fn part_name(fs: &Vfs, cwd: usize, path: &str) -> Option<String> {
    let taken = |p: &str| fs.resolve_link(cwd, p).is_ok();
    if !taken(&format!("{path}.part")) {
        return Some(format!("{path}.part"));
    }
    (1..20).find_map(|n| {
        let cand = format!("{path}.part{n}");
        (!taken(&cand)).then_some(cand)
    })
}

fn emit(ctx: &mut Ctx, out: &mut Out, d: &[u8]) -> Result<(), Fail> {
    if ctx.emit(out, d) { Ok(()) } else { Err((23, String::new())) }
}

fn rate(bytes: u64, start: u64) -> String {
    let us = timer::ticks_to_us(timer::now() - start).max(1);
    let kib = bytes as u128 * 1_000_000 / us as u128 / 1024;
    if kib >= 10 * 1024 { format!("{} MB/s", kib / 1024) } else { format!("{kib} KB/s") }
}

pub fn wget(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("wget", a, "q", "O") else { return 1 };
    let [url] = o.ops.as_slice() else {
        usage_error("wget", "expected one URL");
        return 1;
    };
    let verbose = !o.has('q');
    let start = timer::now();
    let (conn, head, rest) = match open(ctx, url, "Wget/1.21 (Bramble)", verbose, true) {
        Ok(v) => v,
        Err((code, msg)) => {
            if !msg.is_empty() {
                println!("wget: {msg}");
            }
            return ctx.end(if code == 1 || code == 3 { 1 } else { 4 });
        }
    };
    if !(200..300).contains(&head.status) {
        println!("wget: {} ERROR {}: {}.", head.url.text(), head.status, head.reason);
        return ctx.end(8);
    }
    let target = o.get('O').map_or_else(|| file_name(&head.url.path), str::to_string);
    let to_stdout = target == "-";
    if verbose {
        let kind = head.kind.as_deref().map(|k| format!(" [{k}]")).unwrap_or_default();
        match head.length {
            Some(n) => println!("Length: {n}{kind}"),
            None => println!("Length: unspecified{kind}"),
        }
        println!("Saving to: '{}'", if to_stdout { "STDOUT" } else { &target });
    }
    let mut file = (!to_stdout).then(|| ToFile::new(ctx, &target));
    let result = body(ctx, &conn, &head, rest, &mut |ctx, d| match &mut file {
        None => emit(ctx, out, d),
        Some(f) => f.push(ctx, d),
    });
    drop(conn);
    match result {
        Ok(n) => {
            if let Some(f) = file.as_mut() {
                if let Err((code, msg)) = f.finish(ctx) {
                    f.discard(ctx);
                    println!("wget: {msg}");
                    return ctx.end(if code == WRITE_FAILED { 3 } else { 4 });
                }
            }
            if verbose {
                println!("'{}' saved [{n}] ({})", if to_stdout { "STDOUT" } else { &target }, rate(n, start));
            }
            ctx.end(0)
        }
        Err((code, msg)) => {
            if let Some(f) = file.as_mut() {
                f.discard(ctx);
            }
            if !msg.is_empty() {
                println!("wget: {msg}");
            }
            ctx.end(if code == WRITE_FAILED { 3 } else { 4 })
        }
    }
}

pub fn curl(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("curl", a, "LsSf", "o") else { return 1 };
    let [url] = o.ops.as_slice() else {
        usage_error("curl", "expected one URL");
        return 2;
    };
    let quiet = o.has('s') && !o.has('S');
    let fail = |ctx: &mut Ctx, (code, msg): Fail| {
        if !msg.is_empty() && !quiet {
            println!("curl: ({code}) {msg}");
        }
        ctx.end(code)
    };
    let (conn, head, rest) = match open(ctx, url, "curl/8.5 (Bramble)", false, o.has('L')) {
        Ok(v) => v,
        Err(f) => return fail(ctx, f),
    };
    if o.has('f') && head.status >= 400 {
        return fail(ctx, (22, format!("The requested URL returned error: {}", head.status)));
    }
    let target = o.get('o').filter(|t| *t != "-").map(str::to_string);
    let mut file = target.as_deref().map(|t| ToFile::new(ctx, t));
    let result = body(ctx, &conn, &head, rest, &mut |ctx, d| match &mut file {
        None => emit(ctx, out, d),
        Some(f) => f.push(ctx, d),
    });
    drop(conn);
    if let Some(f) = file.as_mut() {
        match result {
            Ok(_) => {
                if let Err(e) = f.finish(ctx) {
                    f.discard(ctx);
                    return fail(ctx, e);
                }
            }
            Err(e) => {
                f.discard(ctx);
                return fail(ctx, e);
            }
        }
    } else if let Err(e) = result {
        return fail(ctx, e);
    }
    ctx.end(0)
}

pub fn timesync(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("timesync", a, "", "") else { return 1 };
    let server = match o.ops.as_slice() {
        [] => net::sntp::DEFAULT_SERVER.to_string(),
        [s] => s.clone(),
        _ => {
            usage_error("timesync", "expected at most one server");
            return 1;
        }
    };
    if !ctx.user.is_admin() {
        println!("timesync: cannot set date: Operation not permitted");
        return 1;
    }
    match net::sntp::sync(&server, &mut |t| wait(ctx, t)) {
        Ok((t, shift, ip)) => {
            let c = crate::clock::civil(t);
            let line = format!(
                "time set from {server} ({}): {}-{:02}-{:02} {:02}:{:02}:{:02} UTC ({shift:+} s)\n",
                show(ip),
                c.year,
                c.month,
                c.day,
                c.hour,
                c.minute,
                c.second
            );
            ctx.emit(out, line.as_bytes());
            ctx.end(0)
        }
        Err(Error::Interrupted) => ctx.end(1),
        Err(e) => {
            println!("timesync: {server}: {}", e.text());
            1
        }
    }
}
