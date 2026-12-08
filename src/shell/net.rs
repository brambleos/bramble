use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::commands::{Ctx, Out, opts, usage_error, write_file};
use crate::net::{self, Error, Info, Ip, Tcp, dns, show};
use crate::{print, println, timer};

const CONNECT_US: u64 = 15_000_000;
const IO_US: u64 = 30_000_000;
const HEADER_MAX: usize = 32 << 10;
const REDIRECTS: usize = 10;
const FILE_MAX: usize = 64 << 20;
const CHUNK: usize = 16 << 10;
const PING_LINGER_US: u64 = 2_000_000;
const PING_MAX: usize = 1472;

type Fail = (i32, String);

fn wait(ctx: &mut Ctx, until: u64) -> bool {
    if ctx.poll() {
        return true;
    }
    ctx.sleep_until(until);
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

fn pick(cmd: &str, names: &[String]) -> Option<Vec<Info>> {
    let all = net::interfaces();
    if all.is_empty() {
        println!("{cmd}: no network devices");
        return None;
    }
    if let Some(n) = names.iter().find(|n| !all.iter().any(|f| f.name == **n)) {
        println!("{cmd}: {n}: device not found");
        return None;
    }
    Some(all.into_iter().filter(|f| names.is_empty() || names.contains(&f.name)).collect())
}

pub fn ifconfig(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("ifconfig", a, "a", "") else { return 1 };
    if o.ops.len() > 1 {
        println!("ifconfig: changing settings is not supported; addresses come from DHCP");
        return 1;
    }
    let Some(list) = pick("ifconfig", &o.ops) else { return 1 };
    let mut s = String::new();
    for f in list {
        let flags = if f.up { "UP,BROADCAST,RUNNING" } else { "BROADCAST" };
        s += &format!("{}: flags=<{flags}>  mtu 1500\n", f.name);
        if let Some((ip, p)) = f.addr {
            s += &format!("        inet {}  netmask {}  broadcast {}\n", show(ip), show(mask(p).to_be_bytes()), show(broadcast(ip, p)));
        }
        s += &format!("        ether {}\n", mac(f.mac));
        s += &format!("        RX packets {}  bytes {}\n", f.stats.rx_packets, f.stats.rx_bytes);
        s += &format!("        TX packets {}  bytes {}  dropped {}\n\n", f.stats.tx_packets, f.stats.tx_bytes, f.stats.dropped);
    }
    ctx.emit(out, s.as_bytes());
    ctx.end(0)
}

pub fn ip(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("ip", a, "4", "") else { return 1 };
    let what = o.ops.first().map_or("", String::as_str);
    let rest = o.ops.get(1..).unwrap_or(&[]);
    let names: Vec<String> = match rest {
        [] => Vec::new(),
        [s] if matches!(s.as_str(), "show" | "list" | "ls") => Vec::new(),
        [s, d, n] if matches!(s.as_str(), "show" | "list" | "ls") && d == "dev" => alloc::vec![n.clone()],
        [d, n] if d == "dev" => alloc::vec![n.clone()],
        _ => {
            println!("ip: only 'show' is supported; addresses come from DHCP");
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
    let Some(list) = pick("ip", &names) else { return 1 };
    let mut s = String::new();
    for (i, f) in list.iter().enumerate() {
        if kind == 2 {
            if let (Some(gw), Some((ip, _))) = (f.gateway, f.addr) {
                s += &format!("default via {} dev {} proto dhcp src {}\n", show(gw), f.name, show(ip));
            }
            if let Some((ip, p)) = f.addr {
                s += &format!("{}/{p} dev {} proto kernel scope link src {}\n", show(net_of(ip, p)), f.name, show(ip));
            }
            continue;
        }
        let (flags, state) = if f.up { ("BROADCAST,UP,LOWER_UP", "UP") } else { ("BROADCAST,NO-CARRIER", "DOWN") };
        s += &format!("{}: {}: <{flags}> mtu 1500 state {state}\n", i + 1, f.name);
        s += &format!("    link/ether {} brd ff:ff:ff:ff:ff:ff\n", mac(f.mac));
        if kind == 1 {
            continue;
        }
        match f.addr {
            Some((ip, p)) => {
                s += &format!("    inet {}/{p} brd {} scope global dynamic {}\n", show(ip), show(broadcast(ip, p)), f.name);
                match f.lease_left_s {
                    Some(left) => s += &format!("       valid_lft {left}sec\n"),
                    None => s += "       valid_lft forever\n",
                }
                if !f.dns.is_empty() {
                    s += &format!("       dns {}\n", f.dns.iter().map(|d| show(*d)).collect::<Vec<_>>().join(" "));
                }
            }
            None if f.up => s += &format!("    dhcp: {}\n", f.dhcp),
            None => {}
        }
    }
    ctx.emit(out, s.as_bytes());
    ctx.end(0)
}

fn lookup(ctx: &mut Ctx, cmd: &str, host: &str) -> Option<Ip> {
    match dns::resolve(host, &mut |t| wait(ctx, t)) {
        Ok(ip) => Some(ip),
        Err(Error::Interrupted) => None,
        Err(e) => {
            println!("{cmd}: {host}: {}", e.text());
            None
        }
    }
}

pub fn ping(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("ping", a, "", "cs") else { return 1 };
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
    let Some(ip) = lookup(ctx, "ping", host) else { return ctx.end(2) };
    if !ctx.emit(out, format!("PING {host} ({}) {size}({}) bytes of data.\n", show(ip), size + 28).as_bytes()) {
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
            if let Err(e) = net::ping(ip, id, seq, size) {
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
            let line = format!("{} bytes from {}: icmp_seq={} ttl={} time={}.{:03} ms\n", e.len, show(e.from), e.seq, e.ttl, us / 1000, us % 1000);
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

pub fn host(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("host", a, "", "") else { return 1 };
    let [name] = o.ops.as_slice() else {
        usage_error("host", "expected one name");
        return 1;
    };
    if net::parse_ip(name).is_some() {
        println!("host: reverse lookups are not supported yet");
        return 1;
    }
    match dns::resolve(name, &mut |t| wait(ctx, t)) {
        Ok(ip) => {
            ctx.emit(out, format!("{name} has address {}\n", show(ip)).as_bytes());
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
    fn text(&self) -> String {
        match self.port {
            80 => format!("http://{}{}", self.host, self.path),
            p => format!("http://{}:{p}{}", self.host, self.path),
        }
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
    if authority.contains('@') || authority.starts_with('[') {
        return Err(bad_url(s));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| bad_url(s))?),
        None => (authority, 80),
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

fn open(ctx: &mut Ctx, start: &str, agent: &str, verbose: bool) -> Result<(Tcp, Head, Vec<u8>), Fail> {
    let mut url = parse_url(start)?;
    for _ in 0..=REDIRECTS {
        let ip = match dns::resolve(&url.host, &mut |t| wait(ctx, t)) {
            Ok(ip) => ip,
            Err(Error::Interrupted) => return Err((130, String::new())),
            Err(e) => return Err((6, format!("could not resolve host {}: {}", url.host, e.text()))),
        };
        if verbose {
            print!("Connecting to {} ({}):{}... ", url.host, show(ip), url.port);
        }
        let conn = match Tcp::connect(ip, url.port, CONNECT_US, &mut |t| wait(ctx, t)) {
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
        let host = if url.port == 80 { url.host.clone() } else { format!("{}:{}", url.host, url.port) };
        let req = format!("GET {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {agent}\r\nAccept: */*\r\nConnection: close\r\n\r\n", url.path);
        conn.write_all(req.as_bytes(), IO_US, &mut |t| wait(ctx, t)).map_err(io_fail)?;
        let (head, rest) = read_head(ctx, &conn, &url)?;
        if verbose {
            println!("HTTP request sent, awaiting response... {} {}", head.status, head.reason);
        }
        if let (301 | 302 | 303 | 307 | 308, Some(loc)) = (head.status, &head.location) {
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
            sink(ctx, &piece)?;
        }
        if done {
            return Ok(total);
        }
        data = match conn.read(CHUNK, IO_US, &mut |t| wait(ctx, t)).map_err(io_fail)? {
            Some(d) => d,
            None if left.is_none() && chunked.is_none() => return Ok(total),
            None => return Err((18, "the connection closed before the end of the file".to_string())),
        };
    }
}

pub fn fetch(ctx: &mut Ctx, url: &str, max: usize) -> Result<Vec<u8>, String> {
    let (conn, head, rest) = open(ctx, url, "pkg/1 (Bramble)", false).map_err(|(code, msg)| if code == 130 { String::from("interrupted") } else { msg })?;
    if !(200..300).contains(&head.status) {
        return Err(format!("{} answered {} {}", head.url.text(), head.status, head.reason));
    }
    if head.length.is_some_and(|n| n > max as u64) {
        return Err(format!("{} is larger than expected", head.url.text()));
    }
    let mut data = Vec::new();
    let result = body(ctx, &conn, &head, rest, &mut |_, d| {
        if data.len() + d.len() > max || data.try_reserve(d.len()).is_err() {
            return Err((23, String::from("the download is larger than expected")));
        }
        data.extend_from_slice(d);
        Ok(())
    });
    drop(conn);
    match result {
        Ok(_) => Ok(data),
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

fn collect(file: &mut Vec<u8>, d: &[u8]) -> Result<(), Fail> {
    if file.len() + d.len() > FILE_MAX || file.try_reserve(d.len()).is_err() {
        return Err((23, format!("the file is larger than {} MiB", FILE_MAX >> 20)));
    }
    file.extend_from_slice(d);
    Ok(())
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
    let (conn, head, rest) = match open(ctx, url, "Wget/1.21 (Bramble)", verbose) {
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
    let mut file = Vec::new();
    let result = body(ctx, &conn, &head, rest, &mut |ctx, d| if to_stdout { emit(ctx, out, d) } else { collect(&mut file, d) });
    drop(conn);
    match result {
        Ok(n) => {
            if !to_stdout && let Err(e) = write_file(ctx, &target, &file, false) {
                println!("wget: {target}: {}", e.text());
                return 3;
            }
            if verbose {
                println!("'{}' saved [{n}] ({})", if to_stdout { "STDOUT" } else { &target }, rate(n, start));
            }
            ctx.end(0)
        }
        Err((_, msg)) => {
            if !msg.is_empty() {
                println!("wget: {msg}");
            }
            ctx.end(4)
        }
    }
}

pub fn curl(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("curl", a, "LsSf", "o") else { return 1 };
    let [url] = o.ops.as_slice() else {
        usage_error("curl", "expected one URL");
        return 2;
    };
    let fail = |ctx: &mut Ctx, (code, msg): Fail| {
        if !msg.is_empty() {
            println!("curl: ({code}) {msg}");
        }
        ctx.end(code)
    };
    let (conn, head, rest) = match open(ctx, url, "curl/8.5 (Bramble)", false) {
        Ok(v) => v,
        Err(f) => return fail(ctx, f),
    };
    if o.has('f') && head.status >= 400 {
        return fail(ctx, (22, format!("The requested URL returned error: {}", head.status)));
    }
    let target = o.get('o').filter(|t| *t != "-").map(str::to_string);
    let mut file = Vec::new();
    let result = body(ctx, &conn, &head, rest, &mut |ctx, d| if target.is_some() { collect(&mut file, d) } else { emit(ctx, out, d) });
    drop(conn);
    if let Err(f) = result {
        return fail(ctx, f);
    }
    if let Some(t) = target
        && let Err(e) = write_file(ctx, &t, &file, false)
    {
        return fail(ctx, (23, format!("{t}: {}", e.text())));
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
