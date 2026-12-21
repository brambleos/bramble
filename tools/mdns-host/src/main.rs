// mdns-host — the robustness proof for the wire format of the multicast name service.
//
// The parser (system/launchd/src/mdns.rs) runs here on the host the same file it runs inside
// the machine, and this program tries to break it without killing it: a flood of random
// bytes, every valid packet with one byte at a time broken, and the specific shapes the
// RFCs say must not run past the end, or forward through a pointer, or around a loop.
// The proof is that every shape either parses into something the writer puts back on the
// wire byte for byte, or is refused with a word and the program keeps on (RFC 6762 2, 13).
// The file runs here only to break it; the bits the daemon alone uses are allowed to sit out.
#![allow(dead_code)]

#[path = "../../../system/launchd/src/mdns.rs"]
mod mdns;

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

static CHECKS: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicI64 = AtomicI64::new(0);

fn check(ok: bool, what: &str) {
    CHECKS.fetch_add(1, Ordering::Relaxed);
    if !ok {
        FAILED.fetch_add(1, Ordering::Relaxed);
        eprintln!("FAIL {what}");
    }
}

/// A name on the wire is a run of labels, each with its length in front, the dot in the
/// spelled-out form being the mark between labels, never one of the letters of a label.
fn wname(s: &mut Vec<u8>, name: &str) {
    for label in name.split('.') {
        let b = label.as_bytes();
        s.push(b.len() as u8);
        s.extend_from_slice(b);
    }
    s.push(0);
}

/// The randomness of the run, one number at a time, in the order the tests want them.
struct Xor {
    s: u64,
}

impl Xor {
    fn new(seed: u64) -> Self {
        Self { s: if seed == 0 { 0x9e37_79b9_7f4a_7c15 } else { seed } }
    }
    fn next(&mut self) -> u64 {
        let mut x = self.s;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.s = x;
        x
    }
    fn in_range(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let chunk = (self.next() & 0xff_ff_ff_ff).to_le_bytes();
            out.extend_from_slice(&chunk[..chunk.len().min(n - out.len())]);
        }
        out
    }
}

/// What a packet that was read must do to be believed again: the writer puts it back on
/// the wire, the reader reads it back, and every field is the one it was.
fn roundtrip(p: &mdns::Packet) -> bool {
    let mut s = Vec::new();
    mdns::write_packet(&mut s, p.id, p.flags, &p.questions, &p.answers, &p.authority, &p.additional);
    match mdns::parse(&s) {
        Ok(q) => {
            q.id == p.id
                && q.flags == p.flags
                && q.questions == p.questions
                && q.answers == p.answers
                && q.authority == p.authority
                && q.additional == p.additional
        }
        Err(_) => false,
    }
}

/// Parse a shape and hold it to the proof: it is refused, or it reads back whole.
fn shape(data: &[u8], must: Result<(), &str>) {
    let got = mdns::parse(data);
    match (must, got) {
        (Err(why), Err(msg)) => check(true, &format!("refused as expected: {msg} ({why})")),
        (Err(why), Ok(_)) => check(false, &format!("was taken in but should have been refused ({why})")),
        (Ok(()), Err(msg)) => check(false, &format!("was refused but should have been taken in (len={}): {msg}", data.len())),
        (Ok(()), Ok(p)) => check(roundtrip(&p), "it reads back whole, and the writer agrees"),
    }
}

fn rec(name: &str, rtype: u16, class: u16, ttl: u32, data: mdns::RData) -> mdns::Record {
    mdns::Record { name: name.into(), rtype, class, ttl, data }
}

fn host() -> mdns::Host {
    mdns::Host { label: String::from("bramble"), v4: vec![[192, 0, 2, 2]], v6: Vec::new() }
}

fn services() -> Vec<mdns::Service> {
    vec![
        mdns::Service { kind: "_rfb._tcp", port: 5900, txt: b"\0" },
        mdns::Service { kind: "_ssh._tcp", port: 22, txt: b"\x0eCompressor=none" },
    ]
}

fn all() -> Vec<mdns::Record> {
    mdns::all_records(&host(), &services())
}

fn probe_bytes() -> Vec<u8> {
    let q = mdns::probe_questions(&host(), &services());
    mdns::probe(&q, &all())
}

fn announce_bytes() -> Vec<u8> {
    mdns::announce(&all(), false)
}

