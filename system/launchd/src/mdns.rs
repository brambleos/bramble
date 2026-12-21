// mdns -- the wire format of multicast DNS, both directions.
//
// Every rule in this file comes from the two RFCs the daemon stands on: 6762, the protocol,
// and 6763, the naming. Nothing is copied from a responder. The file has no sockets,
// threads or clocks in it: the daemon (bin/mdnsd.rs) and the host test of the parser
// (tools/mdns-host) both run this same file, and neither of them may take the other's
// part for granted.

use std::cmp::Ordering;


// --------------------------------------------------------------------------- the types

pub const A: u16 = 1;
pub const PTR: u16 = 12;
pub const TXT: u16 = 16;
pub const AAAA: u16 = 28;
pub const SRV: u16 = 33;
/// The question for everything of a name, the shape the RFC's probes take (RFC 6762 8.1).
pub const ANY: u16 = 255;
/// The record that says a type of the name is not held at all (RFC 6762 6.1, 13; RFC 4034 2).
pub const NSEC: u16 = 47;

pub const IN: u16 = 1;

/// The bit a question sets when it wants the answer back to itself alone, not to the group
/// (RFC 6762 5.4). The same value, in the class of an answer, says the name is unique and
/// the cache should forget whatever it holds of it (6.5, 10).
pub const QU: u16 = 0x8000;

/// The most an mDNS packet may be, on the wire (RFC 6762 2).
pub const MAX_PACKET: usize = 9000;

/// A name is made of labels of at most 63 octets and at most 255 octets altogether (RFC 1035 2.3).
pub const MAX_LABEL: usize = 63;
pub const MAX_NAME: usize = 255;

/// A name that keeps pointing at names instead of getting shorter has a loop in it, and a
/// loop of this many jumps is the one to stop on (RFC 6762 13, 2.2).
pub const MAX_HOPS: u32 = 32;

// Header bits (RFC 1035 4.1.1), the ones the service reads or sets.
const QR: u16 = 0x8000;
const AA: u16 = 0x0400;
const TC: u16 = 0x0200;

/// A response the node itself puts out: the answer bit and the authoritative one, because it
/// answers for its own name. The recursion bit is not one the service uses; the RFC keeps it
/// at zero in every packet (RFC 6762 18.7).
pub const RESPONSE: u16 = QR | AA;
/// The header of a question: a plain query, the recursion bit left at zero (RFC 6762 18.7),
/// and the answer, if it comes, to be trusted.
pub const QUESTION: u16 = 0;
/// The flag of a conventional unicast reply, the one the legacy answer to a query that asked
/// for a unicast answer wears (RFC 6762 6.7): the answer bit and nothing else.
pub const UNICAST_RESPONSE: u16 = QR;

pub fn qu(class: u16) -> bool {
    class & QU != 0
}

pub fn flush(class: u16) -> bool {
    class & QU != 0
}

pub fn inet(class: u16) -> u16 {
    class & 0x7fff
}

// --------------------------------------------------------------------------- the records

#[derive(Clone, Debug, PartialEq)]
pub enum RData {
    A([u8; 4]),
    Aaaa([u8; 16]),
    Ptr(String),
    Srv {
        prio: u16,
        weight: u16,
        port: u16,
        target: String,
    },
    /// The bytes of the DNS-SD string as they came, length byte and all.
    Txt(Vec<u8>),
    /// A type this node does not know, kept whole so it can be told the truth about.
    Other(u16, Vec<u8>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub name: String,
    pub rtype: u16,
    pub class: u16,
    pub ttl: u32,
    pub data: RData,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub name: String,
    pub qtype: u16,
    pub qclass: u16,
}

#[derive(Clone, Debug, Default)]
pub struct Packet {
    /// The one the question carried, kept so the legacy unicast reply that answers it may
    /// repeat it (RFC 6762 6.7); the reserved zero in a packet the service puts out.
    pub id: u16,
    pub flags: u16,
    pub questions: Vec<Question>,
    pub answers: Vec<Record>,
    pub authority: Vec<Record>,
    pub additional: Vec<Record>,
}

impl Packet {
    pub fn is_response(&self) -> bool {
        self.flags & QR != 0
    }

    /// The asking that proposes a value: the head says a response, the body says a question —
    /// every question in it carries the class the RFC marks for the asking, and the value
    /// the asker proposes stands in the authority (RFC 6762 8.1). It is the asking, and it is
    /// answered; it is not the collision (RFC 6762 8.2).
    pub fn is_probe(&self) -> bool {
        self.is_response()
            && !self.questions.is_empty()
            && self.questions.iter().all(|q| qu(q.qclass))
    }

    pub fn is_authoritative(&self) -> bool {
        self.flags & AA != 0
    }

    /// The truncated bit is set only in a response that could not fit (RFC 6762 2).
    pub fn is_truncated(&self) -> bool {
        self.flags & TC != 0
    }

