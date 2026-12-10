use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::rules::{self, ACK, Action, Addr, Af, Dir, FIN, Host, Ip6, Options, Policy, RST, Rule, Ruleset, SYN};

const SOURCES_MAX: usize = 4096;
const CLOSED: u8 = 0;
const SYN_SENT: u8 = 2;
const ESTABLISHED: u8 = 4;
const CLOSING: u8 = 7;
const FIN_WAIT_2: u8 = 9;
const TIME_WAIT: u8 = 10;
const TCP_NAMES: [&str; 11] = ["CLOSED", "LISTEN", "SYN_SENT", "SYN_RCVD", "ESTABLISHED", "CLOSE_WAIT", "FIN_WAIT_1", "CLOSING", "LAST_ACK", "FIN_WAIT_2", "TIME_WAIT"];
const SINGLE: u8 = 1;
const MULTIPLE: u8 = 2;
const UDP_NAMES: [&str; 3] = ["NO_TRAFFIC", "SINGLE", "MULTIPLE"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Inner {
    pub src: Ip6,
    pub dst: Ip6,
    pub proto: u8,
    pub sport: u16,
    pub dport: u16,
}

#[derive(Clone, Debug)]
pub struct Pkt<'a> {
    pub dir: Dir,
    pub iface: &'a str,
    pub v6: bool,
    pub src: Ip6,
    pub dst: Ip6,
    pub proto: u8,
    pub sport: u16,
    pub dport: u16,
    pub flags: u8,
    pub icmp: Option<(u8, u8)>,
    pub len: u32,
    pub inner: Option<Inner>,
}

pub fn icmp_proto(v6: bool) -> u8 {
    if v6 { 58 } else { 1 }
}

impl Pkt<'_> {
    fn icmp_kind(&self) -> Option<u8> {
        self.icmp.filter(|_| self.proto == icmp_proto(self.v6)).map(|i| i.0)
    }

    pub fn echo_request(&self) -> bool {
        self.icmp_kind() == Some(if self.v6 { 128 } else { 8 })
    }

    pub fn echo(&self) -> bool {
        matches!((self.v6, self.icmp_kind()), (false, Some(0 | 8)) | (true, Some(128 | 129)))
    }

    pub fn error(&self) -> bool {
        matches!((self.v6, self.icmp_kind()), (false, Some(3 | 4 | 5 | 11 | 12)) | (true, Some(1..=4)))
    }

    fn tracked(&self) -> bool {
        !matches!(self.proto, 1 | 58) || self.echo()
    }
}

pub fn always(p: &Pkt) -> bool {
    match (p.v6, p.proto) {
        (false, 17) => matches!((p.dir, p.sport, p.dport), (Dir::In, 67, 68) | (Dir::Out, 68, 67)),
        (true, 17) => matches!((p.dir, p.sport, p.dport), (Dir::In, 547, 546) | (Dir::Out, 546, 547)),
        (true, 58) => matches!(p.icmp, Some((130..=137 | 143, _))),
        _ => false,
    }
}