/// The answer to a question for the name, with the service a reader of it wants beside it.
fn reply_bytes() -> Vec<u8> {
    let recs = all();
    let a: Vec<mdns::Record> = recs
        .iter()
        .filter(|r| r.name == "bramble.local" && r.rtype == mdns::A)
        .cloned()
        .collect();
    let x: Vec<mdns::Record> = recs
        .iter()
        .filter(|r| r.name == "bramble._ssh._tcp.local" && (r.rtype == mdns::SRV || r.rtype == mdns::TXT))
        .cloned()
        .collect();
    mdns::reply(0, None, &a, &[], &x, false)
}

/// A question that carries the answer it already knows, the shape a reader that has seen the
/// name before asks in (RFC 6762 7.1).
fn known_answer_bytes() -> Vec<u8> {
    let a = all()
        .iter()
        .find(|r| r.name == "bramble.local" && r.rtype == mdns::A)
        .unwrap()
        .clone();
    let q = vec![mdns::Question { name: "bramble.local".into(), qtype: mdns::A, qclass: mdns::IN }];
    let mut s = Vec::new();
    mdns::write_packet(&mut s, 0, mdns::QUESTION, &q, std::slice::from_ref(&a), &[], &[]);
    s
}

/// The compressed shape the format allows (RFC 1035 4.1.4): the name spelled out once, the
/// second occurrence two bytes, pointing back at the first.
fn compressed_bytes() -> Vec<u8> {
    let mut s = Vec::new();
    s.extend([0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0]); // two records, no questions
    wname(&mut s, "bramble.local"); // the first name, at offset twelve
    s.extend([0, 1, 0x81, 0, 0, 0, 0x11, 0x94, 0, 4]);
    s.extend([192, 0, 2, 2]);
    s.extend([0xC0, 0x0C]); // the second name, a jump back to the first
    s.extend([0, 1, 0x81, 0, 0, 0, 0x11, 0x94, 0, 4]);
    s.extend([192, 0, 2, 3]);
    s
}