    /// Every record the packet carries, in the order it carries them.
    pub fn all(&self) -> impl Iterator<Item = &Record> {
        self.answers.iter().chain(self.authority.iter()).chain(self.additional.iter())
    }
}

impl Record {
    /// A record is unique when its name means one thing only: the address of one machine,
    /// the reverse lookup that says whose address it is, the service instance and its text.
    /// The type's names are not unique: several machines may offer the same kind of service
    /// (RFC 6762 12, 13; 6763 8).
    pub fn unique(&self) -> bool {
        match self.rtype {
            A | AAAA | SRV | TXT | NSEC => true,
            // A pointer is unique when it is the kind that says one address is one name's.
            PTR => flush(self.class),
            _ => false,
        }
    }
}

// --------------------------------------------------------------------------- reading

/// Read a name at `at`, following the short pointers the format allows, which point backwards
/// only, no more than 32 of them, to a name of at most 255 octets (RFC 1035 4.1.4, RFC 6762 2.2).
/// The answer is the name in lower case and the place just past it.
/// The position it returns is where the structure that holds the name continues: two bytes
/// past the last pointer, or past the final zero, whichever is further. A pointer takes the
/// reader to the stored copy of the rest of the name, but the next field of the holder sits
/// after the pointer, not after the copy (RFC 1035 4.1.4).
fn name(data: &[u8], mut at: usize, hops: &mut u32) -> Result<(String, usize), String> {
    let mut out = String::new();
    let mut octets = 0usize;
    let mut c = at;
    loop {
        let Some(&l) = data.get(at) else {
            return Err(String::from("the name runs out of the packet"));
        };
        if l & 0xc0 == 0xc0 {
            let Some(&b) = data.get(at + 1) else {
                return Err(String::from("a pointer without its second byte"));
            };
            let ptr = (((l & 0x3f) as usize) << 8) | b as usize;
            if ptr > at {
                return Err(String::from("a pointer that runs forward"));
            }
            *hops += 1;
            if *hops > MAX_HOPS {
                return Err(String::from("the pointers never settle"));
            }
            c = at + 2;
            at = ptr;
            continue;
        }
        if l == 0 {
            c = c.max(at + 1);
            return Ok((out.to_ascii_lowercase(), c));
        }
        if l as usize > MAX_LABEL {
            return Err(format!("a label of {l} octets"));
        }
        let end = at + 1 + l as usize;
        let Some(tail) = data.get(at + 1..end) else {
            return Err(String::from("a label beyond the end of the packet"));
        };
        // The dot is the mark between labels, never inside one: a label that carries it is
        // not a name of the wire, and no reader may turn it back into two that look like one.
        if tail.contains(&0x2e) {
            return Err(String::from("a label with a dot in it"));
        }
        octets += 1 + l as usize;
        if octets > MAX_NAME {
            return Err(String::from("a name longer than 255 octets"));
        }
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&String::from_utf8_lossy(tail));
        c = c.max(end);
        at = end;
    }
}

fn record(data: &[u8], at: usize, hops: &mut u32) -> Result<(Record, usize), String> {
    let (rec_name, at) = name(data, at, hops)?;
    if rec_name.is_empty() {
        return Err(String::from("a record for no name"));
    }
    let Some(head) = data.get(at..at + 10) else {
        return Err(String::from("the record runs out of the packet"));
    };
    let rtype = u16::from_be_bytes([head[0], head[1]]);
    let class = u16::from_be_bytes([head[2], head[3]]);
    let ttl = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
    let rdlen = u16::from_be_bytes([head[8], head[9]]) as usize;
    let at = at + 10;
    let Some(body) = data.get(at..at + rdlen) else {
        return Err(String::from("the record's data runs past the end of the packet"));
    };
    let rdata = match rtype {
        A if rdlen == 4 => RData::A(body.try_into().unwrap()),
        AAAA if rdlen == 16 => RData::Aaaa(body.try_into().unwrap()),
        PTR => {
            if rdlen == 0 {
                return Err(String::from("a pointer with no name in it"));
            }
            let (target, at2) = name(data, at, hops)?;
            if target.is_empty() {
                return Err(String::from("a pointer to no name"));
            }
            if at2 > at + rdlen {
                return Err(String::from("a pointer that runs past its data"));
            }
            RData::Ptr(target)
        }
        SRV if rdlen >= 6 => {
            let (target, at2) = name(data, at + 6, hops)?;
            if target.is_empty() {
                return Err(String::from("a service without a target"));
            }
            if at2 > at + rdlen {
                return Err(String::from("a service whose target runs past its data"));
            }
            RData::Srv {
                prio: u16::from_be_bytes([body[0], body[1]]),
                weight: u16::from_be_bytes([body[2], body[3]]),
                port: u16::from_be_bytes([body[4], body[5]]),
                target,
            }
        }
        TXT => RData::Txt(body.to_vec()),
        t => RData::Other(t, body.to_vec()),
    };
    Ok((
        Record {
            name: rec_name,
            rtype,
            class,
            ttl,
            data: rdata,
        },
        at + rdlen,
    ))
}