pub fn group(a: &Ip6) -> bool {
    match rules::v4(a) {
        Some(ip) => ip[0] & 0xF0 == 0xE0 || ip == [255; 4],
        None => a[0] == 0xFF,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    Pass,
    Block(Policy),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Decision {
    pub verdict: Verdict,
    pub log: Option<String>,
    pub created: bool,
}

impl Decision {
    fn pass() -> Self {
        Self { verdict: Verdict::Pass, log: None, created: false }
    }
}

#[derive(Clone, Debug)]
pub struct Counted {
    pub rule: Rule,
    pub uid: u32,
    pub evals: u64,
    pub packets: u64,
    pub bytes: u64,
    pub states: u32,
}

#[derive(Clone, Debug)]
pub struct Anchor {
    pub name: String,
    pub rules: Vec<Counted>,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Counters {
    pub searches: u64,
    pub inserts: u64,
    pub removals: u64,
    pub matches: u64,
    pub state_limit: u64,
    pub src_limit: u64,
    pub short: u64,
    pub packets: [[[u64; 2]; 2]; 2],
    pub bytes: [[[u64; 2]; 2]; 2],
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Key {
    proto: u8,
    a: (Ip6, u16),
    b: (Ip6, u16),
}

fn key(proto: u8, s: (Ip6, u16), d: (Ip6, u16)) -> Key {
    if s <= d { Key { proto, a: s, b: d } } else { Key { proto, a: d, b: s } }
}

#[derive(Clone, Debug)]
pub struct State {
    pub proto: u8,
    pub v6: bool,
    pub dir: Dir,
    pub init: (Ip6, u16),
    pub resp: (Ip6, u16),
    pub peer: [u8; 2],
    pub created: u64,
    pub expire: u64,
    pub packets: [u64; 2],
    pub bytes: [u64; 2],
    pub rule: Option<String>,
    uid: u32,
    log_all: bool,
    group: bool,
}

pub struct Filter {
    pub enabled: bool,
    pub since: u64,
    pub options: Options,
    pub main: Vec<Counted>,
    pub anchors: Vec<Anchor>,
    pub counters: Counters,
    states: BTreeMap<Key, State>,
    groups: Vec<Key>,
    sources: BTreeMap<(u32, Ip6), VecDeque<u64>>,
    last_purge: u64,
    next_uid: u32,
}

impl Default for Filter {
    fn default() -> Self {
        Self::new()
    }
}

fn dir_index(d: Dir) -> usize {
    usize::from(d == Dir::Out)
}

fn host_ok(h: &Host, a: &Ip6, mine: &dyn Fn(&Ip6) -> bool) -> bool {
    let m = match h.addr {
        Addr::Any => true,
        Addr::Mine => mine(a),
        Addr::Net(n, bits) => rules::within(a, &n, bits),
    };
    m != h.not
}

pub fn matches(r: &Rule, p: &Pkt, mine: &dyn Fn(&Ip6) -> bool) -> bool {
    if r.dir.is_some_and(|d| d != p.dir) {
        return false;
    }
    if let Some((not, name)) = &r.iface
        && (name == p.iface) == *not
    {
        return false;
    }
    match r.af {
        Some(Af::Inet) if p.v6 => return false,
        Some(Af::Inet6) if !p.v6 => return false,
        _ => {}
    }
    if r.proto.is_some_and(|x| x != p.proto) {
        return false;
    }
    if !host_ok(&r.src, &p.src, mine) || !host_ok(&r.dst, &p.dst, mine) {
        return false;
    }
    let ported = matches!(p.proto, 6 | 17);
    if let Some(ports) = r.sport
        && (!ported || !ports.has(p.sport))
    {
        return false;
    }
    if let Some(ports) = r.dport
        && (!ported || !ports.has(p.dport))
    {
        return false;
    }
    if p.proto == 6
        && let Some((set, mask)) = r.flags
        && p.flags & mask != set
    {
        return false;
    }
    if let Some((t, c)) = r.icmp {
        match p.icmp {
            Some((pt, pc)) if p.proto == icmp_proto(p.v6) && pt == t && c.is_none_or(|c| c == pc) => {}
            _ => return false,
        }
    }
    true
}

fn end_text(a: &(Ip6, u16)) -> String {
    let ip = rules::show_ip(&a.0);
    if rules::v4(&a.0).is_some() { format!("{ip}:{}", a.1) } else { format!("{ip}[{}]", a.1) }
}

fn clock(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn rate(n: u64, ms: u64) -> String {
    let tenths = (n * 10_000).checked_div(ms).unwrap_or(0);
    format!("{}.{}/s", tenths / 10, tenths % 10)
}

pub fn packet_text(p: &Pkt) -> String {
    let (s, d) = (rules::show_ip(&p.src), rules::show_ip(&p.dst));
    match p.proto {
        6 => {
            let f = rules::flags_text(p.flags & 0x3F);
            format!("{s}.{} > {d}.{}: tcp {}", p.sport, p.dport, if f.is_empty() { ".".to_string() } else { f })
        }
        17 => format!("{s}.{} > {d}.{}: udp", p.sport, p.dport),
        1 | 58 => match p.icmp {
            Some((t, c)) => format!("{s} > {d}: {}", rules::icmp_text(p.v6, t, Some(c)).replace("-type", "")),
            None => format!("{s} > {d}: icmp"),
        },
        n => format!("{s} > {d}: proto {}", rules::proto_name(n)),
    }
}

impl Filter {
    pub fn new() -> Self {
        Self {
            enabled: false,
            since: 0,
            options: Options::default(),
            main: Vec::new(),
            anchors: Vec::new(),
            counters: Counters::default(),
            states: BTreeMap::new(),
            groups: Vec::new(),
            sources: BTreeMap::new(),
            last_purge: 0,
            next_uid: 1,
        }
    }

    fn counted(&mut self, rules: Vec<Rule>) -> Vec<Counted> {
        rules
            .into_iter()
            .map(|rule| {
                let uid = self.next_uid;
                self.next_uid = self.next_uid.wrapping_add(1).max(1);
                Counted { rule, uid, evals: 0, packets: 0, bytes: 0, states: 0 }
            })
            .collect()
    }

    pub fn load(&mut self, set: Ruleset) {
        self.options = set.options;
        self.main = self.counted(set.rules);
        self.relink();
    }

    pub fn load_anchor(&mut self, name: &str, rules: Vec<Rule>) {
        let rules = self.counted(rules);
        match self.anchors.iter_mut().find(|a| a.name == name) {
            Some(a) => a.rules = rules,
            None => self.anchors.push(Anchor { name: name.to_string(), rules }),
        }
        self.relink();
    }

    fn relink(&mut self) {
        let live: Vec<u32> = self.main.iter().chain(self.anchors.iter().flat_map(|a| a.rules.iter())).map(|c| c.uid).collect();
        for s in self.states.values_mut() {
            if !live.contains(&s.uid) {
                s.uid = 0;
            }
        }
        self.sources.retain(|(uid, _), _| live.contains(uid));
    }

    pub fn clear_rules(&mut self) {
        self.main.clear();
        self.relink();
    }

    pub fn anchor(&self, name: &str) -> Option<&Anchor> {
        self.anchors.iter().find(|a| a.name == name)
    }

    pub fn enable(&mut self, now: u64) -> bool {
        if self.enabled {
            return false;
        }
        self.enabled = true;
        self.since = now;
        self.last_purge = now;
        true
    }

    pub fn disable(&mut self) -> bool {
        core::mem::replace(&mut self.enabled, false)
    }

    pub fn state_count(&self) -> usize {
        self.states.len()
    }

    pub fn states(&self) -> impl Iterator<Item = &State> {
        self.states.values()
    }

    fn rule_mut(&mut self, uid: u32) -> Option<&mut Counted> {
        if uid == 0 {
            return None;
        }
        self.main.iter_mut().chain(self.anchors.iter_mut().flat_map(|a| a.rules.iter_mut())).find(|c| c.uid == uid)
    }

    fn remove(&mut self, k: &Key) {
        if let Some(s) = self.states.remove(k) {
            self.counters.removals += 1;
            if s.group {
                self.groups.retain(|g| g != k);
            }
            if let Some(c) = self.rule_mut(s.uid) {
                c.states = c.states.saturating_sub(1);
            }
        }
    }

    pub fn flush_states(&mut self) -> usize {
        let keys: Vec<Key> = self.states.keys().copied().collect();
        for k in &keys {
            self.remove(k);
        }
        keys.len()
    }

    pub fn purge(&mut self, now: u64) {
        let gap = self.options.timeouts[rules::T_INTERVAL] as u64 * 1000;
        if now < self.last_purge + gap {
            return;
        }
        self.last_purge = now;
        let old: Vec<Key> = self.states.iter().filter(|(_, s)| s.expire <= now).map(|(k, _)| *k).collect();
        for k in &old {
            self.remove(k);
        }
        let window = |uid: u32, me: &Self| me.main.iter().chain(me.anchors.iter().flat_map(|a| a.rules.iter())).find(|c| c.uid == uid).and_then(|c| c.rule.limits.rate).map_or(0, |r| r.1 as u64 * 1000);
        let spans: Vec<((u32, Ip6), u64)> = self.sources.keys().map(|k| (*k, window(k.0, self))).collect();
        for (k, span) in spans {
            if let Some(q) = self.sources.get_mut(&k) {
                while q.front().is_some_and(|t| t + span <= now) {
                    q.pop_front();
                }
                if q.is_empty() {
                    self.sources.remove(&k);
                }
            }
        }
    }

    fn timeout(&self, k: usize) -> u64 {
        self.options.timeouts[k] as u64 * 1000
    }

    fn advance(&mut self, k: &Key, p: &Pkt, now: u64) -> Option<String> {
        let t = self.options.timeouts;
        let ms = |i: usize| t[i] as u64 * 1000;
        let s = self.states.get_mut(k)?;
        let from = usize::from((p.src, p.sport) != s.init);
        s.packets[from] += 1;
        s.bytes[from] += p.len as u64;
        let (src, dst) = (from, 1 - from);
        let wait = match s.proto {
            6 => {
                if p.flags & SYN != 0 && s.peer[src] < SYN_SENT {
                    s.peer[src] = SYN_SENT;
                }
                if p.flags & FIN != 0 && s.peer[src] < CLOSING {
                    s.peer[src] = CLOSING;
                }
                if p.flags & ACK != 0 {
                    if s.peer[dst] == SYN_SENT {
                        s.peer[dst] = ESTABLISHED;
                    } else if s.peer[dst] == CLOSING {
                        s.peer[dst] = FIN_WAIT_2;
                    }
                }
                if p.flags & RST != 0 {
                    s.peer = [TIME_WAIT, TIME_WAIT];
                }
                let (a, b) = (s.peer[src], s.peer[dst]);
                if a >= FIN_WAIT_2 && b >= FIN_WAIT_2 {
                    ms(rules::T_TCP_CLOSED)
                } else if a >= CLOSING && b >= CLOSING {
                    ms(rules::T_TCP_FINWAIT)
                } else if a < ESTABLISHED || b < ESTABLISHED {
                    ms(rules::T_TCP_OPENING)
                } else if a >= CLOSING || b >= CLOSING {
                    ms(rules::T_TCP_CLOSING)
                } else {
                    ms(rules::T_TCP_ESTABLISHED)
                }
            }
            1 | 58 => ms(if from == 1 { rules::T_ICMP_ERROR } else { rules::T_ICMP_FIRST }),
            proto => {
                if s.peer[src] < SINGLE {
                    s.peer[src] = SINGLE;
                }
                if s.peer[dst] == SINGLE {
                    s.peer[dst] = MULTIPLE;
                }
                let both = s.peer[src] == MULTIPLE && s.peer[dst] == MULTIPLE;
                match (proto, both) {
                    (17, true) => ms(rules::T_UDP_MULTIPLE),
                    (17, false) => ms(rules::T_UDP_SINGLE),
                    (_, true) => ms(rules::T_OTHER_MULTIPLE),
                    _ => ms(rules::T_OTHER_SINGLE),
                }
            }
        };
        s.expire = now + wait;
        s.log_all.then(|| format!("state {}: pass {} on {}: {}", s.rule.as_deref().unwrap_or("-"), if p.dir == Dir::In { "in" } else { "out" }, p.iface, packet_text(p)))
    }

    fn find(&mut self, p: &Pkt, now: u64) -> Option<Key> {
        self.counters.searches += 1;
        let k = key(p.proto, (p.src, p.sport), (p.dst, p.dport));
        if let Some(s) = self.states.get(&k) {
            if s.expire > now {
                return Some(k);
            }
            self.remove(&k);
        }
        if p.dir == Dir::In && !p.echo() {
            let at = self.groups.iter().copied().find(|g| {
                self.states.get(g).is_some_and(|s| s.proto == p.proto && s.dir == Dir::Out && s.init == (p.dst, p.dport) && s.resp.1 == p.sport && s.v6 == p.v6 && s.expire > now)
            });
            if at.is_some() {
                return at;
            }
        }
        None
    }

    fn related(&mut self, inner: &Inner, now: u64) -> bool {
        self.counters.searches += 1;
        let k = key(inner.proto, (inner.src, inner.sport), (inner.dst, inner.dport));
        self.states.get(&k).is_some_and(|s| s.expire > now)
    }

    fn evaluate(&mut self, p: &Pkt, mine: &dyn Fn(&Ip6) -> bool) -> Option<(Option<usize>, usize)> {
        let mut last = None;
        for k in 0..self.main.len() {
            self.main[k].evals += 1;
            if let Some(name) = self.main[k].rule.anchor.clone() {
                if self.main[k].rule.dir.is_some_and(|d| d != p.dir) {
                    continue;
                }
                let Some(ai) = self.anchors.iter().position(|a| a.name == name) else { continue };
                for j in 0..self.anchors[ai].rules.len() {
                    let c = &mut self.anchors[ai].rules[j];
                    c.evals += 1;
                    if matches(&c.rule, p, mine) {
                        last = Some((Some(ai), j));
                        if c.rule.quick {
                            return last;
                        }
                    }
                }
                continue;
            }
            if matches(&self.main[k].rule, p, mine) {
                last = Some((None, k));
                if self.main[k].rule.quick {
                    return last;
                }
            }
        }
        last
    }

    fn rule_name(&self, at: (Option<usize>, usize)) -> String {
        match at {
            (None, k) => format!("{k}"),
            (Some(ai), j) => {
                let name = &self.anchors[ai].name;
                let host = self.main.iter().position(|c| c.rule.anchor.as_deref() == Some(name.as_str())).unwrap_or(0);
                format!("{host}.{name}.{j}")
            }
        }
    }

    fn count(&mut self, p: &Pkt, pass: bool) {
        let (d, f, v) = (dir_index(p.dir), usize::from(p.v6), usize::from(!pass));
        self.counters.packets[d][f][v] += 1;
        self.counters.bytes[d][f][v] += p.len as u64;
    }

    pub fn check(&mut self, p: &Pkt, now: u64, mine: &dyn Fn(&Ip6) -> bool) -> Decision {
        if always(p) || self.options.skip.iter().any(|s| s == p.iface) {
            self.count(p, true);
            return Decision::pass();
        }
        self.purge(now);
        if p.tracked()
            && let Some(k) = self.find(p, now)
        {
            let log = self.advance(&k, p, now);
            self.count(p, true);
            return Decision { verdict: Verdict::Pass, log, created: false };
        }
        if p.error()
            && let Some(inner) = p.inner
            && self.related(&inner, now)
        {
            self.count(p, true);
            return Decision::pass();
        }
        let Some(at) = self.evaluate(p, mine) else {
            self.count(p, true);
            return Decision::pass();
        };
        self.counters.matches += 1;
        let name = self.rule_name(at);
        let c = match at.0 {
            None => &mut self.main[at.1],
            Some(ai) => &mut self.anchors[ai].rules[at.1],
        };
        c.packets += 1;
        c.bytes += p.len as u64;
        let (rule, uid) = (c.rule.clone(), c.uid);
        let note = |what: &str| format!("rule {name}/0(match): {what} {} on {}: {}", if p.dir == Dir::In { "in" } else { "out" }, p.iface, packet_text(p));
        if rule.action == Action::Block {
            self.count(p, false);
            let log = (rule.log > 0).then(|| note("block"));
            return Decision { verdict: Verdict::Block(rule.policy.unwrap_or(self.options.policy)), log, created: false };
        }
        let creatable = rule.keep && p.tracked() && !(p.proto == 6 && p.flags & RST != 0) && !(p.echo() && !p.echo_request());
        if !creatable {
            self.count(p, true);
            return Decision { verdict: Verdict::Pass, log: (rule.log > 0).then(|| note("pass")), created: false };
        }
        if let Some(why) = self.limited(&rule, uid, p, now) {
            self.count(p, false);
            let log = (rule.log > 0).then(|| note(why));
            return Decision { verdict: Verdict::Block(Policy::Drop), log, created: false };
        }
        self.insert(p, now, uid, Some(name.clone()), rule.log == 2, false);
        self.count(p, true);
        Decision { verdict: Verdict::Pass, log: (rule.log > 0).then(|| note("pass")), created: true }
    }

    fn limited(&mut self, rule: &Rule, uid: u32, p: &Pkt, now: u64) -> Option<&'static str> {
        if self.states.len() >= self.options.states as usize {
            self.counters.state_limit += 1;
            return Some("block (state limit)");
        }
        let l = rule.limits;
        if let Some(max) = l.max
            && self.main.iter().chain(self.anchors.iter().flat_map(|a| a.rules.iter())).find(|c| c.uid == uid).is_some_and(|c| c.states >= max)
        {
            self.counters.state_limit += 1;
            return Some("block (max states)");
        }
        if let Some(max) = l.max_src
            && self.states.values().filter(|s| s.uid == uid && s.init.0 == p.src).count() >= max as usize
        {
            self.counters.src_limit += 1;
            return Some("block (max-src-states)");
        }
        if let Some((n, secs)) = l.rate {
            let span = secs as u64 * 1000;
            if self.sources.len() >= SOURCES_MAX && !self.sources.contains_key(&(uid, p.src)) {
                let first = *self.sources.keys().next().unwrap();
                self.sources.remove(&first);
            }
            let q = self.sources.entry((uid, p.src)).or_default();
            while q.front().is_some_and(|t| t + span <= now) {
                q.pop_front();
            }
            if q.len() >= n as usize {
                self.counters.src_limit += 1;
                return Some("block (max-src-conn-rate)");
            }
            q.push_back(now);
        }
        None
    }

    fn insert(&mut self, p: &Pkt, now: u64, uid: u32, rule: Option<String>, log_all: bool, settled: bool) {
        let k = key(p.proto, (p.src, p.sport), (p.dst, p.dport));
        if self.states.contains_key(&k) {
            self.remove(&k);
        }
        let (peer, wait) = match p.proto {
            6 if settled || p.flags & (SYN | ACK) != SYN => ([ESTABLISHED, ESTABLISHED], self.timeout(rules::T_TCP_ESTABLISHED)),
            6 => ([SYN_SENT, CLOSED], self.timeout(rules::T_TCP_FIRST)),
            1 | 58 => ([0, 0], self.timeout(rules::T_ICMP_FIRST)),
            17 => ([SINGLE, 0], self.timeout(rules::T_UDP_FIRST)),
            _ => ([SINGLE, 0], self.timeout(rules::T_OTHER_FIRST)),
        };
        let g = p.dir == Dir::Out && p.proto != 6 && group(&p.dst);
        self.states.insert(
            k,
            State {
                proto: p.proto,
                v6: p.v6,
                dir: p.dir,
                init: (p.src, p.sport),
                resp: (p.dst, p.dport),
                peer,
                created: now,
                expire: now + wait,
                packets: [1, 0],
                bytes: [p.len as u64, 0],
                rule,
                uid,
                log_all,
                group: g,
            },
        );
        if g {
            self.groups.push(k);
        }
        self.counters.inserts += 1;
        if let Some(c) = self.rule_mut(uid) {
            c.states += 1;
        }
    }

    pub fn adopt(&mut self, local: (Ip6, u16), remote: (Ip6, u16), outbound: bool, now: u64) -> bool {
        let k = key(6, local, remote);
        if self.states.contains_key(&k) {
            return false;
        }
        let (src, dst) = if outbound { (local, remote) } else { (remote, local) };
        let p = Pkt { dir: if outbound { Dir::Out } else { Dir::In }, iface: "", v6: rules::v4(&local.0).is_none(), src: src.0, dst: dst.0, proto: 6, sport: src.1, dport: dst.1, flags: ACK, icmp: None, len: 0, inner: None };
        self.insert(&p, now, 0, None, false, true);
        true
    }

    pub fn rules_text(&self, verbose: u8) -> Vec<String> {
        let mut out = Vec::new();
        let stats = |c: &Counted, out: &mut Vec<String>, pad: &str| {
            if verbose > 0 {
                out.push(format!("{pad}  [ Evaluations: {:<8} Packets: {:<8} Bytes: {:<10} States: {:<6} ]", c.evals, c.packets, c.bytes, c.states));
            }
        };
        for (k, c) in self.main.iter().enumerate() {
            let at = if verbose > 1 { format!("@{k} ") } else { String::new() };
            match &c.rule.anchor {
                Some(name) => {
                    out.push(format!("{at}{} {{", rules::rule_text(&c.rule)));
                    stats(c, &mut out, "");
                    if let Some(a) = self.anchor(name) {
                        for (j, r) in a.rules.iter().enumerate() {
                            let at = if verbose > 1 { format!("@{j} ") } else { String::new() };
                            out.push(format!("  {at}{}", rules::rule_text(&r.rule)));
                            stats(r, &mut out, "  ");
                        }
                    }
                    out.push("}".to_string());
                }
                None => {
                    out.push(format!("{at}{}", rules::rule_text(&c.rule)));
                    stats(c, &mut out, "");
                }
            }
        }
        out
    }

    pub fn anchor_text(&self, name: &str, verbose: u8) -> Option<Vec<String>> {
        let a = self.anchor(name)?;
        let mut out = Vec::new();
        for (j, c) in a.rules.iter().enumerate() {
            let at = if verbose > 1 { format!("@{j} ") } else { String::new() };
            out.push(format!("{at}{}", rules::rule_text(&c.rule)));
            if verbose > 0 {
                out.push(format!("  [ Evaluations: {:<8} Packets: {:<8} Bytes: {:<10} States: {:<6} ]", c.evals, c.packets, c.bytes, c.states));
            }
        }
        Some(out)
    }

    pub fn states_text(&self, now: u64, verbose: bool) -> Vec<String> {
        let mut out = Vec::new();
        for s in self.states.values().filter(|s| s.expire > now) {
            let arrow = if s.dir == Dir::Out { format!("{} -> {}", end_text(&s.init), end_text(&s.resp)) } else { format!("{} <- {}", end_text(&s.resp), end_text(&s.init)) };
            let peers = match s.proto {
                6 => format!("{}:{}", TCP_NAMES[s.peer[0] as usize], TCP_NAMES[s.peer[1] as usize]),
                1 | 58 => "0:0".to_string(),
                _ => format!("{}:{}", UDP_NAMES[s.peer[0] as usize], UDP_NAMES[s.peer[1] as usize]),
            };
            out.push(format!("all {} {arrow}       {peers}", rules::proto_name(s.proto)));
            if verbose {
                out.push(format!(
                    "   age {}, expires in {}, {}:{} pkts, {}:{} bytes{}",
                    clock(now.saturating_sub(s.created)),
                    clock(s.expire.saturating_sub(now)),
                    s.packets[0],
                    s.packets[1],
                    s.bytes[0],
                    s.bytes[1],
                    s.rule.as_ref().map_or(String::new(), |r| format!(", rule {r}"))
                ));
            }
        }
        out
    }

    pub fn info_text(&self, now: u64) -> Vec<String> {
        let mut out = Vec::new();
        let up = if self.enabled { now.saturating_sub(self.since) } else { 0 };
        out.push(if self.enabled { format!("Status: Enabled for {} days {}", up / 86_400_000, clock(up % 86_400_000)) } else { "Status: Disabled".to_string() });
        out.push(String::new());
        let c = &self.counters;
        let line = |name: &str, n: u64| format!("  {name:<25}{n:>14}{:>17}", rate(n, up));
        out.push(format!("{:<27}{:>12}{:>17}", "State Table", "Total", "Rate"));
        out.push(format!("  {:<25}{:>14}", "current entries", self.states.len()));
        out.push(line("searches", c.searches));
        out.push(line("inserts", c.inserts));
        out.push(line("removals", c.removals));
        out.push("Counters".to_string());
        out.push(line("match", c.matches));
        out.push(line("short", c.short));
        out.push(line("state-limit", c.state_limit));
        out.push(line("src-limit", c.src_limit));
        out.push(String::new());
        out.push(format!("{:<27}{:>12}{:>17}", "Packets", "IPv4", "IPv6"));
        for (d, name) in [(0, "In"), (1, "Out")] {
            out.push(format!("  {:<25}{:>14}{:>17}", format!("{name} Passed"), c.packets[d][0][0], c.packets[d][1][0]));
            out.push(format!("  {:<25}{:>14}{:>17}", format!("{name} Blocked"), c.packets[d][0][1], c.packets[d][1][1]));
        }
        out.push(format!("{:<27}{:>12}{:>17}", "Bytes", "IPv4", "IPv6"));
        for (d, name) in [(0, "In"), (1, "Out")] {
            out.push(format!("  {:<25}{:>14}{:>17}", format!("{name} Passed"), c.bytes[d][0][0], c.bytes[d][1][0]));
            out.push(format!("  {:<25}{:>14}{:>17}", format!("{name} Blocked"), c.bytes[d][0][1], c.bytes[d][1][1]));
        }
        out
    }

    pub fn timeouts_text(&self) -> Vec<String> {
        rules::TIMEOUTS.iter().zip(self.options.timeouts).map(|((n, _), v)| format!("{n:<20}{v:>8}s")).collect()
    }

    pub fn reset_counters(&mut self) {
        self.counters = Counters::default();
        for c in self.main.iter_mut().chain(self.anchors.iter_mut().flat_map(|a| a.rules.iter_mut())) {
            c.evals = 0;
            c.packets = 0;
            c.bytes = 0;
        }
    }
}