/// The one-byte-at-a-time break of every valid shape.
fn mutate(r: &mut Xor, name: &str, pkt: &[u8]) {
    for i in 0..pkt.len() {
        for &b in &[0u8, 0xFF, 0xC0, 0x00, (r.next() & 0xff) as u8] {
            if b == pkt[i] {
                continue;
            }
            let mut x = pkt.to_vec();
            x[i] = b;
            let got = mdns::parse(&x);
            match got {
                Ok(p) => {
                    CHECKS.fetch_add(1, Ordering::Relaxed);
                    if !roundtrip(&p) {
                        FAILED.fetch_add(1, Ordering::Relaxed);
                        eprintln!("FAIL {name} byte {i} -> {b:#04x}: it read but does not read back");
                    }
                }
                Err(_) => {
                    CHECKS.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
}

/// A question whose name is the single zero: the root, which no question of the wire asks.
fn root_question() -> Vec<u8> {
    let mut s = vec![0u8; 12];
    s[3] = 0x80;
    s[4] = 1;
    s.push(0);
    s.extend([0, 0, 0, 1]);
    s
}

/// A record for the root name, the same shape on the record side.
fn root_record() -> Vec<u8> {
    let mut s = vec![0u8; 12];
    s[2] = 0x84;
    s[3] = 0x80;
    s[8] = 1;
    s.push(0);
    s.extend([0, 1, 0x81, 0, 0, 0, 0x11, 0x94, 0, 4]);
    s.extend([1, 2, 3, 4]);
    s
}

/// An A whose data is six bytes instead of four: not the shape, kept as it is, so a reader
/// of the truth can say what it saw.
fn fat_a() -> Vec<u8> {
    let mut s = vec![0u8; 12];
    s[2] = 0x84;
    s[3] = 0x80;
    s[9] = 1;
    wname(&mut s, "bramble.local");
    s.extend([0, 1, 0x81, 0, 0, 0, 0x11, 0x94, 0, 6]);
    s.extend([1, 2, 3, 4, 5, 6]);
    s
}

/// A PTR whose name is longer than its own data allows, running into the next record.
fn past_ptr() -> Vec<u8> {
    let n1 = "a.local";
    let n2 = "b.local";
    let mut s = vec![0u8; 12];
    s[2] = 0x84;
    s[3] = 0x80;
    s[8] = 2;
    s.push(n1.len() as u8);
    s.extend(n1.as_bytes());
    s.push(0);
    s.extend([0, 12, 0x81, 0, 0, 0, 0x11, 0x94, 0, 3]); // three, but the name is nine
    s.push(n2.len() as u8);
    s.extend(n2.as_bytes());
    s.push(0);
    s.extend([0, 1, 0x81, 0, 0, 0, 0x11, 0x94, 0, 4]);
    s.extend([1, 2, 3, 4]);
    s
}

/// A PTR with no data at all, and one whose data is the single zero that means no name.
fn bare_ptr() -> Vec<u8> {
    let n = "x.local";
    let mut s = vec![0u8; 12];
    s[2] = 0x84;
    s[3] = 0x80;
    s[8] = 1;
    s.push(n.len() as u8);
    s.extend(n.as_bytes());
    s.push(0);
    s.extend([0, 12, 0x81, 0, 0, 0, 0x11, 0x94, 0, 0]);
    s
}

/// A PTR with one byte of data: the zero, a pointer to no name.
fn nil_ptr() -> Vec<u8> {
    let n = "x.local";
    let mut s = vec![0u8; 12];
    s[2] = 0x84;
    s[3] = 0x80;
    s[8] = 1;
    s.push(n.len() as u8);
    s.extend(n.as_bytes());
    s.push(0);
    s.extend([0, 12, 0x81, 0, 0, 0, 0x11, 0x94, 0, 1]);
    s.push(0);
    s
}

/// An SRV whose target is a pointer that runs forward, which is not a pointer.
fn fwd_srv() -> Vec<u8> {
    let n = "i._ssh._tcp.local";
    let mut s = vec![0u8; 12];
    s[2] = 0x84;
    s[3] = 0x80;
    s[8] = 1;
    s.push(n.len() as u8);
    s.extend(n.as_bytes());
    s.push(0);
    s.extend([0, 33, 0x81, 0, 0, 0, 0x11, 0x94, 0, 8]);
    s.extend([0, 0, 0, 0, 0, 22]);
    s.extend([0xC0, 0x40]); // to offset sixty-four, ahead of itself
    s
}

/// A TXT with a string length that is two beyond the end of the data.
fn long_txt() -> Vec<u8> {
    let mut s = vec![0u8; 12];
    s[2] = 0x84;
    s[3] = 0x80;
    s[9] = 1;
    wname(&mut s, "i._ssh._tcp.local");
    s.extend([0, 16, 0x81, 0, 0, 0, 0x11, 0x94, 0, 3]);
    s.extend([255, b'a', b'b']);
    s
}

/// A type no one knows, kept whole so the truth about it can be told.
fn other_type() -> Vec<u8> {
    let mut s = vec![0u8; 12];
    s[2] = 0x84;
    s[3] = 0x80;
    s[9] = 1;
    wname(&mut s, "x.local");
    s.extend([0, 40, 0x81, 0, 0, 0, 0x11, 0x94, 0, 3]);
    s.extend([9, 9, 9]);
    s
}

/// The pointer that never stops: the id of the header is a pointer to itself, and the name
/// of the one question jumps into it. Thirty-two jumps is the most the walk may take.
fn never_settle() -> Vec<u8> {
    let mut s = vec![0u8; 12];
    s[0] = 0xC0;
    s[1] = 0x00; // the id, a jump to its own first byte
    s[2] = 0;
    s[3] = 0x80;
    s[4] = 1;
    s.extend([0xC0, 0x00]); // the question's name, the same jump
    s.extend([0, 0, 0, 1, 0, 1]);
    s
}

fn main() {
    let seed = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(1);
    let mut r = Xor::new(seed);

    // ---------------------------------------------------------------- the flood
    // A million packets of noise, most far shorter than the wire allows and a few at the very
    // limit: not one of them may take the program down (RFC 6762 2, 13).
    let mut ok = 0usize;
    let mut bad = 0usize;
    for i in 0..1_000_000 {
        let len = if i % 10 == 0 {
            mdns::MAX_PACKET
        } else {
            r.in_range(100)
        };
        let mut pkt = r.bytes(len);
        if len >= 12 {
            // A header that looks like a header, the counts small, so the walk of the body
            // is the part under test, not the count guard in the door.
            pkt[0] = 0;
            pkt[1] = 0;
            pkt[2] = 0;
            pkt[3] = 0x80;
            for o in [4, 6, 8, 10] {
                pkt[o] = (r.next() % 8) as u8;
                pkt[o + 1] = 0;
            }
        }
        match mdns::parse(&pkt) {
            Ok(p) => {
                ok += 1;
                if i % 7 == 0 {
                    CHECKS.fetch_add(1, Ordering::Relaxed);
                    if !roundtrip(&p) {
                        FAILED.fetch_add(1, Ordering::Relaxed);
                        eprintln!("FAIL flood packet {i}: it read but does not read back");
                    }
                }
            }
            Err(_) => bad += 1,
        }
    }
    check(ok + bad == 1_000_000, "the flood is all accounted for");
    eprintln!("flood: {ok} taken in, {bad} refused");

    // ---------------------------------------------------------------- the breaks
    let probe = probe_bytes();
    let ann = announce_bytes();
    let reply = reply_bytes();
    let ka = known_answer_bytes();
    let comp = compressed_bytes();
    mutate(&mut r, "probe", &probe);
    mutate(&mut r, "announce", &ann);
    mutate(&mut r, "reply", &reply);
    mutate(&mut r, "known-answer", &ka);
    mutate(&mut r, "compressed", &comp);
    for (name, pkt) in [
        ("probe", &probe),
        ("announce", &ann),
        ("reply", &reply),
        ("known-answer", &ka),
        ("compressed", &comp),
    ] {
        shape(pkt, Ok(()));
        eprintln!("{name}: {len} bytes, taken in", len = pkt.len());
    }

    // ---------------------------------------------------------------- the shapes
    // Over long, and where it is over long.
    shape(&vec![0u8; 12], Ok(())); // an empty packet of the right length
    shape(&vec![0u8; 11], Err("too short for the header"));
    let mut over = probe.clone();
    over.resize(mdns::MAX_PACKET + 1, 0);
    shape(&over, Err("over the nine thousand the wire allows"));

    // The counts that no packet of this size could keep.
    let mut big_q = [0u8; 12];
    big_q[3] = 0x80;
    big_q[4] = 0xff; // sixty-five thousand questions
    shape(&big_q, Err("a count no packet of this size can keep"));
    let mut big_r = [0u8; 12];
    big_r[3] = 0x80;
    big_r[6] = 0xff; // sixty-five thousand answers
    shape(&big_r, Err("a count no packet of this size can keep"));

    // The names that do not end, and the names that never are.
    shape(&root_question(), Err("a question for no name"));
    shape(&root_record(), Err("a record for no name"));
    let mut long_label = vec![0u8; 12];
    long_label[3] = 0x80;
    long_label[4] = 1;
    long_label.push(64); // one over the most a label may be
    long_label.extend(std::iter::repeat(b'a').take(64));
    long_label.extend([0, 0, 0, 1, 0, 1]);
    shape(&long_label, Err("a label too long"));
    let mut long_name = vec![0u8; 12];
    long_name[3] = 0x80;
    long_name[4] = 1;
    for _ in 0..21 {
        long_name.push(12);
        long_name.extend(std::iter::repeat(b'a').take(12));
    }
    long_name.push(0);
    long_name.extend([0, 0, 1, 0, 1]);
    shape(&long_name, Err("a name longer than 255"));
    let mut rag = vec![0u8; 12];
    rag[3] = 0x80;
    rag[4] = 1;
    rag.push(30);
    rag.extend(std::iter::repeat(b'a').take(5));
    shape(&rag, Err("a label beyond the end of the packet"));

    // The pointers that do not stop.
    shape(&never_settle(), Err("the pointers never settle"));
    let mut fwd = vec![0u8; 12];
    fwd[3] = 0x80;
    fwd[4] = 1;
    fwd.extend([0xC0, 0x40]);
    fwd.extend([0, 0, 0, 1, 0, 1]);
    shape(&fwd, Err("a pointer that runs forward"));
    let mut no_second = vec![0u8; 13];
    no_second[3] = 0x80;
    no_second[4] = 1;
    no_second[12] = 0xC0;
    shape(&no_second, Err("a pointer without its second byte"));

    // The records whose data does not fit, and the data that fits but means nothing.
    let rd = {
        let mut s = Vec::new();
        mdns::write_packet(&mut s, 0, mdns::RESPONSE, &[], &[rec("bramble.local", mdns::A, mdns::IN | mdns::QU, 4500, mdns::RData::A([1, 2, 3, 4]))], &[], &[]);
        s
    };
    shape(&rd, Ok(()));
    let mut fat = rd.clone();
    let last = fat.len() - 1;
    fat[last - 4] += 2; // the length of the data, two over the end
    shape(&fat, Err("the record's data runs past the end of the packet"));
    shape(&fat_a(), Ok(())); // an A with six bytes of data: not the shape, kept
    shape(&past_ptr(), Err("a pointer that runs past its data"));
    shape(&bare_ptr(), Err("a pointer with no name in it"));
    shape(&nil_ptr(), Err("a pointer to no name"));
    shape(&fwd_srv(), Err("a pointer that runs forward"));
    shape(&long_txt(), Ok(())); // a TXT is kept as the bytes it has, the truth to be told later
    shape(&other_type(), Ok(())); // a type no one knows, kept whole

    // ---------------------------------------------------------------- the answer
    let failed = FAILED.load(Ordering::Relaxed);
    let checks = CHECKS.load(Ordering::Relaxed);
    println!("mdns-host: {checks} checks, {failed} failed");
    if failed > 0 {
        std::process::exit(1);
    }
}