/// Read a packet. Everything is checked against the end of the buffer: a short one, a
/// pointer that runs forward, a label too long, a count that is not kept, a name of more than
/// 32 jumps, any of it is an error, not a panic (RFC 6762 2, 13).
pub fn parse(data: &[u8]) -> Result<Packet, String> {
    if data.len() < 12 {
        return Err(String::from("short of the twelve header bytes"));
    }
    if data.len() > MAX_PACKET {
        return Err(format!("{} bytes, and the most is {MAX_PACKET}", data.len()));
    }
    let id = u16::from_be_bytes([data[0], data[1]]);
    let flags = u16::from_be_bytes([data[2], data[3]]);
    let count = |o: usize| u16::from_be_bytes([data[o], data[o + 1]]) as usize;
    let (qd, an, ns, ar) = (count(4), count(6), count(8), count(10));
    if qd > 256 || an + ns + ar > 1024 {
        return Err(String::from("a count no packet of this size can keep"));
    }
    let mut at = 12;
    let mut hops = 0u32;
    let mut p = Packet {
        id,
        flags,
        ..Default::default()
    };
    for _ in 0..qd {
        let (name, at2) = name(data, at, &mut hops)?;
        if name.is_empty() {
            return Err(String::from("a question for no name"));
        }
        let Some(t) = data.get(at2..at2 + 4) else {
            return Err(String::from("a question without its type and class"));
        };
        p.questions.push(Question {
            name,
            qtype: u16::from_be_bytes([t[0], t[1]]),
            qclass: u16::from_be_bytes([t[2], t[3]]),
        });
        at = at2 + 4;
    }
    for _ in 0..an + ns + ar {
        let (r, at2) = record(data, at, &mut hops)?;
        if p.answers.len() < an {
            p.answers.push(r);
        } else if p.answers.len() + p.authority.len() < an + ns {
            p.authority.push(r);
        } else {
            p.additional.push(r);
        }
        at = at2;
    }
    if at != data.len() {
        return Err(String::from("bytes left over at the end of the packet"));
    }
    Ok(p)
}

// --------------------------------------------------------------------------- writing

/// Write a name, label by label, the way it is written in the header of the RFC: each label
/// its length and then itself, and a zero at the end. No compression is used in what goes out,
/// which is the form every reader of the format is asked to understand.
pub fn write_name(out: &mut Vec<u8>, name: &str) {
    for label in name.to_ascii_lowercase().split('.') {
        let b = label.as_bytes();
        let b = &b[..b.len().min(MAX_LABEL)];
        out.push(b.len() as u8);
        out.extend_from_slice(b);
    }
    out.push(0);
}

fn write_rdata(out: &mut Vec<u8>, r: &RData) {
    match r {
        RData::A(a) => out.extend_from_slice(a),
        RData::Aaaa(a) => out.extend_from_slice(a),
        RData::Ptr(t) => write_name(out, t),
        RData::Srv {
            prio,
            weight,
            port,
            target,
        } => {
            out.extend_from_slice(&prio.to_be_bytes());
            out.extend_from_slice(&weight.to_be_bytes());
            out.extend_from_slice(&port.to_be_bytes());
            write_name(out, target);
        }
        RData::Txt(t) => out.extend_from_slice(t),
        RData::Other(_, t) => out.extend_from_slice(t),
    }
}

fn write_record(out: &mut Vec<u8>, r: &Record) {
    write_name(out, &r.name);
    out.extend_from_slice(&r.rtype.to_be_bytes());
    out.extend_from_slice(&r.class.to_be_bytes());
    out.extend_from_slice(&r.ttl.to_be_bytes());
    let at = out.len();
    out.extend_from_slice(&0u16.to_be_bytes());
    let body = at + 2;
    write_rdata(out, &r.data);
    let len = (out.len() - body) as u16;
    out[at] = (len >> 8) as u8;
    out[at + 1] = (len & 0xff) as u8;
}

pub fn write_question(out: &mut Vec<u8>, q: &Question) {
    write_name(out, &q.name);
    out.extend_from_slice(&q.qtype.to_be_bytes());
    out.extend_from_slice(&q.qclass.to_be_bytes());
}

pub fn write_packet(out: &mut Vec<u8>, id: u16, flags: u16,
    q: &[Question],
    a: &[Record],
    n: &[Record],
    x: &[Record],
) {
    out.clear();
    // The id is the one the query carried, repeated in the legacy unicast reply that answers
    // it (RFC 6762 6.7); it is the reserved zero in everything the service itself puts out.
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(&(q.len() as u16).to_be_bytes());
    out.extend_from_slice(&(a.len() as u16).to_be_bytes());
    out.extend_from_slice(&(n.len() as u16).to_be_bytes());
    out.extend_from_slice(&(x.len() as u16).to_be_bytes());
    for q in q {
        write_question(out, q);
    }
    for r in a.iter().chain(n).chain(x) {
        write_record(out, r);
    }
}

