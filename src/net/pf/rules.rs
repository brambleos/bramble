use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

pub type Ip6 = [u8; 16];

pub const FIREWALL_ANCHOR: &str = "com.bramble.firewall";

pub const FIN: u8 = 1;
pub const SYN: u8 = 2;
pub const RST: u8 = 4;
pub const ACK: u8 = 16;
const FLAG_LETTERS: [(char, u8); 8] = [('F', 1), ('S', 2), ('R', 4), ('P', 8), ('A', 16), ('U', 32), ('E', 64), ('W', 128)];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Pass,
    Block,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    In,
    Out,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Af {
    Inet,
    Inet6,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Policy {
    Drop,
    Return,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Addr {
    Any,
    Mine,
    Net(Ip6, u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Host {
    pub not: bool,
    pub addr: Addr,
}

const ANY: Host = Host { not: false, addr: Addr::Any };

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PortOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Range,
    Inside,
    Outside,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ports {
    pub op: PortOp,
    pub a: u16,
    pub b: u16,
}

impl Ports {
    pub fn has(&self, p: u16) -> bool {
        match self.op {
            PortOp::Eq => p == self.a,
            PortOp::Ne => p != self.a,
            PortOp::Lt => p < self.a,
            PortOp::Le => p <= self.a,
            PortOp::Gt => p > self.a,
            PortOp::Ge => p >= self.a,
            PortOp::Range => (self.a..=self.b).contains(&p),
            PortOp::Inside => p > self.a && p < self.b,
            PortOp::Outside => p < self.a || p > self.b,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Limits {
    pub max: Option<u32>,
    pub max_src: Option<u32>,
    pub rate: Option<(u32, u32)>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Rule {
    pub action: Action,
    pub policy: Option<Policy>,
    pub dir: Option<Dir>,
    pub log: u8,
    pub quick: bool,
    pub iface: Option<(bool, String)>,
    pub af: Option<Af>,
    pub proto: Option<u8>,
    pub src: Host,
    pub sport: Option<Ports>,
    pub dst: Host,
    pub dport: Option<Ports>,
    pub flags: Option<(u8, u8)>,
    pub icmp: Option<(u8, Option<u8>)>,
    pub keep: bool,
    pub limits: Limits,
    pub label: Option<String>,
    pub anchor: Option<String>,
}

impl Rule {
    fn new(action: Action) -> Self {
        Self {
            action,
            policy: None,
            dir: None,
            log: 0,
            quick: false,
            iface: None,
            af: None,
            proto: None,
            src: ANY,
            sport: None,
            dst: ANY,
            dport: None,
            flags: None,
            icmp: None,
            keep: false,
            limits: Limits::default(),
            label: None,
            anchor: None,
        }
    }
}

pub const TIMEOUTS: [(&str, u32); 15] = [
    ("tcp.first", 120),
    ("tcp.opening", 30),
    ("tcp.established", 86400),
    ("tcp.closing", 900),
    ("tcp.finwait", 45),
    ("tcp.closed", 90),
    ("udp.first", 60),
    ("udp.single", 30),
    ("udp.multiple", 60),
    ("icmp.first", 20),
    ("icmp.error", 10),
    ("other.first", 60),
    ("other.single", 30),
    ("other.multiple", 60),
    ("interval", 10),
];
pub const T_TCP_FIRST: usize = 0;
pub const T_TCP_OPENING: usize = 1;
pub const T_TCP_ESTABLISHED: usize = 2;
pub const T_TCP_CLOSING: usize = 3;
pub const T_TCP_FINWAIT: usize = 4;
pub const T_TCP_CLOSED: usize = 5;
pub const T_UDP_FIRST: usize = 6;
pub const T_UDP_SINGLE: usize = 7;
pub const T_UDP_MULTIPLE: usize = 8;
pub const T_ICMP_FIRST: usize = 9;
pub const T_ICMP_ERROR: usize = 10;
pub const T_OTHER_FIRST: usize = 11;
pub const T_OTHER_SINGLE: usize = 12;
pub const T_OTHER_MULTIPLE: usize = 13;
pub const T_INTERVAL: usize = 14;
pub const STATES_DEFAULT: u32 = 4096;
pub const STATES_MAX: u32 = 65536;

#[derive(Clone, PartialEq, Debug)]
pub struct Options {
    pub policy: Policy,
    pub skip: Vec<String>,
    pub loginterface: Option<String>,
    pub timeouts: [u32; 15],
    pub states: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self { policy: Policy::Drop, skip: Vec::new(), loginterface: None, timeouts: TIMEOUTS.map(|t| t.1), states: STATES_DEFAULT }
    }
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Ruleset {
    pub options: Options,
    pub rules: Vec<Rule>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct ParseError {
    pub line: usize,
    pub text: String,
}

const PROTOS: [(&str, u8); 11] = [
    ("icmp", 1),
    ("igmp", 2),
    ("tcp", 6),
    ("udp", 17),
    ("gre", 47),
    ("esp", 50),
    ("ah", 51),
    ("icmp6", 58),
    ("ipv6-icmp", 58),
    ("sctp", 132),
    ("ipencap", 4),
];

const SERVICES: [(&str, u16); 34] = [
    ("ftp-data", 20),
    ("ftp", 21),
    ("ssh", 22),
    ("telnet", 23),
    ("smtp", 25),
    ("domain", 53),
    ("bootps", 67),
    ("bootpc", 68),
    ("tftp", 69),
    ("http", 80),
    ("www", 80),
    ("kerberos", 88),
    ("pop3", 110),
    ("sunrpc", 111),
    ("ntp", 123),
    ("netbios-ns", 137),
    ("netbios-dgm", 138),
    ("netbios-ssn", 139),
    ("imap", 143),
    ("snmp", 161),
    ("ldap", 389),
    ("https", 443),
    ("microsoft-ds", 445),
    ("dhcpv6-client", 546),
    ("dhcpv6-server", 547),
    ("submission", 587),
    ("imaps", 993),
    ("pop3s", 995),
    ("nfsd", 2049),
    ("mysql", 3306),
    ("rdp", 3389),
    ("postgresql", 5432),
    ("mdns", 5353),
    ("vnc", 5900),
];

const ICMP_TYPES: [(&str, u8); 12] = [
    ("echorep", 0),
    ("unreach", 3),
    ("squench", 4),
    ("redir", 5),
    ("althost", 6),
    ("echoreq", 8),
    ("routeradv", 9),
    ("routersol", 10),
    ("timex", 11),
    ("paramprob", 12),
    ("timereq", 13),
    ("timerep", 14),
];

const ICMP6_TYPES: [(&str, u8); 13] = [
    ("unreach", 1),
    ("toobig", 2),
    ("timex", 3),
    ("paramprob", 4),
    ("echoreq", 128),
    ("echorep", 129),
    ("listqry", 130),
    ("listenrep", 131),
    ("listendone", 132),
    ("routersol", 133),
    ("routeradv", 134),
    ("neighbrsol", 135),
    ("neighbradv", 136),
];

const ICMP_CODES: [(&str, u8); 6] = [("net-unr", 0), ("host-unr", 1), ("proto-unr", 2), ("port-unr", 3), ("needfrag", 4), ("filter-prohib", 13)];
const ICMP6_CODES: [(&str, u8); 5] = [("noroute-unr", 0), ("admin-unr", 1), ("beyond-unr", 2), ("addr-unr", 3), ("port-unr", 4)];

fn lookup<T: Copy>(table: &[(&str, T)], name: &str) -> Option<T> {
    table.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

fn name_of<T: Copy + PartialEq>(table: &[(&'static str, T)], v: T) -> Option<&'static str> {
    table.iter().find(|(_, x)| *x == v).map(|(n, _)| *n)
}

pub fn proto_name(p: u8) -> String {
    name_of(&PROTOS, p).map_or_else(|| p.to_string(), str::to_string)
}

pub fn port_number(s: &str) -> Option<u16> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse().ok();
    }
    lookup(&SERVICES, s)
}

pub fn parse_ip4(s: &str) -> Option<[u8; 4]> {
    let mut ip = [0u8; 4];
    let mut parts = s.split('.');
    for b in ip.iter_mut() {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        *b = p.parse().ok()?;
    }
    parts.next().is_none().then_some(ip)
}

pub fn mapped(ip: [u8; 4]) -> Ip6 {
    let mut a = [0u8; 16];
    a[10] = 0xFF;
    a[11] = 0xFF;
    a[12..].copy_from_slice(&ip);
    a
}

pub fn v4(a: &Ip6) -> Option<[u8; 4]> {
    (a[..10] == [0; 10] && a[10] == 0xFF && a[11] == 0xFF).then(|| [a[12], a[13], a[14], a[15]])
}

fn hex_groups(part: &str, last: bool) -> Option<Vec<u16>> {
    let mut v = Vec::new();
    let pieces: Vec<&str> = part.split(':').collect();
    for (k, p) in pieces.iter().enumerate() {
        if last && k + 1 == pieces.len() && p.contains('.') {
            let ip = parse_ip4(p)?;
            v.push(u16::from_be_bytes([ip[0], ip[1]]));
            v.push(u16::from_be_bytes([ip[2], ip[3]]));
        } else {
            if p.is_empty() || p.len() > 4 || !p.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            v.push(u16::from_str_radix(p, 16).ok()?);
        }
    }
    Some(v)
}

pub fn parse_ip6(s: &str) -> Option<Ip6> {
    if s.len() < 2 || s.len() > 45 {
        return None;
    }
    let (head, tail) = match s.find("::") {
        Some(k) => (&s[..k], Some(&s[k + 2..])),
        None => (s, None),
    };
    if tail.is_some_and(|t| t.contains("::")) {
        return None;
    }
    let h = if head.is_empty() { Vec::new() } else { hex_groups(head, tail.is_none())? };
    let t = match tail {
        Some(t) if !t.is_empty() => hex_groups(t, true)?,
        _ => Vec::new(),
    };
    if (tail.is_none() && h.len() != 8) || (tail.is_some() && h.len() + t.len() > 7) {
        return None;
    }
    let mut g = [0u16; 8];
    g[..h.len()].copy_from_slice(&h);
    g[8 - t.len()..].copy_from_slice(&t);
    let mut a = [0u8; 16];
    for (k, v) in g.iter().enumerate() {
        a[2 * k..2 * k + 2].copy_from_slice(&v.to_be_bytes());
    }
    Some(a)
}

pub fn show_ip(a: &Ip6) -> String {
    if let Some(ip) = v4(a) {
        return format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]);
    }
    let g: Vec<u16> = (0..8).map(|k| u16::from_be_bytes([a[2 * k], a[2 * k + 1]])).collect();
    let (mut best, mut run) = ((0, 0), (0, 0));
    for (k, &v) in g.iter().enumerate() {
        if v == 0 {
            if run.1 == 0 {
                run.0 = k;
            }
            run.1 += 1;
            if run.1 > best.1 {
                best = run;
            }
        } else {
            run.1 = 0;
        }
    }
    let hex = |s: &[u16]| s.iter().map(|v| format!("{v:x}")).collect::<Vec<_>>().join(":");
    if best.1 < 2 {
        return hex(&g);
    }
    format!("{}::{}", hex(&g[..best.0]), hex(&g[best.0 + best.1..]))
}

pub fn masked(a: &Ip6, bits: u8) -> Ip6 {
    let mask = if bits == 0 { 0 } else { u128::MAX << (128 - bits.min(128) as u32) };
    (u128::from_be_bytes(*a) & mask).to_be_bytes()
}

pub fn within(a: &Ip6, net: &Ip6, bits: u8) -> bool {
    masked(a, bits) == masked(net, bits)
}

fn addr_family(a: &Addr) -> Option<Af> {
    match a {
        Addr::Net(ip, bits) if v4(ip).is_some() && *bits >= 96 => Some(Af::Inet),
        Addr::Net(..) => Some(Af::Inet6),
        _ => None,
    }
}

pub fn flags_text(f: u8) -> String {
    FLAG_LETTERS.iter().filter(|(_, b)| f & b != 0).map(|(c, _)| *c).collect()
}

fn parse_flags(s: &str) -> Option<u8> {
    let mut f = 0;
    for c in s.chars() {
        f |= FLAG_LETTERS.iter().find(|(l, _)| *l == c)?.1;
    }
    Some(f)
}

#[derive(Clone, PartialEq, Debug)]
enum Tok {
    Word(String),
    Quoted(String),
    Sym(&'static str),
}

const SYMS: [&str; 14] = ["!=", "<=", ">=", "<>", "><", "{", "}", "(", ")", ",", "!", "<", ">", "="];

fn tokenize(line: &str) -> Result<Vec<Tok>, String> {
    let b: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '"' {
            let start = i + 1;
            let Some(end) = b[start..].iter().position(|&x| x == '"') else { return Err("unterminated quote".to_string()) };
            out.push(Tok::Quoted(b[start..start + end].iter().collect()));
            i = start + end + 1;
            continue;
        }
        if let Some(s) = SYMS.iter().find(|s| {
            let n = s.chars().count();
            i + n <= b.len() && b[i..i + n].iter().copied().eq(s.chars())
        }) {
            out.push(Tok::Sym(s));
            i += s.chars().count();
            continue;
        }
        let start = i;
        while i < b.len() && !b[i].is_whitespace() && !matches!(b[i], '{' | '}' | '(' | ')' | ',' | '"' | '<' | '>' | '=') && !(b[i] == '!' && i == start) {
            i += 1;
        }
        if i == start {
            return Err(format!("unexpected '{}'", b[i]));
        }
        out.push(Tok::Word(b[start..i].iter().collect()));
    }
    Ok(out)
}

struct Cursor {
    toks: Vec<Tok>,
    at: usize,
}

impl Cursor {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn word(&self) -> Option<&str> {
        match self.peek() {
            Some(Tok::Word(w)) => Some(w),
            _ => None,
        }
    }

    fn is(&self, w: &str) -> bool {
        self.word() == Some(w)
    }

    fn sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Tok::Sym(x)) if *x == s)
    }

    fn eat(&mut self, w: &str) -> bool {
        let found = self.is(w) || self.sym(w);
        if found {
            self.at += 1;
        }
        found
    }

    fn next_word(&mut self, what: &str) -> Result<String, String> {
        match self.toks.get(self.at).cloned() {
            Some(Tok::Word(w)) | Some(Tok::Quoted(w)) => {
                self.at += 1;
                Ok(w)
            }
            Some(Tok::Sym(s)) => Err(format!("expected {what}, found '{s}'")),
            None => Err(format!("expected {what} at the end of the line")),
        }
    }

    fn expect(&mut self, s: &str) -> Result<(), String> {
        if self.eat(s) { Ok(()) } else { Err(format!("expected '{s}'")) }
    }

    fn done(&self) -> bool {
        self.at >= self.toks.len()
    }

    fn list<T>(&mut self, mut item: impl FnMut(&mut Self) -> Result<T, String>) -> Result<Vec<T>, String> {
        if !self.eat("{") {
            return Ok(vec![item(self)?]);
        }
        let mut v = Vec::new();
        while !self.eat("}") {
            if self.done() {
                return Err("missing '}'".to_string());
            }
            if self.eat(",") {
                continue;
            }
            v.push(item(self)?);
        }
        if v.is_empty() {
            return Err("empty list".to_string());
        }
        Ok(v)
    }
}

fn number(s: &str, what: &str) -> Result<u32, String> {
    s.parse::<u32>().map_err(|_| format!("{s}: not a valid {what}"))
}

fn parse_host(c: &mut Cursor) -> Result<Host, String> {
    let not = c.eat("!");
    if c.sym("<") {
        return Err("tables are not supported".to_string());
    }
    if c.sym("(") {
        return Err("interface addresses in parentheses are not supported; use self".to_string());
    }
    let w = c.next_word("an address")?;
    let addr = match w.as_str() {
        "any" => Addr::Any,
        "self" => Addr::Mine,
        "no-route" | "urpf-failed" => return Err(format!("{w} is not supported")),
        _ => {
            let (ip, bits) = match w.split_once('/') {
                Some((ip, b)) => (ip, Some(b)),
                None => (w.as_str(), None),
            };
            if let Some(a) = parse_ip4(ip) {
                let bits = match bits {
                    Some(b) => number(b, "prefix length").ok().filter(|b| *b <= 32).ok_or_else(|| format!("{w}: bad prefix length"))? as u8,
                    None => 32,
                };
                Addr::Net(masked(&mapped(a), 96 + bits), 96 + bits)
            } else if let Some(a) = parse_ip6(ip) {
                let bits = match bits {
                    Some(b) => number(b, "prefix length").ok().filter(|b| *b <= 128).ok_or_else(|| format!("{w}: bad prefix length"))? as u8,
                    None => 128,
                };
                Addr::Net(masked(&a, bits), bits)
            } else {
                return Err(format!("no IP address found for {w}"));
            }
        }
    };
    Ok(Host { not, addr })
}

fn port_value(s: &str) -> Result<u16, String> {
    port_number(s).ok_or_else(|| format!("unknown port {s}"))
}

fn parse_port(c: &mut Cursor) -> Result<Ports, String> {
    for (sym, op) in [("=", PortOp::Eq), ("!=", PortOp::Ne), ("<=", PortOp::Le), (">=", PortOp::Ge), ("<", PortOp::Lt), (">", PortOp::Gt)] {
        if c.eat(sym) {
            let a = port_value(&c.next_word("a port")?)?;
            return Ok(Ports { op, a, b: a });
        }
    }
    let w = c.next_word("a port")?;
    if let Some((x, y)) = w.split_once(':') {
        let (a, b) = (port_value(x)?, port_value(y)?);
        if a > b {
            return Err(format!("{w}: the range is backwards"));
        }
        return Ok(Ports { op: PortOp::Range, a, b });
    }
    let a = port_value(&w)?;
    for (sym, op) in [("><", PortOp::Inside), ("<>", PortOp::Outside)] {
        if c.eat(sym) {
            let b = port_value(&c.next_word("a port")?)?;
            return Ok(Ports { op, a, b });
        }
    }
    Ok(Ports { op: PortOp::Eq, a, b: a })
}

fn parse_proto(c: &mut Cursor) -> Result<u8, String> {
    let w = c.next_word("a protocol")?;
    if let Some(p) = lookup(&PROTOS, &w) {
        return Ok(p);
    }
    w.parse::<u8>().map_err(|_| format!("unknown protocol {w}"))
}

fn icmp_type(c: &mut Cursor, v6: bool) -> Result<(u8, Option<u8>), String> {
    let w = c.next_word("an ICMP type")?;
    let t = lookup(if v6 { &ICMP6_TYPES[..] } else { &ICMP_TYPES[..] }, &w).or_else(|| w.parse().ok()).ok_or_else(|| format!("unknown icmp type {w}"))?;
    if !c.eat("code") {
        return Ok((t, None));
    }
    let w = c.next_word("an ICMP code")?;
    let code = lookup(if v6 { &ICMP6_CODES[..] } else { &ICMP_CODES[..] }, &w).or_else(|| w.parse().ok()).ok_or_else(|| format!("unknown icmp code {w}"))?;
    Ok((t, Some(code)))
}

fn state_options(c: &mut Cursor, limits: &mut Limits) -> Result<(), String> {
    if !c.eat("(") {
        return Ok(());
    }
    loop {
        if c.eat(")") {
            return Ok(());
        }
        if c.eat(",") {
            continue;
        }
        let w = c.next_word("a state option")?;
        match w.as_str() {
            "max" => limits.max = Some(number(&c.next_word("a number")?, "number")?),
            "max-src-states" => limits.max_src = Some(number(&c.next_word("a number")?, "number")?),
            "max-src-conn-rate" => {
                let v = c.next_word("a rate like 10/5")?;
                let (n, s) = v.split_once('/').ok_or_else(|| format!("{v}: a rate is connections/seconds, like 10/5"))?;
                let (n, s) = (number(n, "number")?, number(s, "number of seconds")?);
                if n == 0 || s == 0 {
                    return Err(format!("{v}: both numbers must be above 0"));
                }
                limits.rate = Some((n, s));
            }
            _ => return Err(format!("state option {w} is not supported")),
        }
    }
}

fn parse_iface(c: &mut Cursor) -> Result<(bool, String), String> {
    let not = c.eat("!");
    let name = c.next_word("an interface")?;
    if name.is_empty() || name.len() > 15 {
        return Err(format!("{name}: not an interface name"));
    }
    Ok((not, name))
}

struct Spec {
    rule: Rule,
    ifaces: Vec<(bool, String)>,
    protos: Vec<u8>,
    srcs: Vec<Host>,
    sports: Vec<Ports>,
    dsts: Vec<Host>,
    dports: Vec<Ports>,
    state_set: bool,
    flags_set: bool,
}

fn parse_rule(c: &mut Cursor, action: Action) -> Result<Vec<Rule>, String> {
    let mut s = Spec { rule: Rule::new(action), ifaces: Vec::new(), protos: Vec::new(), srcs: Vec::new(), sports: Vec::new(), dsts: Vec::new(), dports: Vec::new(), state_set: false, flags_set: false };
    if action == Action::Block {
        if c.eat("drop") {
            s.rule.policy = Some(Policy::Drop);
        } else if c.eat("return") || c.eat("return-rst") || c.eat("return-icmp") || c.eat("return-icmp6") {
            s.rule.policy = Some(Policy::Return);
        }
    }
    if c.eat("in") {
        s.rule.dir = Some(Dir::In);
    } else if c.eat("out") {
        s.rule.dir = Some(Dir::Out);
    }
    if c.eat("log") {
        s.rule.log = 1;
        if c.eat("(") {
            while !c.eat(")") {
                if c.done() {
                    return Err("missing ')'".to_string());
                }
                if c.eat(",") {
                    continue;
                }
                match c.next_word("a log option")?.as_str() {
                    "all" => s.rule.log = 2,
                    w => return Err(format!("log option {w} is not supported")),
                }
            }
        }
    }
    s.rule.quick = c.eat("quick");
    if c.eat("on") {
        s.ifaces = c.list(parse_iface)?;
    }
    if c.eat("inet") {
        s.rule.af = Some(Af::Inet);
    } else if c.eat("inet6") {
        s.rule.af = Some(Af::Inet6);
    }
    if c.eat("proto") {
        s.protos = c.list(parse_proto)?;
    }
    if !c.eat("all") {
        if c.eat("from") {
            if !c.is("port") {
                s.srcs = c.list(parse_host)?;
            }
            if c.eat("port") {
                s.sports = c.list(parse_port)?;
            }
        }
        if c.eat("to") {
            if !c.is("port") {
                s.dsts = c.list(parse_host)?;
            }
            if c.eat("port") {
                s.dports = c.list(parse_port)?;
            }
        }
    }
    while !c.done() {
        let w = c.next_word("an option")?;
        match w.as_str() {
            "flags" => {
                s.flags_set = true;
                if c.eat("any") {
                    s.rule.flags = None;
                } else {
                    let f = c.next_word("flags like S/SA")?;
                    let (set, mask) = f.split_once('/').unwrap_or((f.as_str(), ""));
                    let set = parse_flags(set).ok_or_else(|| format!("{f}: bad flags"))?;
                    let mask = if mask.is_empty() { 0xFF } else { parse_flags(mask).ok_or_else(|| format!("{f}: bad flags"))? };
                    if set & !mask != 0 {
                        return Err(format!("{f}: the flags must be within the mask"));
                    }
                    s.rule.flags = Some((set, mask));
                }
            }
            "icmp-type" => s.rule.icmp = Some(icmp_type(c, false)?),
            "icmp6-type" => {
                s.rule.icmp = Some(icmp_type(c, true)?);
                if s.rule.af.is_none() {
                    s.rule.af = Some(Af::Inet6);
                }
            }
            "keep" | "modulate" => {
                c.expect("state")?;
                s.rule.keep = true;
                s.state_set = true;
                state_options(c, &mut s.rule.limits)?;
            }
            "synproxy" => return Err("synproxy state is not supported".to_string()),
            "no" => {
                c.expect("state")?;
                s.rule.keep = false;
                s.state_set = true;
            }
            "label" => s.rule.label = Some(c.next_word("a label")?),
            "tag" | "tagged" | "queue" | "rtable" | "probability" | "tos" | "user" | "group" | "os" | "allow-opts" | "route-to" | "reply-to" | "dup-to" | "fastroute" => {
                return Err(format!("{w} is not supported"));
            }
            _ => return Err(format!("unexpected '{w}'")),
        }
    }
    if action == Action::Pass && !s.state_set {
        s.rule.keep = true;
    }
    if action == Action::Block && s.rule.keep {
        return Err("block rules cannot keep state".to_string());
    }
    if s.rule.limits != Limits::default() && !s.rule.keep {
        return Err("limits need keep state".to_string());
    }
    expand(s)
}

fn expand(s: Spec) -> Result<Vec<Rule>, String> {
    let opt = |n: usize| -> Vec<Option<usize>> { if n == 0 { vec![None] } else { (0..n).map(Some).collect() } };
    let mut out = Vec::new();
    let mut mismatch = false;
    for i in opt(s.ifaces.len()) {
        for p in opt(s.protos.len()) {
            for a in opt(s.srcs.len()) {
                for ap in opt(s.sports.len()) {
                    for b in opt(s.dsts.len()) {
                        for bp in opt(s.dports.len()) {
                            let mut r = s.rule.clone();
                            r.iface = i.map(|k| s.ifaces[k].clone());
                            r.proto = p.map(|k| s.protos[k]);
                            r.src = a.map_or(ANY, |k| s.srcs[k]);
                            r.sport = ap.map(|k| s.sports[k]);
                            r.dst = b.map_or(ANY, |k| s.dsts[k]);
                            r.dport = bp.map(|k| s.dports[k]);
                            let fams = [addr_family(&r.src.addr), addr_family(&r.dst.addr), match r.proto {
                                Some(1) => Some(Af::Inet),
                                Some(58) => Some(Af::Inet6),
                                _ => None,
                            }];
                            let mut af = r.af;
                            let mut clash = false;
                            for f in fams.into_iter().flatten() {
                                match af {
                                    Some(x) if x != f => clash = true,
                                    _ => af = Some(f),
                                }
                            }
                            if clash {
                                mismatch = true;
                                continue;
                            }
                            r.af = af;
                            if (r.sport.is_some() || r.dport.is_some()) && !matches!(r.proto, Some(6) | Some(17)) {
                                return Err("port only applies to tcp/udp".to_string());
                            }
                            if let Some((t, _)) = r.icmp {
                                match (r.proto, r.af) {
                                    (Some(1), _) | (Some(58), _) => {}
                                    _ => return Err(format!("icmp-type {t} needs proto icmp or icmp6")),
                                }
                            }
                            if s.flags_set && r.flags.is_some() && !matches!(r.proto, None | Some(6)) {
                                return Err("flags only apply to tcp".to_string());
                            }
                            if r.action == Action::Pass && r.keep && !s.flags_set && matches!(r.proto, None | Some(6)) {
                                r.flags = Some((SYN, SYN | ACK));
                            }
                            if !matches!(r.proto, None | Some(6)) {
                                r.flags = None;
                            }
                            out.push(r);
                        }
                    }
                }
            }
        }
    }
    if out.is_empty() && mismatch {
        return Err("address family mismatch".to_string());
    }
    Ok(out)
}

fn parse_set(c: &mut Cursor, o: &mut Options) -> Result<(), String> {
    let w = c.next_word("an option")?;
    match w.as_str() {
        "block-policy" => {
            o.policy = match c.next_word("drop or return")?.as_str() {
                "drop" => Policy::Drop,
                "return" => Policy::Return,
                x => return Err(format!("block-policy {x}: use drop or return")),
            }
        }
        "skip" => {
            c.expect("on")?;
            for (not, name) in c.list(parse_iface)? {
                if not {
                    return Err("set skip on cannot use !".to_string());
                }
                if !o.skip.contains(&name) {
                    o.skip.push(name);
                }
            }
        }
        "loginterface" => {
            let name = c.next_word("an interface")?;
            o.loginterface = if name == "none" { None } else { Some(name) };
        }
        "timeout" => {
            let mut one = |c: &mut Cursor| -> Result<(), String> {
                let name = c.next_word("a timeout name")?;
                let k = TIMEOUTS.iter().position(|(n, _)| *n == name).ok_or_else(|| format!("unknown timeout {name}"))?;
                let v = number(&c.next_word("seconds")?, "number of seconds")?;
                if k == T_INTERVAL && v == 0 {
                    return Err("interval must be above 0".to_string());
                }
                o.timeouts[k] = v;
                Ok(())
            };
            c.list(&mut one)?;
        }
        "limit" => {
            let mut one = |c: &mut Cursor| -> Result<(), String> {
                let name = c.next_word("a limit name")?;
                let v = number(&c.next_word("a number")?, "number")?;
                match name.as_str() {
                    "states" if (1..=STATES_MAX).contains(&v) => o.states = v,
                    "states" => return Err(format!("limit states must be from 1 to {STATES_MAX}")),
                    _ => return Err(format!("limit {name} is not supported")),
                }
                Ok(())
            };
            c.list(&mut one)?;
        }
        "state-policy" => {
            let p = c.next_word("floating")?;
            if p != "floating" {
                return Err(format!("state-policy {p} is not supported; states are floating"));
            }
        }
        "debug" | "optimization" | "ruleset-optimization" | "fingerprints" | "hostid" | "reassemble" => {
            while !c.done() {
                c.at += 1;
            }
        }
        _ => return Err(format!("set {w} is not supported")),
    }
    if !c.done() {
        return Err("unexpected words after the option".to_string());
    }
    Ok(())
}

fn strip_comment(line: &str) -> &str {
    let mut quoted = false;
    for (k, ch) in line.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            '#' if !quoted => return &line[..k],
            _ => {}
        }
    }
    line
}

fn expand_macros(line: &str, macros: &[(String, String)]) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = line;
    while let Some(k) = rest.find('$') {
        out.push_str(&rest[..k]);
        let after = &rest[k + 1..];
        let n = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(after.len());
        let name = &after[..n];
        let Some((_, v)) = macros.iter().rev().find(|(m, _)| m == name) else { return Err(format!("macro '{name}' not defined")) };
        out.push_str(v);
        rest = &after[n..];
    }
    out.push_str(rest);
    Ok(out)
}

fn macro_def(line: &str) -> Option<(String, String)> {
    let (name, value) = line.split_once('=')?;
    let name = name.trim();
    if name.is_empty() || !name.starts_with(|c: char| c.is_ascii_alphabetic()) || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    if matches!(name, "pass" | "block" | "set" | "anchor" | "table" | "match" | "scrub") {
        return None;
    }
    let v = value.trim();
    let v = v.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(v);
    Some((name.to_string(), v.to_string()))
}

pub fn parse(text: &str) -> Result<Ruleset, ParseError> {
    let mut set = Ruleset::default();
    let mut macros: Vec<(String, String)> = Vec::new();
    let mut pending = String::new();
    let mut first = 0;
    for (k, raw) in text.lines().enumerate() {
        if pending.is_empty() {
            first = k + 1;
        }
        let line = strip_comment(raw);
        if let Some(cont) = line.strip_suffix('\\') {
            pending.push_str(cont);
            pending.push(' ');
            continue;
        }
        pending.push_str(line);
        let stmt = core::mem::take(&mut pending);
        statement(&stmt, &mut set, &mut macros).map_err(|text| ParseError { line: first, text })?;
    }
    if !pending.is_empty() {
        statement(&pending, &mut set, &mut macros).map_err(|text| ParseError { line: first, text })?;
    }
    Ok(set)
}

fn statement(stmt: &str, set: &mut Ruleset, macros: &mut Vec<(String, String)>) -> Result<(), String> {
    if stmt.trim().is_empty() {
        return Ok(());
    }
    if let Some((name, value)) = macro_def(stmt) {
        let value = expand_macros(&value, macros)?;
        macros.push((name, value));
        return Ok(());
    }
    let line = expand_macros(stmt, macros)?;
    let mut c = Cursor { toks: tokenize(&line)?, at: 0 };
    let head = c.next_word("a rule")?;
    match head.as_str() {
        "pass" => set.rules.extend(parse_rule(&mut c, Action::Pass)?),
        "block" => {
            let policy = set.options.policy;
            set.rules.extend(parse_rule(&mut c, Action::Block)?.into_iter().map(|mut r| {
                r.policy.get_or_insert(policy);
                r
            }));
        }
        "set" => parse_set(&mut c, &mut set.options)?,
        "anchor" => {
            let name = c.next_word("an anchor name")?;
            if name.is_empty() || name.contains('/') || name.contains('*') {
                return Err(format!("anchor \"{name}\": nested and wildcard anchors are not supported"));
            }
            let mut r = Rule::new(Action::Pass);
            if c.eat("in") {
                r.dir = Some(Dir::In);
            } else if c.eat("out") {
                r.dir = Some(Dir::Out);
            }
            c.eat("all");
            if !c.done() {
                return Err("anchors take only a name and in or out".to_string());
            }
            r.anchor = Some(name);
            set.rules.push(r);
        }
        "table" => return Err("tables are not supported".to_string()),
        "match" | "scrub" | "nat" | "rdr" | "binat" | "antispoof" | "altq" | "queue" | "load" | "nat-anchor" | "rdr-anchor" | "binat-anchor" | "scrub-anchor" | "dummynet-anchor" | "dummynet" => {
            return Err(format!("{head} is not supported"));
        }
        _ => return Err(format!("syntax error near '{head}'")),
    }
    Ok(())
}

fn host_text(h: &Host) -> String {
    let a = match h.addr {
        Addr::Any => "any".to_string(),
        Addr::Mine => "self".to_string(),
        Addr::Net(ip, bits) => match v4(&ip) {
            Some(_) if bits >= 96 => {
                if bits == 128 {
                    show_ip(&ip)
                } else {
                    format!("{}/{}", show_ip(&ip), bits - 96)
                }
            }
            _ if bits == 128 => show_ip(&ip),
            _ => format!("{}/{bits}", show_ip(&ip)),
        },
    };
    if h.not { format!("! {a}") } else { a }
}

fn ports_text(p: &Ports) -> String {
    match p.op {
        PortOp::Eq => format!("= {}", p.a),
        PortOp::Ne => format!("!= {}", p.a),
        PortOp::Lt => format!("< {}", p.a),
        PortOp::Le => format!("<= {}", p.a),
        PortOp::Gt => format!("> {}", p.a),
        PortOp::Ge => format!(">= {}", p.a),
        PortOp::Range => format!("{}:{}", p.a, p.b),
        PortOp::Inside => format!("{} >< {}", p.a, p.b),
        PortOp::Outside => format!("{} <> {}", p.a, p.b),
    }
}

pub fn icmp_text(v6: bool, t: u8, code: Option<u8>) -> String {
    let name = name_of(if v6 { &ICMP6_TYPES[..] } else { &ICMP_TYPES[..] }, t).map_or_else(|| t.to_string(), str::to_string);
    let mut s = format!("icmp{}-type {name}", if v6 { "6" } else { "" });
    if let Some(c) = code {
        let cn = name_of(if v6 { &ICMP6_CODES[..] } else { &ICMP_CODES[..] }, c).filter(|_| t == if v6 { 1 } else { 3 }).map_or_else(|| c.to_string(), str::to_string);
        s += &format!(" code {cn}");
    }
    s
}

pub fn rule_text(r: &Rule) -> String {
    if let Some(name) = &r.anchor {
        let dir = match r.dir {
            Some(Dir::In) => " in",
            Some(Dir::Out) => " out",
            None => "",
        };
        return format!("anchor \"{name}\"{dir} all");
    }
    let mut s = String::from(match r.action {
        Action::Pass => "pass",
        Action::Block => "block",
    });
    match r.policy {
        Some(Policy::Drop) => s += " drop",
        Some(Policy::Return) => s += " return",
        None => {}
    }
    match r.dir {
        Some(Dir::In) => s += " in",
        Some(Dir::Out) => s += " out",
        None => {}
    }
    match r.log {
        1 => s += " log",
        2 => s += " log (all)",
        _ => {}
    }
    if r.quick {
        s += " quick";
    }
    if let Some((not, name)) = &r.iface {
        s += &format!(" on {}{name}", if *not { "! " } else { "" });
    }
    match r.af {
        Some(Af::Inet) => s += " inet",
        Some(Af::Inet6) => s += " inet6",
        None => {}
    }
    if let Some(p) = r.proto {
        s += &format!(" proto {}", proto_name(p));
    }
    if r.src == ANY && r.dst == ANY && r.sport.is_none() && r.dport.is_none() {
        s += " all";
    } else {
        s += &format!(" from {}", host_text(&r.src));
        if let Some(p) = &r.sport {
            s += &format!(" port {}", ports_text(p));
        }
        s += &format!(" to {}", host_text(&r.dst));
        if let Some(p) = &r.dport {
            s += &format!(" port {}", ports_text(p));
        }
    }
    if let Some((set, mask)) = r.flags {
        s += &format!(" flags {}/{}", flags_text(set), flags_text(mask));
    } else if r.action == Action::Pass && r.keep && matches!(r.proto, None | Some(6)) {
        s += " flags any";
    }
    if let Some((t, code)) = r.icmp {
        s += &format!(" {}", icmp_text(r.af == Some(Af::Inet6) || r.proto == Some(58), t, code));
    }
    if r.action == Action::Pass {
        s += if r.keep { " keep state" } else { " no state" };
        let mut opts = Vec::new();
        if let Some(n) = r.limits.max {
            opts.push(format!("max {n}"));
        }
        if let Some(n) = r.limits.max_src {
            opts.push(format!("max-src-states {n}"));
        }
        if let Some((n, t)) = r.limits.rate {
            opts.push(format!("max-src-conn-rate {n}/{t}"));
        }
        if !opts.is_empty() {
            s += &format!(" ({})", opts.join(", "));
        }
    }
    if let Some(l) = &r.label {
        s += &format!(" label \"{l}\"");
    }
    s
}

pub fn options_text(o: &Options) -> Vec<String> {
    let mut v = Vec::new();
    if !o.skip.is_empty() {
        v.push(format!("set skip on {}", if o.skip.len() == 1 { o.skip[0].clone() } else { format!("{{ {} }}", o.skip.join(" ")) }));
    }
    v.push(format!("set block-policy {}", if o.policy == Policy::Drop { "drop" } else { "return" }));
    if let Some(l) = &o.loginterface {
        v.push(format!("set loginterface {l}"));
    }
    v.push(format!("set limit states {}", o.states));
    v
}