/// A probe: the names the node is about to claim, asked in the question section, and the
/// rdata it proposes to use, in the authority section, which is where a simultaneous probe is
/// compared against when two nodes reach the same name at once (RFC 6762 8.1, 8.2). The
/// proposed records wear the time to live the claim will carry; a reader of a probe settles
/// the tie on their values, not on the section they sit in (RFC 6762 8.2).
pub fn probe(q: &[Question], authority: &[Record]) -> Vec<u8> {
    let proposed: Vec<Record> = authority
        .iter()
        .map(|r| Record { ttl: r.ttl, class: r.class & !QU, ..r.clone() })
        .collect();
    let mut out = Vec::new();
    write_packet(&mut out, 0, QUESTION, q, &[], &proposed, &[]);
    out
}

/// An announcement, a reassertion or a goodbye: the records in the answer section, the
/// cache-flush bit on the ones that are unique, and a zero time to live for the goodbye
/// (RFC 6762 9, 10.1).
pub fn announce(r: &[Record], goodbye: bool) -> Vec<u8> {
    let fixed: Vec<Record> = r
        .iter()
        .map(|r| Record {
            ttl: goodbye.then(|| 0).unwrap_or(r.ttl),
            // The flush bit is the high one of the class, on a record that is unique; the
            // goodbye strips it again, because a withdrawal asks for nothing to be kept.
            class: if goodbye { r.class & !QU } else if r.unique() { r.class | QU } else { r.class },
            ..r.clone()
        })
        .collect();
    let mut out = Vec::new();
    write_packet(&mut out, 0, RESPONSE, &[], &fixed, &[], &[]);
    out
}

/// The answer to a question: the record it is asked for, and the records a reader of it
/// wants beside it, in the additional section (RFC 6762 7). A record the responder is
/// authoritative for carries the cache-flush bit, so an old copy of it drops out of the
/// reader's cache when it is told again (RFC 6762 10.2).
/// The answer to a question. There are two of it, the two the RFC keeps: the multicast one,
/// told to the group with no question in it and the cache-flush bit on the unique records,
/// the reader's cache taking the old copy out (RFC 6762 6, 7, 10.2); and the conventional
/// unicast one, the legacy reply to a query that asked for a unicast answer, which repeats the
/// id and the question, wears no authority flag, no cache-flush bit, and a time to live of at
/// most ten seconds (RFC 6762 6.7).
pub fn reply(id: u16, q: Option<&Question>, a: &[Record], n: &[Record], x: &[Record], unicast: bool) -> Vec<u8> {
    let fix = |r: &Record| {
        Record {
            name: r.name.clone(),
            rtype: r.rtype,
            class: if unicast { r.class & !QU } else if r.unique() { r.class | QU } else { r.class },
            ttl: if unicast { r.ttl.min(10) } else { r.ttl },
            data: r.data.clone(),
        }
    };
    let a = a.iter().map(fix).collect::<Vec<_>>();
    let x = x.iter().map(fix).collect::<Vec<_>>();
    let qs: Vec<Question> = if unicast && q.is_some() { vec![q.unwrap().clone()] } else { Vec::new() };
    let flags = if unicast { UNICAST_RESPONSE } else { RESPONSE };
    let mut out = Vec::new();
    write_packet(&mut out, id, flags, &qs, &a, n, &x);
    out
}

// --------------------------------------------------------------------------- the names

/// The name of the host, in the form it is looked up by: `bramble.local`.
pub fn host_name(label: &str) -> String {
    format!("{label}.local")
}

/// The answer to a question for a type we do not have under a name that is ours alone: which
/// types there are (RFC 6762 6.1). The next name is the name itself, and after it comes, for each
/// block of 256 types, its number, the length of its bitmap and the bitmap (RFC 4034 4.1.2).
/// `None` when `held` has nothing unique under the name: others may have what we do not.
pub fn nsec(name: &str, held: &[Record]) -> Option<Record> {
    let ours = || held.iter().filter(|r| r.unique() && r.name.eq_ignore_ascii_case(name));
    let ttl = ours().map(|r| r.ttl).min()?;
    let mut r = Vec::new();
    write_name(&mut r, name);
    let mut types: Vec<u16> = ours().map(|r| r.rtype).collect();
    types.sort_unstable();
    types.dedup();
    for block in types.chunk_by(|a, b| a >> 8 == b >> 8) {
        let mut bits = vec![0u8; (block[block.len() - 1] & 0xFF) as usize / 8 + 1];
        for t in block {
            bits[(t & 0xFF) as usize / 8] |= 0x80 >> (t & 7);
        }
        r.extend([(block[0] >> 8) as u8, bits.len() as u8]);
        r.extend(bits);
    }
    Some(Record { name: name.to_ascii_lowercase(), rtype: NSEC, class: IN | QU, ttl, data: RData::Other(NSEC, r) })
}

/// `2.2.0.192.in-addr.arpa`, the address in reverse, one octet to a label (RFC 1035 2.3.1).
pub fn reverse4(a: [u8; 4]) -> String {
    format!("{}.{}.{}.{}.in-addr.arpa", a[3], a[2], a[1], a[0])
}

/// `0.1.8.e.f.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.ip6.arpa`:
/// the address nibble by nibble, most significant first, one nibble to a label (RFC 3596 2b).
pub fn reverse6(a: [u8; 16]) -> String {
    const HEX: &str = "0123456789abcdef";
    let mut out = Vec::with_capacity(34);
    for o in a.iter().rev() {
        let i = (o & 0x0f) as usize;
        out.push(HEX[i..i + 1].into());
        let j = ((o >> 4) & 0x0f) as usize;
        out.push(HEX[j..j + 1].into());
    }
    out.push(String::from("ip6"));
    out.push(String::from("arpa"));
    out.join(".")
}

/// The one record of 6763 9: the list of every kind of service this node offers.
pub const SERVICES: &str = "_services._dns-sd._udp.local";

// --------------------------------------------------------------------------- the record set

#[derive(Clone, Debug)]
pub struct Host {
    /// The name the node claims, without the `.local`: `bramble`, or `bramble-2` once a
    /// conflict has taken the first.
    pub label: String,
    pub v4: Vec<[u8; 4]>,
    pub v6: Vec<[u8; 16]>,
}

#[derive(Clone, Debug)]
pub struct Service {
    /// The kind of the service, as it is looked up: `_rfb._tcp`.
    pub kind: &'static str,
    pub port: u16,
    /// The bytes of the DNS-SD string, length byte and all, as 6763 6 has it.
    pub txt: &'static [u8],
}

impl Host {
    /// Every record this node claims for its own name: each of its addresses, and the
    /// reverse lookup of each, with the cache-flush bit, because no two nodes may hold the
    /// same name (RFC 6762 9, 12, 13).
    pub fn records(&self) -> Vec<Record> {
        let name = host_name(&self.label);
        let mut out = Vec::new();
        for a in &self.v4 {
            out.push(Record {
                name: name.clone(),
                rtype: A,
                class: IN | QU,
                ttl: 4500,
                data: RData::A(*a),
            });
            out.push(Record {
                name: reverse4(*a),
                rtype: PTR,
                class: IN | QU,
                ttl: 4500,
                data: RData::Ptr(name.clone()),
            });
        }
        for a in &self.v6 {
            out.push(Record {
                name: name.clone(),
                rtype: AAAA,
                class: IN | QU,
                ttl: 4500,
                data: RData::Aaaa(*a),
            });
            out.push(Record {
                name: reverse6(*a),
                rtype: PTR,
                class: IN | QU,
                ttl: 4500,
                data: RData::Ptr(name.clone()),
            });
        }
        out
    }
}

impl Service {
    /// The instance the node offers of this kind: the name the instance goes by, the record
    /// that says where it is, the text it carries, and the two pointers that let a browser
    /// find it (RFC 6763 7, 8, 9).
    pub fn records(&self, host: &Host) -> Vec<Record> {
        let hname = host_name(&host.label);
        let iname = format!("{}.{}.local", host.label, self.kind);
        let kind = format!("{}.local", self.kind);
        vec![
            Record {
                name: SERVICES.to_string(),
                rtype: PTR,
                class: IN,
                ttl: 4500,
                data: RData::Ptr(kind.clone()),
            },
            Record {
                name: kind,
                rtype: PTR,
                class: IN,
                ttl: 4500,
                data: RData::Ptr(iname.clone()),
            },
            Record {
                name: iname.clone(),
                rtype: SRV,
                class: IN | QU,
                ttl: 4500,
                data: RData::Srv {
                    prio: 0,
                    weight: 0,
                    port: self.port,
                    target: hname,
                },
            },
            Record {
                name: iname,
                rtype: TXT,
                class: IN | QU,
                ttl: 4500,
                data: RData::Txt(self.txt.to_vec()),
            },
        ]
    }
}

/// Every record the node claims, for the record set it announces and takes back.
pub fn all_records(host: &Host, services: &[Service]) -> Vec<Record> {
    let mut out = host.records();
    for s in services {
        out.extend(s.records(host));
    }
    out
}

/// The names the node must ask about before it claims them: one question for each name that
/// is unique to it, typed ANY, so the one question reaches every type of the name and the
/// node verifies exclusive ownership of all of it at once (RFC 6762 8.1). The unicast bit is
/// the one a probe wears, so a querier that hears it answers straight back (RFC 6762 5.4).
pub fn probe_questions(host: &Host, services: &[Service]) -> Vec<Question> {
    let mut out = Vec::new();
    let name = host_name(&host.label);
    if !host.v4.is_empty() || !host.v6.is_empty() {
        out.push(Question { name: name.clone(), qtype: ANY, qclass: IN | QU });
    }
    // The reverse lookups are unique to one address as well, and are asked for the same way
    // (RFC 6762 8.1).
    for a in &host.v4 {
        out.push(Question { name: reverse4(*a), qtype: ANY, qclass: IN | QU });
    }
    for a in &host.v6 {
        out.push(Question { name: reverse6(*a), qtype: ANY, qclass: IN | QU });
    }
    for s in services {
        let iname = format!("{}.{}.local", host.label, s.kind);
        out.push(Question { name: iname, qtype: ANY, qclass: IN | QU });
    }
    out
}

// --------------------------------------------------------------------------- the conflicts

/// The order two claims of the same service are compared in: the lower priority wins, then
/// the higher weight, then the lower port (RFC 6763 7.4).
pub fn srv_wins(mine: &RData, theirs: &RData) -> bool {
    match (mine, theirs) {
        (
            RData::Srv { prio: a, weight: wa, port: pa, .. },
            RData::Srv { prio: b, weight: wb, port: pb, .. },
        ) => match a.cmp(b) {
            Ordering::Less => true,
            Ordering::Greater => false,
            Ordering::Equal => match wa.cmp(wb) {
                Ordering::Greater => true,
                Ordering::Less => false,
                Ordering::Equal => *pa < *pb,
            },
        },
        _ => false,
    }
}

/// The text of two claims of the same instance, compared byte for byte: the lower wins
/// (RFC 6763 7.4).
pub fn txt_wins(mine: &[u8], theirs: &[u8]) -> bool {
    mine < theirs
}

/// The rdata as the bytes a tie compares them (RFC 6762 8.2): the address as it is, the
/// name spelled out, the service as its numbers and its target, the text as it is.
pub fn rdata_bytes(d: &RData) -> Vec<u8> {
    match d {
        RData::A(a) => a.to_vec(),
        RData::Aaaa(a) => a.to_vec(),
        RData::Ptr(t) => t.as_bytes().to_vec(),
        RData::Srv { prio, weight, port, target, .. } => {
            let mut v = Vec::with_capacity(8 + target.len());
            v.extend_from_slice(&prio.to_be_bytes());
            v.extend_from_slice(&weight.to_be_bytes());
            v.extend_from_slice(&port.to_be_bytes());
            v.extend_from_slice(target.as_bytes());
            v
        }
        RData::Txt(t) => t.clone(),
        RData::Other(_, d) => d.clone(),
    }
}

/// Whether the first of two rdata is the later of the two, the one that holds the name when
/// two probes meet at the same record (RFC 6762 8.2). Identical data is never later, which is
/// how a copy of a record is never a conflict (RFC 6762 6.6, 9).
pub fn rdata_later(a: &RData, b: &RData) -> bool {
    bytes_later(&rdata_bytes(a), &rdata_bytes(b))
}

/// The same tie comparison in raw form: a byte string that comes after another, the way the
/// tie of the RFC reads the values of the two (RFC 6762 8.2). The daemon's table of what the
/// link has said keeps the bytes, and the decision is made on them.
pub fn bytes_later(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return false;
    }
    let mut i = 0;
    while i < a.len() && i < b.len() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
        i += 1;
    }
    a.len() > b.len()
}

/// The value of a record as a string, for the table of what the link has said.
pub fn value_of(r: &Record) -> String {
    match &r.data {
        RData::A(a) => format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3]),
        RData::Aaaa(a) => a.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        RData::Ptr(t) => t.clone(),
        RData::Srv { prio, weight, port, target, .. } => format!("{prio} {weight} {port} {target}"),
        RData::Txt(t) => t.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        RData::Other(_, d) => d.iter().map(|b| format!("{b:02x}")).collect::<String>(),
    }
}

/// What a record of another node does to one this node claims. Nothing is a conflict but a
/// different value for a name that is unique to one owner (RFC 6762 13, 6763 7.4).
pub fn conflicts<'a>(mine: &'a [Record], theirs: &'a [Record]) -> Vec<(&'a Record, &'a Record)> {
    let mut out = Vec::new();
    for t in theirs {
        if inet(t.class) != IN || t.ttl == 0 {
            continue;
        }
        for m in mine {
            if !m.unique() || m.name != t.name || m.rtype != t.rtype {
                continue;
            }
            if m.data == t.data {
                continue;
            }
            out.push((m, t));
        }
    }
    out
}

// --------------------------------------------------------------------------- the tests

#[cfg(test)]
mod t {
    use super::*;

    #[test]
    fn dbg_parse_plain_query() {
        // The exact thirty-one bytes a browser puts on the link: a question, nothing else.
        let q = [
            0, 0, 0x00, 0x80, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 7, b'b', b'r', b'a', b'm', b'b',
            b'l', b'e', 5, b'l', b'o', b'c', b'a', b'l', 0, 0, 1, 0, 1,
        ];
        match parse(&q) {
            Ok(p) => println!("multicast query: ok, {} questions, first {:?}", p.questions.len(), p.questions.first()),
            Err(e) => println!("multicast query: ERR {e}"),
        }
        let q = [
            0, 0, 0x00, 0x80, 0x00, 0x01, 0, 0, 0, 0, 0, 0, 7, b'b', b'r', b'a', b'm', b'b',
            b'l', b'e', 5, b'l', b'o', b'c', b'a', b'l', 0, 0, 1, 0x80, 0x01,
        ];
        match parse(&q) {
            Ok(p) => println!("unicast query: ok, {} questions, first {:?}", p.questions.len(), p.questions.first()),
            Err(e) => println!("unicast query: ERR {e}"),
        }
    }

    fn name_of<'a>(p: &'a Packet, n: &str, ty: u16) -> Option<&'a Record> {
        p.all().find(|r| r.name == n && r.rtype == ty)
    }

    #[test]
    fn the_probe_reads_back_with_its_proposal() {
        let q = vec![
            Question { name: "bramble.local".into(), qtype: ANY, qclass: IN | QU },
            Question { name: "a._ssh._tcp.local".into(), qtype: ANY, qclass: IN | QU },
        ];
        let a = Record {
            name: "bramble.local".into(),
            rtype: A,
            class: IN | QU,
            ttl: 4500,
            data: RData::A([192, 0, 2, 2]),
        };
        let p = parse(&probe(&q, std::slice::from_ref(&a))).unwrap();
        assert!(!p.is_response());
        assert_eq!(p.questions.len(), 2);
        assert_eq!(p.questions[0].name, "bramble.local");
        assert_eq!(p.questions[0].qtype, ANY);
        assert!(qu(p.questions[0].qclass));
        // The proposal rides in the authority section, with the time to live it would wear,
        // so a reader keeps it in the table of what the link has said (RFC 6762 8.2, 18).
        assert_eq!(p.authority.len(), 1);
        assert_eq!(p.authority[0].name, "bramble.local");
        assert_eq!(p.authority[0].ttl, a.ttl);
        assert!(!qu(p.authority[0].class));
    }

    #[test]
    fn the_later_rdata_holds_the_name() {
        let hi = RData::A([192, 0, 2, 9]);
        let lo = RData::A([192, 0, 2, 2]);
        assert!(rdata_later(&hi, &lo));
        assert!(!rdata_later(&lo, &hi));
        assert!(!rdata_later(&hi, &hi));
        let a = RData::Srv { prio: 0, weight: 0, port: 5901, target: String::from("a.local") };
        let b = RData::Srv { prio: 0, weight: 0, port: 5900, target: String::from("b.local") };
        assert!(rdata_later(&a, &b));
        assert!(!rdata_later(&b, &a));
        let short = RData::A([10, 0, 0, 1]);
        let long_ = RData::Aaaa([10, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        // The shorter, when it is a prefix of the longer, is the earlier.
        assert!(!rdata_later(&short, &long_));
    }

    #[test]
    fn the_reply_flushes_its_unique_records() {
        let a = Record {
            name: "bramble.local".into(),
            rtype: A,
            class: IN,
            ttl: 4500,
            data: RData::A([192, 0, 2, 2]),
        };
        let p = parse(&reply(0, None, std::slice::from_ref(&a), &[], &[], false)).unwrap();
        assert!(p.answers[0].unique());
    }

    #[test]
    fn the_announcement_reads_back() {
        let h = Host {
            label: "bramble".into(),
            v4: vec![[192, 0, 2, 2]],
            v6: vec![[0xfe, 80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]],
        };
        let s = vec![Service {
            kind: "_rfb._tcp",
            port: 5900,
            txt: b"\0",
        }];
        let recs = all_records(&h, &s);
        let p = parse(&announce(&recs, false)).unwrap();
        assert!(p.is_response() && p.is_authoritative());
        assert_eq!(p.answers.len(), recs.len());
        let a = name_of(&p, "bramble.local", A).unwrap();
        assert_eq!(a.data, RData::A([192, 0, 2, 2]));
        assert!(flush(a.class));
        let r = name_of(&p, "2.2.0.192.in-addr.arpa", PTR).unwrap();
        assert_eq!(r.data, RData::Ptr("bramble.local".into()));
        let srv = name_of(&p, "bramble._rfb._tcp.local", SRV).unwrap();
        assert_eq!(
            srv.data,
            RData::Srv {
                prio: 0,
                weight: 0,
                port: 5900,
                target: "bramble.local".into()
            }
        );
        assert!(name_of(&p, SERVICES, PTR).is_some());
        assert!(name_of(&p, "_rfb._tcp.local", PTR).is_some());
    }

    #[test]
    fn the_goodbye_has_no_time_and_no_flush() {
        let h = Host {
            label: "bramble".into(),
            v4: vec![[10, 0, 0, 9]],
            v6: vec![],
        };
        let p = parse(&announce(&all_records(&h, &[]), true)).unwrap();
        for r in p.all() {
            assert_eq!(r.ttl, 0);
            assert!(!flush(r.class));
        }
    }

    #[test]
    fn a_pointer_forward_is_refused() {
        // A name whose label is the byte 0xc0, the mark of a pointer, pointing at 0x0001,
        // which is behind the start of the name.
        let mut p = vec![
            0, 0, 0, 0x80, // id, flags
            0, 1, // one question
            0, 0, 0, 0,
        ];
        p.push(0xc0); // the label is a pointer
        p.push(1);
        p.push(0x00);
        p.extend_from_slice(&[1, 0, 1, 0]);
        assert!(parse(&p).is_err());
    }

    #[test]
    fn a_pointer_loop_is_refused() {
        // Two pointers that point at each other.
        let mut p = vec![
            0, 0, 0, 0x80,
            0, 1,
            0, 0, 0, 0,
        ];
        p.push(0xc0);
        p.push(0x0c); // point at the header, where the name begins
        p.push(0);
        p.extend_from_slice(&[1, 0, 1, 0]);
        // Point at the next byte, which points back.
        let mut q = p.clone();
        q.push(0xc0);
        q.push(0x0d);
        q.push(0xc0);
        q.push(0x0e);
        q.push(0);
        q.extend_from_slice(&[1, 0, 1, 0]);
        for pkt in [p, q] {
            assert!(parse(&pkt).is_err(), "the loop was not seen");
        }
    }

    #[test]
    fn a_label_too_long_is_refused() {
        let mut p = vec![
            0, 0, 0, 0x80,
            0, 1,
            0, 0, 0, 0,
        ];
        p.push(64);
        p.extend(std::iter::repeat(b'a').take(64));
        p.push(0);
        p.extend_from_slice(&[1, 0, 1, 0]);
        assert!(parse(&p).is_err());
    }

    #[test]
    fn a_compressed_name_reads_whole() {
        // The second question's name is a pointer at the first question's, the way a packet
        // stores one name once and points at it (RFC 1035 4.1.4, RFC 6762 10: only backward).
        let mut w = vec![0u8; 12];
        w[4..6].copy_from_slice(&[0, 2]);
        write_name(&mut w, "bramble.local");
        w.extend_from_slice(&[0, 1, 0, 1]);
        w.extend_from_slice(&[0xC0, 0x0C]);
        w.extend_from_slice(&[0, 12, 0, 1]);
        let p = parse(&w).unwrap();
        assert_eq!(p.questions[0].name, "bramble.local");
        assert_eq!(p.questions[1].name, "bramble.local");
        assert_eq!(p.questions[1].qtype, 12);
    }

    #[test]
    fn the_srv_order_is_the_rfc_s() {
        let lo = RData::Srv { prio: 1, weight: 0, port: 22, target: String::new() };
        let hi = RData::Srv { prio: 2, weight: 9, port: 22, target: String::new() };
        assert!(srv_wins(&lo, &hi));
        assert!(!srv_wins(&hi, &lo));
        let w1 = RData::Srv { prio: 1, weight: 5, port: 99, target: String::new() };
        let w2 = RData::Srv { prio: 1, weight: 4, port: 22, target: String::new() };
        assert!(srv_wins(&w1, &w2));
        let p1 = RData::Srv { prio: 1, weight: 1, port: 21, target: String::new() };
        let p2 = RData::Srv { prio: 1, weight: 1, port: 22, target: String::new() };
        assert!(srv_wins(&p1, &p2));
    }

    #[test]
    fn a_conflict_is_a_different_value_for_a_unique_name() {
        let mine = vec![
            Record {
                name: "bramble.local".into(),
                rtype: A,
                class: IN | QU,
                ttl: 4500,
                data: RData::A([192, 0, 2, 2]),
            },
            Record {
                name: "bramble._ssh._tcp.local".into(),
                rtype: SRV,
                class: IN | QU,
                ttl: 4500,
                data: RData::Srv {
                    prio: 0,
                    weight: 0,
                    port: 22,
                    target: "bramble.local".into(),
                },
            },
        ];
        let theirs = vec![
            Record {
                name: "bramble.local".into(),
                rtype: A,
                class: IN,
                ttl: 4500,
                data: RData::A([10, 1, 1, 1]),
            },
            // The same value for the same name is a sharing, not a conflict.
            Record {
                name: "bramble.local".into(),
                rtype: A,
                class: IN,
                ttl: 4500,
                data: RData::A([192, 0, 2, 2]),
            },
            // A different value for a name that is not unique to one owner is no conflict
            // at all.
            Record {
                name: "_ssh._tcp.local".into(),
                rtype: PTR,
                class: IN,
                ttl: 4500,
                data: RData::Ptr("other._ssh._tcp.local".into()),
            },
        ];
        let c = conflicts(&mine, &theirs);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0.rtype, A);
    }

    #[test]
    fn the_reverse_names_are_the_rfc_s() {
        assert_eq!(reverse4([192, 0, 2, 2]), "2.2.0.192.in-addr.arpa");
        assert_eq!(
            reverse6([0xfe, 80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
            "1.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.5.e.f.ip6.arpa"
        );
    }
}
