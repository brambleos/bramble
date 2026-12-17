//! Acceptance tests for the AML interpreter, written apart from it and only
//! from ACPI 6.4 chapters 19 (what an operator does) and 20 (how it is coded).
//! Each helper below is one line of the grammar in 20.2, so that a test shows
//! the bytes a real table would have.
use crate::aml::{Host, Interpreter, Limits, Space, Value};
use std::boxed::Box;
use std::string::String;
use std::sync::{Arc, Mutex};
use std::vec;
use std::vec::Vec;

// ---- The grammar ---------------------------------------------------------

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

/// PkgLength (20.2.4) in front of `body`; the length counts itself.
fn pk(body: Vec<u8>) -> Vec<u8> {
    let n = body.len();
    let mut out = if n + 1 < 64 {
        vec![(n + 1) as u8]
    } else if n + 2 < 1 << 12 {
        let l = n + 2;
        vec![0x40 | (l & 15) as u8, (l >> 4) as u8]
    } else if n + 3 < 1 << 20 {
        let l = n + 3;
        vec![0x80 | (l & 15) as u8, (l >> 4) as u8, (l >> 12) as u8]
    } else {
        let l = n + 4;
        vec![0xC0 | (l & 15) as u8, (l >> 4) as u8, (l >> 12) as u8, (l >> 20) as u8]
    };
    out.extend(body);
    out
}

fn op(o: &[u8], parts: &[Vec<u8>]) -> Vec<u8> {
    let mut v = o.to_vec();
    v.extend(parts.concat());
    v
}

/// NameString: `\A.B`, `^A`, `A.B.C`; short segments are filled with `_`.
fn n(path: &str) -> Vec<u8> {
    let rest = path.trim_start_matches(['\\', '^']);
    let mut out = path.as_bytes()[..path.len() - rest.len()].to_vec();
    let segs: Vec<&str> = rest.split('.').filter(|s| !s.is_empty()).collect();
    match segs.len() {
        0 => out.push(0),
        1 => {}
        2 => out.push(0x2E),
        k => out.extend([0x2F, k as u8]),
    }
    for s in segs {
        let mut b = s.as_bytes().to_vec();
        b.resize(4, b'_');
        out.extend(b);
    }
    out
}

fn i(v: u64) -> Vec<u8> {
    match v {
        0 => vec![0x00],
        1 => vec![0x01],
        2..=0xFF => vec![0x0A, v as u8],
        0x100..=0xFFFF => op(&[0x0B], &[(v as u16).to_le_bytes().to_vec()]),
        0x1_0000..=0xFFFF_FFFF => op(&[0x0C], &[(v as u32).to_le_bytes().to_vec()]),
        _ => op(&[0x0E], &[v.to_le_bytes().to_vec()]),
    }
}
fn ones() -> Vec<u8> {
    vec![0xFF]
}
fn s(t: &str) -> Vec<u8> {
    op(&[0x0D], &[t.as_bytes().to_vec(), vec![0]])
}
fn buffer(size: u64, bytes: &[u8]) -> Vec<u8> {
    op(&[0x11], &[pk(cat(&[i(size), bytes.to_vec()]))])
}
fn package(count: u8, elems: &[Vec<u8>]) -> Vec<u8> {
    op(&[0x12], &[pk(cat(&[vec![count], elems.concat()]))])
}
fn local(k: u8) -> Vec<u8> {
    vec![0x60 + k]
}
fn arg(k: u8) -> Vec<u8> {
    vec![0x68 + k]
}
/// NullName: "do not store the result".
fn none() -> Vec<u8> {
    vec![0]
}
fn name(nm: &str, v: Vec<u8>) -> Vec<u8> {
    op(&[0x08], &[n(nm), v])
}
fn method(nm: &str, args: u8, body: &[Vec<u8>]) -> Vec<u8> {
    op(&[0x14], &[pk(cat(&[n(nm), vec![args], body.concat()]))])
}
fn scope(nm: &str, body: &[Vec<u8>]) -> Vec<u8> {
    op(&[0x10], &[pk(cat(&[n(nm), body.concat()]))])
}
fn device(nm: &str, body: &[Vec<u8>]) -> Vec<u8> {
    op(&[0x5B, 0x82], &[pk(cat(&[n(nm), body.concat()]))])
}
/// DefOpRegion has no PkgLength.
fn region(nm: &str, space: u8, off: u64, len: u64) -> Vec<u8> {
    op(&[0x5B, 0x80], &[n(nm), vec![space], i(off), i(len)])
}
fn unit(nm: &str, bits: usize) -> Vec<u8> {
    let mut v = n(nm);
    v.extend(width(bits));
    v
}
fn skip(bits: usize) -> Vec<u8> {
    op(&[0x00], &[width(bits)])
}
/// A PkgLength used as a plain number of bits.
fn width(bits: usize) -> Vec<u8> {
    if bits < 64 {
        vec![bits as u8]
    } else {
        vec![0x40 | (bits & 15) as u8, (bits >> 4) as u8]
    }
}
fn field(reg: &str, flags: u8, list: &[Vec<u8>]) -> Vec<u8> {
    op(&[0x5B, 0x81], &[pk(cat(&[n(reg), vec![flags], list.concat()]))])
}
fn store(v: Vec<u8>, t: Vec<u8>) -> Vec<u8> {
    op(&[0x70], &[v, t])
}
fn ret(v: Vec<u8>) -> Vec<u8> {
    op(&[0xA4], &[v])
}
fn iff(p: Vec<u8>, body: &[Vec<u8>]) -> Vec<u8> {
    op(&[0xA0], &[pk(cat(&[p, body.concat()]))])
}
fn els(body: &[Vec<u8>]) -> Vec<u8> {
    op(&[0xA1], &[pk(body.concat())])
}
fn whil(p: Vec<u8>, body: &[Vec<u8>]) -> Vec<u8> {
    op(&[0xA2], &[pk(cat(&[p, body.concat()]))])
}
fn index(o: Vec<u8>, k: Vec<u8>) -> Vec<u8> {
    op(&[0x88], &[o, k, none()])
}
fn deref(r: Vec<u8>) -> Vec<u8> {
    op(&[0x83], &[r])
}
fn refof(t: Vec<u8>) -> Vec<u8> {
    op(&[0x71], &[t])
}
fn add(a: Vec<u8>, b: Vec<u8>) -> Vec<u8> {
    op(&[0x72], &[a, b, none()])
}

// ---- The machine under the table -----------------------------------------

#[derive(Default)]
struct Log {
    mem: Vec<u8>,
    io: Vec<u8>,
    /// (space, address, bytes, is a write)
    seen: Vec<(u8, u64, usize, bool)>,
    /// The clock the Timer operator reads (nanoseconds); tests advance it.
    timer: u64,
    /// The microsecond delays asked for by Stall.
    stalls: Vec<u64>,
    /// The millisecond delays asked for by Sleep.
    sleeps: Vec<u64>,
}

/// System Memory from 0 and System I/O from 0, 4 KiB each; every access is
/// written down. Port 0x71 answers with the number last written to 0x70 plus 1.
struct Bench(Arc<Mutex<Log>>);

impl Host for Bench {
    fn region_read(&mut self, space: Space, addr: u64, out: &mut [u8]) -> bool {
        let mut l = self.0.lock().unwrap();
        l.seen.push((space as u8, addr, out.len(), false));
        let a = addr as usize;
        let from = match space {
            Space::SystemMemory => &l.mem,
            Space::SystemIO => &l.io,
            _ => return false,
        };
        if addr == 0x71 && space == Space::SystemIO {
            out[0] = from[0x70] + 1;
            return true;
        }
        match from.get(a..a.saturating_add(out.len())) {
            Some(b) => out.copy_from_slice(b),
            None => return false,
        }
        true
    }
    fn region_write(&mut self, space: Space, addr: u64, data: &[u8]) -> bool {
        let mut l = self.0.lock().unwrap();
        l.seen.push((space as u8, addr, data.len(), true));
        let a = addr as usize;
        let to = match space {
            Space::SystemMemory => &mut l.mem,
            Space::SystemIO => &mut l.io,
            _ => return false,
        };
        match to.get_mut(a..a.saturating_add(data.len())) {
            Some(b) => b.copy_from_slice(data),
            None => return false,
        }
        true
    }

    fn timer_ns(&self) -> u64 {
        self.0.lock().unwrap().timer
    }

    fn stall_us(&mut self, us: u64) -> bool {
        self.0.lock().unwrap().stalls.push(us);
        true
    }

    fn sleep_ms(&mut self, ms: u64) -> bool {
        self.0.lock().unwrap().sleeps.push(ms);
        true
    }
}

fn table(code: &[u8]) -> Vec<u8> {
    let mut t = b"DSDT".to_vec();
    t.extend((36 + code.len() as u32).to_le_bytes());
    t.push(2);
    t.resize(36, 0);
    t.extend(code);
    t
}

fn machine(code: Vec<u8>, bits: u32) -> (Interpreter, Arc<Mutex<Log>>, bool) {
    let log = Arc::new(Mutex::new(Log {
        mem: (0..4096).map(|k| k as u8).collect(),
        io: vec![0; 4096],
        seen: Vec::new(),
        ..Default::default()
    }));
    let mut m = Interpreter::new(Box::new(Bench(log.clone())), bits, Limits::default());
    let ok = m.load(&table(&code)).is_ok();
    (m, log, ok)
}

/// Load `defs` plus a method TEST with `body`, run it, return what it returns.
fn run_bits(bits: u32, defs: &[Vec<u8>], body: &[Vec<u8>]) -> Value {
    let (mut m, _, ok) = machine(cat(&[defs.concat(), method("TEST", 0, body)]), bits);
    assert!(ok, "the table did not load");
    m.invoke_path("\\TEST", &[]).expect("TEST failed")
}
fn run(defs: &[Vec<u8>], body: &[Vec<u8>]) -> Value {
    run_bits(64, defs, body)
}
fn eval(e: Vec<u8>) -> Value {
    run(&[], &[ret(e)])
}
fn int(v: u64) -> Value {
    Value::Integer(v)
}
fn text(t: &str) -> Value {
    Value::String(t.as_bytes().to_vec())
}
fn bytes(b: &[u8]) -> Value {
    Value::Buffer(b.to_vec())
}
const TRUE: u64 = u64::MAX;

/// Logic answers Ones for true (19.6: "True is ... Ones"), and any value
/// but zero counts as true.
fn truth(v: Value) -> bool {
    match v {
        Value::Integer(x) => x != 0,
        other => panic!("not a truth value: {other:?}"),
    }
}

// ---- Statements ------------------------------------------------------------

#[test]
fn return_zero_is_the_number_zero() {
    assert_eq!(eval(i(0)), int(0));
}

#[test]
fn if_and_else() {
    let body = |p: u64| {
        vec![
            iff(i(p), &[store(i(5), local(0))]),
            els(&[store(i(6), local(0))]),
            ret(local(0)),
        ]
    };
    assert_eq!(run(&[], &body(1)), int(5));
    assert_eq!(run(&[], &body(0)), int(6));
}

#[test]
fn else_if_chain() {
    let pick = |v: u64| {
        let is = |k: u64| op(&[0x93], &[local(0), i(k)]);
        run(
            &[],
            &[
                store(i(v), local(0)),
                iff(is(1), &[ret(i(0x11))]),
                els(&[iff(is(2), &[ret(i(0x22))]), els(&[ret(i(0x33))])]),
            ],
        )
    };
    assert_eq!((pick(1), pick(2), pick(3)), (int(0x11), int(0x22), int(0x33)));
}

#[test]
fn while_asks_its_question_once_a_round() {
    // Decrement answers with the new value: 2, 1, 0, so two rounds.
    let v = run(
        &[],
        &[
            store(i(3), local(0)),
            store(i(0), local(1)),
            whil(op(&[0x76], &[local(0)]), &[op(&[0x75], &[local(1)])]),
            ret(local(1)),
        ],
    );
    assert_eq!(v, int(2));
}

#[test]
fn break_and_continue() {
    let v = run(
        &[],
        &[
            store(i(0), local(0)),
            store(i(0), local(1)),
            whil(
                i(1),
                &[
                    op(&[0x75], &[local(0)]),
                    iff(op(&[0x93], &[local(0), i(3)]), &[vec![0x9F]]),
                    iff(op(&[0x93], &[local(0), i(6)]), &[vec![0xA5]]),
                    op(&[0x75], &[local(1)]),
                ],
            ),
            ret(local(1)),
        ],
    );
    assert_eq!(v, int(4)); // 1, 2, 4, 5
}

#[test]
fn noop_and_breakpoint_do_nothing() {
    assert_eq!(run(&[], &[vec![0xA3], vec![0xCC], ret(i(9))]), int(9));
}

// ---- Numbers ---------------------------------------------------------------

#[test]
fn results_that_do_not_fit_lose_their_top_bits() {
    assert_eq!(eval(add(ones(), i(2))), int(1));
    assert_eq!(eval(op(&[0x74], &[i(1), i(2), none()])), int(u64::MAX));
    assert_eq!(eval(op(&[0x77], &[ones(), i(2), none()])), int(u64::MAX - 1));
    assert_eq!(run(&[], &[store(ones(), local(0)), ret(op(&[0x75], &[local(0)]))]), int(0));
    assert_eq!(run(&[], &[store(i(0), local(0)), ret(op(&[0x76], &[local(0)]))]), int(u64::MAX));
}

#[test]
fn shifts_of_the_whole_width_give_zero() {
    for count in [64, 65, 1000] {
        assert_eq!(eval(op(&[0x79], &[i(1), i(count), none()])), int(0));
        assert_eq!(eval(op(&[0x7A], &[ones(), i(count), none()])), int(0));
    }
    assert_eq!(eval(op(&[0x79], &[i(1), i(63), none()])), int(1 << 63));
}

#[test]
fn old_tables_have_32_bit_numbers() {
    let e = |x: Vec<u8>| run_bits(32, &[], &[ret(x)]);
    assert_eq!(e(ones()), int(0xFFFF_FFFF));
    assert_eq!(e(add(ones(), i(2))), int(1));
    assert_eq!(e(op(&[0x79], &[i(1), i(32), none()])), int(0));
    assert_eq!(e(op(&[0x80], &[i(0), none()])), int(0xFFFF_FFFF));
    assert_eq!(e(op(&[0x96], &[i(0x0102), none()])), bytes(&[2, 1, 0, 0]));
}

#[test]
fn divide_stores_the_remainder_first() {
    let v = run(
        &[],
        &[
            op(&[0x78], &[i(17), i(5), local(0), local(1)]),
            ret(add(op(&[0x77], &[local(0), i(100), none()]), local(1))),
        ],
    );
    assert_eq!(v, int(203)); // remainder 2, quotient 3
    assert_eq!(eval(op(&[0x78], &[i(17), i(5), none(), none()])), int(3));
    assert_eq!(eval(op(&[0x85], &[i(17), i(5), none()])), int(2));
}

#[test]
fn bit_operators() {
    let two = |o: u8| eval(op(&[o], &[i(0b1100), i(0b1010), none()]));
    assert_eq!(two(0x7B), int(0b1000));
    assert_eq!(two(0x7C), int(!0b1000));
    assert_eq!(two(0x7D), int(0b1110));
    assert_eq!(two(0x7E), int(!0b1110));
    assert_eq!(two(0x7F), int(0b0110));
}

#[test]
fn find_set_bit_counts_from_one_at_the_low_end() {
    let left = |v| eval(op(&[0x81], &[i(v), none()]));
    let right = |v| eval(op(&[0x82], &[i(v), none()]));
    assert_eq!((left(0x28), right(0x28)), (int(6), int(4)));
    assert_eq!((left(1), right(1)), (int(1), int(1)));
    assert_eq!((left(0), right(0)), (int(0), int(0)));
}

#[test]
fn bcd() {
    assert_eq!(eval(op(&[0x5B, 0x28], &[i(0x1234), none()])), int(1234));
    assert_eq!(eval(op(&[0x5B, 0x29], &[i(1234), none()])), int(0x1234));
}

#[test]
fn a_result_can_go_to_a_name_and_come_back() {
    let v = run(
        &[name("RES", i(0))],
        &[op(&[0x72], &[i(40), i(2), n("RES")]), ret(n("RES"))],
    );
    assert_eq!(v, int(42));
}

// ---- Comparing -------------------------------------------------------------

#[test]
fn logic() {
    assert!(truth(eval(op(&[0x90], &[i(2), i(4)]))));
    assert!(!truth(eval(op(&[0x90], &[i(2), i(0)]))));
    assert!(truth(eval(op(&[0x91], &[i(0), i(4)]))));
    assert!(truth(eval(op(&[0x92], &[i(0)]))));
    assert_eq!(eval(op(&[0x93], &[i(3), i(3)])), int(TRUE));
    // LGreaterEqual, LLessEqual and LNotEqual are LNot in front of the opposite.
    assert!(truth(eval(op(&[0x92, 0x95], &[i(3), i(3)]))));
    assert!(!truth(eval(op(&[0x92, 0x94], &[i(4), i(3)]))));
    assert!(truth(eval(op(&[0x92, 0x93], &[i(4), i(3)]))));
}

#[test]
fn strings_and_buffers_compare_as_text_and_bytes() {
    assert!(truth(eval(op(&[0x93], &[s("PNP0C0A"), s("PNP0C0A")]))));
    assert!(!truth(eval(op(&[0x93], &[s("PNP0C0A"), s("PNP0C0B")]))));
    assert!(truth(eval(op(&[0x95], &[s("AB"), s("AC")]))));
    assert!(truth(eval(op(&[0x94], &[s("ABC"), s("AB")]))));
    assert!(!truth(eval(op(&[0x93], &[buffer(2, &[1, 2]), buffer(2, &[1, 3])]))));
}

// ---- Text and bytes ----------------------------------------------------------

#[test]
fn text_becomes_a_number_by_two_different_rules() {
    // By itself (Table 19.6): hexadecimal, and no 0x in front.
    assert_eq!(eval(add(s("1F"), i(1))), int(0x20));
    // ToInteger (19.6): decimal, or hexadecimal after 0x.
    assert_eq!(eval(op(&[0x99], &[s("31"), none()])), int(31));
    assert_eq!(eval(op(&[0x99], &[s("0x1F"), none()])), int(31));
}

#[test]
fn a_number_stored_in_a_string_becomes_sixteen_hex_digits() {
    let v = run(&[name("TXT", s("old"))], &[store(i(0x1F), n("TXT")), ret(n("TXT"))]);
    match v {
        Value::String(t) => {
            assert_eq!(String::from_utf8(t).unwrap().to_uppercase(), "000000000000001F")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn to_decimal_and_hex_text() {
    assert_eq!(eval(op(&[0x97], &[i(31), none()])), text("31"));
    assert_eq!(eval(op(&[0x97], &[buffer(3, &[1, 2, 30]), none()])), text("1,2,30"));
}

#[test]
fn to_string_stops_at_the_length_and_at_the_end_mark() {
    let b = || buffer(6, b"AB\0CDE");
    assert_eq!(eval(op(&[0x9C], &[b(), ones(), none()])), text("AB"));
    assert_eq!(eval(op(&[0x9C], &[b(), i(1), none()])), text("A"));
}

#[test]
fn mid_keeps_the_kind_and_clips_at_the_end() {
    let mid = |o, a, b| eval(op(&[0x9E], &[o, i(a), i(b), none()]));
    assert_eq!(mid(s("ABCDEF"), 2, 3), text("CDE"));
    assert_eq!(mid(s("ABCDEF"), 4, 10), text("EF"));
    assert_eq!(mid(s("ABCDEF"), 9, 1), text(""));
    assert_eq!(mid(buffer(4, &[1, 2, 3, 4]), 1, 2), bytes(&[2, 3]));
}

#[test]
fn concatenate() {
    let c = |a, b| eval(op(&[0x73], &[a, b, none()]));
    assert_eq!(c(s("AB"), s("CD")), text("ABCD"));
    assert_eq!(c(buffer(2, &[1, 2]), buffer(1, &[3])), bytes(&[1, 2, 3]));
    // Two numbers give a buffer with both, low byte first.
    assert_eq!(c(i(1), i(2)), bytes(&[1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]));
}

#[test]
fn concatenate_resources_drops_the_first_end_tag() {
    // An end tag is 0x79 and a checksum byte (6.4.2.9).
    let a = buffer(5, &[0x22, 1, 0, 0x79, 0]);
    let b = buffer(5, &[0x22, 2, 0, 0x79, 0]);
    match eval(op(&[0x84], &[a, b, none()])) {
        Value::Buffer(r) => {
            assert_eq!(r.len(), 8);
            assert_eq!(&r[..7], &[0x22, 1, 0, 0x22, 2, 0, 0x79]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_buffer_is_as_long_as_it_says() {
    assert_eq!(eval(buffer(4, &[7])), bytes(&[7, 0, 0, 0]));
    assert_eq!(run(&[name("BIG", buffer(4096, &[]))], &[ret(op(&[0x87], &[n("BIG")]))]), int(4096));
}

#[test]
fn a_buffer_keeps_its_length_when_stored_to() {
    let v = run(
        &[name("BUF", buffer(4, &[1, 2, 3, 4]))],
        &[store(buffer(2, &[9, 8]), n("BUF")), ret(n("BUF"))],
    );
    assert_eq!(v, bytes(&[9, 8, 0, 0]));
}

// ---- Packages, references ------------------------------------------------------

#[test]
fn index_reads_and_writes_inside_a_package_and_a_buffer() {
    let defs = [
        name("PKG", package(3, &[i(1), i(2), i(3)])),
        name("BUF", buffer(3, &[1, 2, 3])),
    ];
    let v = run(
        &defs,
        &[
            store(i(0x55), index(n("PKG"), i(1))),
            store(i(0x66), index(n("BUF"), i(2))),
            ret(add(
                op(&[0x79], &[deref(index(n("PKG"), i(1))), i(8), none()]),
                deref(index(n("BUF"), i(2))),
            )),
        ],
    );
    assert_eq!(v, int(0x5566));
}

#[test]
fn index_into_a_package_in_a_local() {
    let v = run(
        &[],
        &[
            store(package(2, &[i(4), i(5)]), local(0)),
            store(i(7), index(local(0), i(0))),
            ret(deref(index(local(0), i(0)))),
        ],
    );
    assert_eq!(v, int(7));
}

#[test]
fn index_past_the_end_is_an_error_not_a_value() {
    let (mut m, _, ok) = machine(
        cat(&[
            name("PKG", package(1, &[i(1)])),
            method("TEST", 0, &[ret(deref(index(n("PKG"), i(5))))]),
        ]),
        64,
    );
    assert!(ok);
    assert!(m.invoke_path("\\TEST", &[]).is_err());
}

#[test]
fn packages_inside_packages() {
    let v = run(
        &[name("PKG", package(1, &[package(2, &[i(1), s("IN")])]))],
        &[ret(deref(index(deref(index(n("PKG"), i(0))), i(1))))],
    );
    assert_eq!(v, text("IN"));
}

#[test]
fn a_package_may_list_fewer_elements_than_it_has() {
    let v = run(
        &[name("PKG", package(5, &[i(1)])), name("NEXT", i(77))],
        &[ret(add(op(&[0x87], &[n("PKG")]), n("NEXT")))],
    );
    assert_eq!(v, int(82));
}

#[test]
fn a_name_in_a_package_may_be_defined_later() {
    let v = run(
        &[name("PKG", package(2, &[n("\\LATR"), i(3)])), name("LATR", i(8))],
        &[ret(deref(index(n("PKG"), i(1))))],
    );
    assert_eq!(v, int(3));
}

#[test]
fn an_argument_that_is_a_reference_writes_to_its_target() {
    let v = run(
        &[name("TGT", i(1)), method("SETT", 1, &[store(i(0x99), arg(0))])],
        &[op(&n("SETT"), &[refof(n("TGT"))]), ret(n("TGT"))],
    );
    assert_eq!(v, int(0x99));
}

#[test]
fn cond_ref_of_never_fails() {
    let has = |t: &str| eval(op(&[0x5B, 0x12], &[n(t), none()]));
    assert!(truth(has("\\_SB")));
    assert!(!truth(has("\\NONE")));
    let v = run(
        &[name("TGT", i(5))],
        &[
            iff(op(&[0x5B, 0x12], &[n("TGT"), local(0)]), &[ret(deref(local(0)))]),
            ret(i(0)),
        ],
    );
    assert_eq!(v, int(5));
}

#[test]
fn an_alias_is_the_same_object() {
    let v = run(
        &[name("ONE", i(1)), op(&[0x06], &[n("ONE"), n("TWO")])],
        &[store(i(6), n("TWO")), ret(n("ONE"))],
    );
    assert_eq!(v, int(6));
}

#[test]
fn an_alias_goes_where_its_path_says() {
    let v = run(
        &[
            name("ONE", i(1)),
            device("DEV", &[]),
            op(&[0x06], &[n("ONE"), n("DEV.TWO")]),
        ],
        &[store(i(7), n("DEV.TWO")), ret(n("ONE"))],
    );
    assert_eq!(v, int(7));
}

/// `\\` and `^` alone name a scope that exists; nothing can be made under such a name.
#[test]
fn a_name_without_a_segment() {
    let v = run(
        &[
            device("DEV", &[scope("^", &[name("UP", i(3))]), scope("\\", &[name("TOP", i(4))])]),
            device("^", &[]),
            name("\\", i(1)),
            op(&[0x06], &[n("UP"), n("^")]),
            name("END", i(5)),
        ],
        &[ret(op(&[0x72], &[op(&[0x72], &[n("UP"), n("\\TOP"), none()]), n("END"), none()]))],
    );
    assert_eq!(v, int(12));
}

#[test]
fn copy_object_changes_the_kind_and_store_does_not() {
    let defs = [name("OBJ", i(1))];
    assert_eq!(run(&defs, &[store(s("12"), n("OBJ")), ret(n("OBJ"))]), int(0x12));
    assert_eq!(
        run(&defs, &[op(&[0x9D], &[s("12"), n("OBJ")]), ret(n("OBJ"))]),
        text("12")
    );
}

#[test]
fn object_type_and_size_of() {
    let defs = [
        name("STR", s("four")),
        name("PKG", package(3, &[i(1)])),
        method("MTH", 0, &[ret(i(1))]),
        device("DEV", &[]),
    ];
    let ty = |t: Vec<u8>| run(&defs, &[store(s("x"), local(0)), ret(op(&[0x8E], &[t]))]);
    assert_eq!(ty(n("STR")), int(2));
    assert_eq!(ty(n("PKG")), int(4));
    assert_eq!(ty(n("DEV")), int(6));
    assert_eq!(ty(n("MTH")), int(8));
    assert_eq!(ty(local(0)), int(2));
    assert_eq!(run(&defs, &[ret(op(&[0x87], &[n("STR")]))]), int(4));
}

#[test]
fn match_finds_the_first_fitting_element() {
    let list = || package(4, &[i(1), i(5), i(9), i(12)]);
    // MGE 5 and MLT 12, from element 2.
    let e = op(&[0x89], &[list(), vec![4], i(5), vec![3], i(12), i(2)]);
    assert_eq!(eval(e), int(2));
    let no = op(&[0x89], &[list(), vec![1], i(7), vec![0], i(0), i(0)]);
    assert_eq!(eval(no), int(u64::MAX));
}

// ---- Fields ---------------------------------------------------------------------

#[test]
fn a_region_and_its_fields() {
    // Memory byte k holds k. Byte access; a gap of 4 bytes; a nibble.
    let defs = [
        region("REG", 0, 0x100, 0x20),
        field("REG", 1, &[unit("AAA", 8), unit("BBB", 16), skip(40), unit("CCC", 4), unit("DDD", 4)]),
    ];
    let get = |f: &str| run(&defs, &[ret(n(f))]);
    assert_eq!(get("AAA"), int(0x00));
    assert_eq!(get("BBB"), int(0x0201));
    assert_eq!(get("CCC"), int(0x8));
    assert_eq!(get("DDD"), int(0x0));
}

#[test]
fn access_width_is_what_the_device_sees() {
    let defs = [region("REG", 0, 0x100, 0x20), field("REG", 3, &[skip(40), unit("MID", 8)])];
    let (mut m, log, ok) = machine(cat(&[defs.concat(), method("TEST", 0, &[ret(n("MID"))])]), 64);
    assert!(ok);
    assert_eq!(m.invoke_path("\\TEST", &[]).unwrap(), int(5));
    assert_eq!(log.lock().unwrap().seen, [(0, 0x104, 4, false)]);
}

#[test]
fn a_field_across_two_accesses() {
    let defs = [region("REG", 0, 0x100, 0x20), field("REG", 3, &[skip(28), unit("SPAN", 8)])];
    // Bits 28..36 of 00 01 02 03 04: the high nibble of 3 and the low one of 4.
    assert_eq!(run(&defs, &[ret(n("SPAN"))]), int(0x40));
}

#[test]
fn a_wide_field_is_a_buffer() {
    let defs = [region("REG", 0, 0x10, 0x20), field("REG", 1, &[unit("WIDE", 80)])];
    let want: Vec<u8> = (0x10..0x1A).collect();
    assert_eq!(run(&defs, &[ret(n("WIDE"))]), bytes(&want));
}

#[test]
fn update_rules_for_the_bits_around_a_field() {
    for (rule, want) in [(0x01u8, 0xF7u8), (0x21, 0xF7), (0x41, 0x07)] {
        let code = cat(&[
            region("REG", 0, 0xF0, 0x10),
            field("REG", rule, &[unit("LOW", 4)]),
            method("TEST", 0, &[store(i(7), n("LOW")), ret(i(0))]),
        ]);
        let (mut m, log, ok) = machine(code, 64);
        assert!(ok);
        let _ = m.invoke_path("\\TEST", &[]);
        assert_eq!(log.lock().unwrap().mem[0xF0], want, "rule {rule:#x}");
    }
}

#[test]
fn access_and_connection_entries_in_a_field_list() {
    let defs = [
        region("REG", 0, 0x100, 0x20),
        field(
            "REG",
            1,
            &[
                unit("AAA", 8),
                vec![0x01, 0x03, 0x00],
                op(&[0x02], &[buffer(3, &[0x41, 0x42, 0x43])]),
                unit("BBB", 8),
                op(&[0x02], &[n("\\_SB")]),
                unit("CCC", 8),
                vec![0x03, 0x01, 0x0B, 0x10],
                unit("DDD", 8),
            ],
        ),
    ];
    for (k, f) in ["AAA", "BBB", "CCC", "DDD"].iter().enumerate() {
        assert_eq!(run(&defs, &[ret(n(f))]), int(k as u64));
    }
}

#[test]
fn an_index_field_selects_its_register_first() {
    let code = cat(&[
        region("CMOS", 1, 0x70, 2),
        field("CMOS", 1, &[unit("INDX", 8), unit("DATA", 8)]),
        op(&[0x5B, 0x86], &[pk(cat(&[n("INDX"), n("DATA"), vec![1], skip(0x50), unit("REGA", 8)]))]),
        method("TEST", 0, &[ret(n("REGA"))]),
    ]);
    let (mut m, log, ok) = machine(code, 64);
    assert!(ok);
    assert_eq!(m.invoke_path("\\TEST", &[]).unwrap(), int(0x0B));
    assert_eq!(log.lock().unwrap().seen, [(1, 0x70, 1, true), (1, 0x71, 1, false)]);
}

#[test]
fn a_bank_field_writes_its_bank_first() {
    let code = cat(&[
        region("REG", 1, 0x80, 4),
        field("REG", 1, &[unit("BANK", 8)]),
        op(
            &[0x5B, 0x87],
            &[pk(cat(&[n("REG"), n("BANK"), i(5), vec![1], skip(8), unit("INB5", 8)]))],
        ),
        method("TEST", 0, &[ret(n("INB5"))]),
    ]);
    let (mut m, log, ok) = machine(code, 64);
    assert!(ok);
    assert!(m.invoke_path("\\TEST", &[]).is_ok());
    let l = log.lock().unwrap();
    assert_eq!(l.io[0x80], 5);
    assert_eq!(l.seen, [(1, 0x80, 1, true), (1, 0x81, 1, false)]);
}

#[test]
fn fields_of_a_buffer() {
    let mk = |o: &[u8], at: u64, nm: &str| op(o, &[n("BUF"), i(at), n(nm)]);
    let defs = [
        name("BUF", buffer(16, &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99])),
        mk(&[0x8D], 4, "BIT"),
        mk(&[0x8C], 1, "BYT"),
        mk(&[0x8B], 1, "WRD"),
        mk(&[0x8A], 2, "DWD"),
        mk(&[0x8F], 1, "QWD"),
        op(&[0x5B, 0x13], &[n("BUF"), i(4), i(12), n("ANY")]),
    ];
    let get = |f: &str| run(&defs, &[ret(n(f))]);
    assert_eq!(get("BIT"), int(1));
    assert_eq!(get("BYT"), int(0x22));
    assert_eq!(get("WRD"), int(0x3322));
    assert_eq!(get("DWD"), int(0x6655_4433));
    assert_eq!(get("QWD"), int(0x9988_7766_5544_3322));
    assert_eq!(get("ANY"), int(0x221));
    let v = run(&defs, &[store(i(0xABCD), n("WRD")), ret(deref(index(n("BUF"), i(2))))]);
    assert_eq!(v, int(0xAB));
}

#[test]
fn only_known_spaces_reach_the_machine() {
    // 8 is general purpose I/O, 0x80 the maker's own.
    for space in [2u8, 3, 7, 8, 9, 0x0A, 0x80] {
        let code = cat(&[
            region("REG", space, 0x10, 4),
            field("REG", 1, &[unit("FLD", 8)]),
            method("TEST", 0, &[ret(n("FLD"))]),
        ]);
        let (mut m, log, ok) = machine(code, 64);
        assert!(ok, "space {space:#x} must load");
        assert!(m.invoke_path("\\TEST", &[]).is_err());
        let wrong = log.lock().unwrap().seen.iter().any(|a| a.0 != space);
        assert!(!wrong, "space {space:#x} was read as another one");
    }
}

#[test]
fn a_number_no_space_has_reads_nothing() {
    for space in [0x0Bu8, 0x50, 0x7F] {
        let code = cat(&[region("REG", space, 0x10, 4), field("REG", 1, &[unit("FLD", 8)]), method("TEST", 0, &[ret(n("FLD"))])]);
        let (mut m, log, ok) = machine(code, 64);
        assert!(ok, "space {space:#x} must load");
        assert!(m.invoke_path("\\TEST", &[]).is_err());
        assert!(log.lock().unwrap().seen.iter().all(|a| a.0 > 0x0A), "space {space:#x} was read as a known one");
    }
}

/// A host with nothing but configuration space, in the pack the
/// interpreter sends: segment, bus, device, function, configuration offset.
/// Each (device, function) owns one 4 KiB page of `space`; every access is
/// recorded.
struct Config {
    space: Vec<u8>,
    seen: Arc<Mutex<Vec<(u64, usize)>>>,
}
impl Host for Config {
    fn region_read(&mut self, sp: Space, addr: u64, out: &mut [u8]) -> bool {
        assert!(sp == Space::PciConfig);
        assert!(addr >> 32 == 0, "segment 0 only: {:#x}", addr);
        self.seen.lock().unwrap().push((addr, out.len()));
        let page = (((addr >> 15 & 31) * 8) + (addr >> 12 & 7)) as usize * 4096;
        let off = (addr & 0xFFF) as usize;
        for (k, b) in out.iter_mut().enumerate() {
            *b = self.space.get(page + off + k).copied().unwrap_or(0xFF);
        }
        true
    }
    fn region_write(&mut self, _: Space, _: u64, _: &[u8]) -> bool {
        false
    }
}

#[test]
fn a_config_region_uses_the_device_it_belongs_to() {
    // 19-asl 19.6.31: "a field with a PCI_Config space in a region with an
    // offset of 0x50... reads the byte at offset 0x50 in the device's
    // configuration space, where that device is the region's parent object."
    // The bus starts at the host bridge's _BBN (05-model 6.5.5) and goes on
    // through the secondary bus number at configuration offset 0x19 of each
    // bridge in between. The region comes before the _ADR it depends on, as
    // real tables have it.
    let mut space = vec![0u8; 64 * 4096];
    space[(0 * 8 + 1) * 4096 + 0x19] = 0x42; // A's secondary bus
    space[(0 * 8 + 2) * 4096 + 0x50] = 0x11; // B: device 0, function 2
    space[(0 * 8 + 2) * 4096 + 0x51] = 0x22;
    space[(0 * 8 + 2) * 4096 + 0x52] = 0x33;
    space[(0 * 8 + 2) * 4096 + 0x53] = 0x44;
    let code = cat(&[
        device("PCI0", &[
            name("_HID", s("PNP0A03")),
            name("_BBN", i(0)),
            device("A", &[
                name("_ADR", i(0x0000_0001)),
                device("B", &[
                    region("R", 2, 0x50, 4),
                    field("R", 3, &[unit("REG", 32)]),
                    name("_ADR", i(0x0000_0002)), // bus 0, device 0, function 2
                ]),
            ]),
        ]),
        device("LOOSE", &[
            name("_ADR", i(0x0000_0003)),
            region("R2", 2, 0, 4),
            field("R2", 1, &[unit("F2", 8)]),
        ]),
    ]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut m = Interpreter::new(Box::new(Config { space, seen: seen.clone() }), 64, Limits::default());
    m.load(&table(&code)).expect("the table did not load");
    // The region's parent is B (device 0, function 2); the offset 0x50 is
    // kept and the bus is A's secondary (0x42): the access reaches bus 0x42,
    // device 0, function 2, configuration offset 0x50.
    assert_eq!(m.eval_path("\\PCI0.A.B.REG").unwrap(), int(0x4433_2211));
    assert_eq!(
        *seen.lock().unwrap(),
        [(1u64 << 12 | 0x19, 1), (0x42u64 << 20 | (2u64 << 12) | 0x50, 4)],
    );
    // A region under no host bridge has no address: the read is refused,
    // nothing more is sent to the host.
    assert!(m.eval_path("\\LOOSE.F2").is_err(), "no host bridge, no PCI_Config address");
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn a_field_past_the_end_of_its_region_is_refused() {
    let code = cat(&[
        region("REG", 0, 0x100, 4),
        field("REG", 1, &[skip(64), unit("OUT", 8)]),
        method("TEST", 0, &[ret(n("OUT"))]),
    ]);
    let (mut m, log, _) = machine(code, 64);
    assert!(m.invoke_path("\\TEST", &[]).is_err());
    assert!(log.lock().unwrap().seen.is_empty());
}

// ---- Names and methods ------------------------------------------------------------

#[test]
fn single_names_are_searched_upwards_and_paths_are_not() {
    let defs = [
        name("TOP", i(1)),
        device("DEVA", &[name("INA", i(2))]),
        scope("\\_SB", &[
            device("PCI0", &[
                method("GETT", 0, &[ret(n("TOP"))]),
                method("GETP", 0, &[ret(n("DEVA.INA"))]),
                method("GETU", 0, &[ret(n("^^^DEVA.INA"))]),
            ]),
        ]),
    ];
    let (mut m, _, ok) = machine(defs.concat(), 64);
    assert!(ok);
    assert_eq!(m.invoke_path("\\_SB.PCI0.GETT", &[]).unwrap(), int(1));
    assert!(m.invoke_path("\\_SB.PCI0.GETP", &[]).is_err());
    assert_eq!(m.invoke_path("\\_SB.PCI0.GETU", &[]).unwrap(), int(2));
}

#[test]
fn arguments_locals_and_recursion() {
    // SUM(n) = n == 0 ? 0 : n + SUM(n - 1)
    let sum = method("SUMM", 1, &[
        iff(op(&[0x92], &[arg(0)]), &[ret(i(0))]),
        ret(add(arg(0), op(&n("SUMM"), &[op(&[0x74], &[arg(0), i(1), none()])]))),
    ]);
    let (mut m, _, ok) = machine(sum, 64);
    assert!(ok);
    assert_eq!(m.invoke_path("\\SUMM", &[10]).unwrap(), int(55));
    assert!(m.invoke_path("\\SUMM", &[100_000]).is_err());
    assert_eq!(m.invoke_path("\\SUMM", &[10]).unwrap(), int(55));
}

#[test]
fn a_failed_call_leaves_nothing_behind() {
    let code = cat(&[
        method("BAD", 0, &[name("TMP", i(1)), ret(n("NONE"))]),
        method("GOOD", 0, &[name("TMP", i(4)), ret(n("TMP"))]),
    ]);
    let (mut m, _, ok) = machine(code, 64);
    assert!(ok);
    for _ in 0..200 {
        assert!(m.invoke_path("\\BAD", &[]).is_err());
    }
    assert_eq!(m.invoke_path("\\GOOD", &[]).unwrap(), int(4));
    assert_eq!(m.invoke_path("\\GOOD", &[]).unwrap(), int(4));
}

/// A table as Load wants it: its length and its checksum are right.
fn sealed(code: &[u8]) -> Vec<u8> {
    let mut t = table(code);
    let n = t.len() as u32;
    t[4..8].copy_from_slice(&n.to_le_bytes());
    t[9] = 0;
    t[9] = t.iter().fold(0u8, |a, &b| a.wrapping_sub(b));
    t
}

fn mutex() -> Vec<u8> {
    op(&[0x5B, 0x01], &[n("MUTX"), vec![0]])
}
fn event() -> Vec<u8> {
    op(&[0x5B, 0x02], &[n("EVNT")])
}
fn acquire(m: &str) -> Vec<u8> {
    op(&[0x5B, 0x23], &[n(m), vec![0xFF, 0xFF]])
}
fn release(m: &str) -> Vec<u8> {
    op(&[0x5B, 0x27], &[n(m)])
}

#[test]
fn acquire_and_wait_have_a_value() {
    // 20.2.5.4 lists DefAcquire and DefWait as expressions; both are False when they got what they wanted.
    let v = run(&[mutex()], &[iff(op(&[0x93], &[acquire("MUTX"), i(0)]), &[release("MUTX"), ret(i(1))]), ret(i(2))]);
    assert_eq!(v, int(1));
    let wait = || op(&[0x5B, 0x25], &[n("EVNT"), i(10)]);
    let signal = || op(&[0x5B, 0x24], &[n("EVNT")]);
    // Two signals, three waits: the third has timed out. Reset takes a signal away.
    let defs = [event(), name("OUT", package(4, &[]))];
    let put = |k: u64| store(wait(), index(n("OUT"), i(k)));
    let v = run(&defs, &[signal(), signal(), put(0), put(1), put(2), signal(), op(&[0x5B, 0x26], &[n("EVNT")]), put(3), ret(n("OUT"))]);
    let Value::Package(out) = v else { panic!("{v:?}") };
    let timed_out: Vec<bool> = out.into_iter().map(truth).collect();
    assert_eq!(timed_out, [false, false, true, true]);
}

#[test]
fn a_method_may_take_a_mutex_its_caller_holds() {
    let inner = method("INNR", 0, &[iff(acquire("MUTX"), &[ret(i(0))]), release("MUTX"), ret(i(5))]);
    let v = run(&[mutex(), inner], &[acquire("MUTX"), store(n("INNR"), local(0)), release("MUTX"), ret(local(0))]);
    assert_eq!(v, int(5));
}

#[test]
fn stall_sleep_and_timer() {
    let stall = |us| op(&[0x5B, 0x21], &[us]);
    let body = [stall(arg(0)), op(&[0x5B, 0x22], &[i(3)]), ret(op(&[0x5B, 0x33], &[]))];
    let (mut m, log, ok) = machine(method("TEST", 1, &body), 64);
    assert!(ok);
    log.lock().unwrap().timer = 1_000_000; // a millisecond is 10,000 ticks of 100 ns (19.6.134)
    assert_eq!(m.invoke_path("\\TEST", &[7]).unwrap(), int(10_000));
    let l = log.lock().unwrap();
    assert_eq!((&l.stalls[..], &l.sleeps[..]), (&[7][..], &[3][..]));
    // One evaluation stalls for a millisecond at most, and the next one starts afresh.
    let body = [stall(i(250)), stall(i(250)), stall(i(250)), stall(i(250)), iff(arg(0), &[stall(i(1))]), ret(i(1))];
    let (mut m, _, _) = machine(method("TEST", 1, &body), 64);
    assert!(m.invoke_path("\\TEST", &[0]).is_ok());
    assert!(m.invoke_path("\\TEST", &[1]).is_err());
    assert!(m.invoke_path("\\TEST", &[0]).is_ok());
}

#[test]
fn a_sleep_that_cannot_be_made_ends_the_method() {
    // Going on at once would break the order a device needs.
    let body = [op(&[0x5B, 0x22], &[i(20)]), store(i(1), n("DONE")), ret(i(1))];
    let mut m = Interpreter::new(Box::new(crate::aml::NoHost), 64, Limits::default());
    m.load(&table(&cat(&[name("DONE", i(0)), method("TEST", 0, &body)]))).unwrap();
    assert!(m.invoke_path("\\TEST", &[]).is_err());
    assert_eq!(m.eval_path("\\DONE").unwrap(), int(0));
}

#[test]
fn a_method_loads_a_table() {
    let mut inner = sealed(&cat(&[name("\\NEWN", i(9)), scope("\\_SB", &[name("DEEP", i(8))])]));
    let body = [store(op(&[0x5B, 0x20], &[n("TBUF"), local(0)]), local(1)), ret(op(&[0x7B], &[local(0), local(1), none()]))];
    let load = |t: &[u8]| {
        let (mut m, _, _) = machine(cat(&[name("TBUF", buffer(t.len() as u64, t)), method("TEST", 0, &body)]), 64);
        let v = m.invoke_path("\\TEST", &[]).unwrap();
        (truth(v), m.eval_path("\\NEWN").ok(), m.eval_path("\\_SB.DEEP").ok())
    };
    assert_eq!(load(&inner), (true, Some(int(9)), Some(int(8))));
    inner[20] ^= 1; // the checksum is wrong now
    assert_eq!(load(&inner), (false, None, None));
    // LoadTable takes six operands and finds nothing.
    let none_found = op(&[0x5B, 0x1F], &[s("OEM1"), s("A"), s("B"), s("\\_SB"), s("C"), i(0)]);
    assert_eq!(run(&[], &[store(none_found, local(0)), ret(local(0))]), int(0));
}

#[test]
fn a_table_that_loads_itself_comes_to_an_end() {
    on_a_small_stack(|| {
        // TEST loads a table whose code calls TEST; and a loop that loads does not get a new budget each time round.
        let call = sealed(&n("\\TEST"));
        let load = || op(&[0x5B, 0x20], &[n("\\TBUF"), none()]);
        let mut m = Interpreter::new(bench(), 64, quick());
        m.load(&table(&cat(&[name("TBUF", buffer(call.len() as u64, &call)), method("TEST", 0, &[load()])]))).unwrap();
        assert!(m.invoke_path("\\TEST", &[]).is_err());
        let small = sealed(&name("\\XXXX", i(1)));
        let mut m = Interpreter::new(bench(), 64, quick());
        m.load(&table(&cat(&[name("TBUF", buffer(small.len() as u64, &small)), method("TEST", 0, &[whil(i(1), &[load()])])]))).unwrap();
        assert!(m.invoke_path("\\TEST", &[]).is_err());
    });
}

#[test]
fn the_load_goes_on_right_after_a_bad_term() {
    let no = || n("\\NONE.NONE");
    let bad = [
        op(&[0x06], &[no(), n("\\NONE.ABCD")]),
        name("\\NONE.ABCD", s("TEXT")),
        op(&[0x5B, 0x01], &[no(), vec![3]]),
        op(&[0x5B, 0x02], &[no()]),
        region("\\NONE.ABCD", 0, 0x1234, 0x4142),
        op(&[0x5B, 0x88], &[no(), s("SIGN"), s("OEM"), s("TABL")]),
        op(&[0x8A], &[no(), i(0x41), n("FLDA")]),
        op(&[0x5B, 0x13], &[no(), i(0x41), i(0x4242), n("FLDA")]),
        store(s("TEXT"), no()),
        store(add(no(), i(0x5F5F_5F5F)), local(0)),
        op(&[0x78], &[no(), i(2), none(), local(0)]),
        op(&[0x89], &[no(), vec![1], i(0x41), vec![0], i(0), i(0)]),
        op(&[0x9E], &[no(), i(1), i(0x41), none()]),
        op(&[0x86], &[no(), i(0x41)]),
        op(&[0x5B, 0x20], &[no(), local(0)]),
        acquire("\\NONE.NONE"),
        op(&[0x5B, 0x25], &[no(), i(0x41)]),
        op(&[0x5B, 0x32], &[vec![1], vec![0x41, 0x42, 0x43, 0x44], i(0x41)]),
        iff(no(), &[store(i(1), no())]),
    ];
    for (k, term) in bad.into_iter().enumerate() {
        let (mut m, _, _) = machine(cat(&[term, name("AFTR", i(7))]), 64);
        let errors: Vec<String> = m.load_errors().iter().map(|(at, e)| format!("{at}: {e:?}")).collect();
        assert_eq!(errors.len(), 1, "term {k}: {errors:?}");
        assert_eq!(m.eval_path("\\AFTR").unwrap(), int(7), "term {k}");
        assert!(m.eval_path("\\FLDA").is_err(), "term {k}");
    }
}

#[test]
fn a_package_of_ten() {
    // NumElements and MatchOpcode are ByteData, one raw byte (20.2.5.4): the count ten looks like a BytePrefix.
    let ten = package(10, &(20..30).map(i).collect::<Vec<_>>());
    assert_eq!(eval(ten.clone()), Value::Package((20..30).map(int).collect()));
    assert_eq!(eval(op(&[0x89], &[ten, vec![5], i(26), vec![0], i(0), i(0)])), int(7));
}

#[test]
fn the_names_every_table_may_use() {
    for nm in ["\\_GPE", "\\_PR", "\\_SB", "\\_SI", "\\_TZ", "\\_GL", "\\_REV", "\\_OSI", "\\_OS"] {
        assert!(truth(eval(op(&[0x5B, 0x12], &[n(nm), none()]))), "{nm}");
    }
    assert_eq!(eval(n("\\_REV")), int(2));
    for (what, yes) in [("Windows 2009", true), ("Windows 2015", true), ("Windows 2099", false), ("No Such Thing", false)] {
        assert_eq!(truth(eval(op(&n("\\_OSI"), &[s(what)]))), yes, "{what}");
    }
}

#[test]
fn a_table_brings_its_own_pts_and_events() {
    let defs = [
        name("LAST", i(0)),
        method("\\_PTS", 1, &[store(arg(0), n("\\LAST"))]),
        scope("\\_GPE", &[method("_L01", 0, &[ret(i(0x61))])]),
    ];
    let (mut m, _, ok) = machine(cat(&defs), 64);
    assert!(ok);
    m.invoke_path("\\_PTS", &[5]).unwrap();
    assert_eq!(m.eval_path("\\LAST").unwrap(), int(5));
    assert_eq!(m.eval_path("\\_GPE._L01").unwrap(), int(0x61));
}

#[test]
fn processors_still_have_children() {
    // The old Processor object: PkgLength NameString ProcID PblkAddr PblkLen TermList.
    let cpu = op(&[0x5B, 0x83], &[pk(cat(&[
        n("CPU0"), vec![1], vec![0, 0, 0, 0], vec![0],
        name("_STA", i(0xF)),
    ]))]);
    let v = run(&[scope("\\_PR", &[cpu])], &[ret(n("\\_PR.CPU0._STA"))]);
    assert_eq!(v, int(0xF));
}

#[test]
fn one_bad_piece_does_not_lose_the_rest_of_the_table() {
    let code = cat(&[
        iff(i(1), &[store(i(1), n("NONE"))]),
        field("NONE", 1, &[unit("FLD", 8)]),
        device("DEV", &[store(i(1), n("NONE")), name("LOST", i(1))]),
        name("AFTR", i(7)),
    ]);
    let (mut m, _, _) = machine(code, 64);
    assert_eq!(m.eval_path("\\AFTR").unwrap(), int(7));
}

// ---- Bad tables ----------------------------------------------------------------------

/// The stack a command has in the kernel is small; a debug build's frames are
/// several times larger than a release build's, so 1 MiB here stands for it.
fn on_a_small_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(1 << 20).spawn(f).unwrap().join().expect("panicked");
}

#[test]
fn nesting_without_end_is_an_error() {
    on_a_small_stack(|| {
        for lead in [&[0x92u8][..], &[0x83], &[0x71], &[0xA4], &[0x88], &[0x73], &[0x5B, 0x12], &[0x87]] {
            let deep: Vec<u8> = lead.iter().copied().cycle().take(60_000).collect();
            let (mut m, _, _) = machine(method("TEST", 0, &[ret(deep)]), 64);
            assert!(m.invoke_path("\\TEST", &[]).is_err(), "{lead:02x?}");
        }
        for o in [&[0x10u8][..], &[0xA0], &[0xA2], &[0x12], &[0x11], &[0x5B, 0x82]] {
            let mut t = vec![1];
            for _ in 0..3000 {
                let head = match o[0] {
                    0x10 | 0x5B => n("\\_SB"),
                    0x12 => vec![1],
                    0x11 => vec![],
                    _ => vec![1],
                };
                t = op(o, &[pk(cat(&[head, t]))]);
            }
            let (mut m, _, _) = machine(cat(&[t.clone(), method("TEST", 0, &[t])]), 64);
            let _ = m.invoke_path("\\TEST", &[]);
        }
    });
}

#[test]
fn memory_has_a_limit() {
    for body in [
        ret(buffer(0xFFFF_FFFF, &[])),
        cat(&[
            store(s("ABCDEFGH"), local(0)),
            whil(i(1), &[op(&[0x73], &[local(0), local(0), local(0)])]),
        ]),
        ret(op(&[0x13], &[pk(cat(&[i(0xFFFF_FFFF)]))])),
    ] {
        let (mut m, _, ok) = machine(method("TEST", 0, &[body]), 64);
        assert!(ok);
        assert!(m.invoke_path("\\TEST", &[]).is_err());
    }
}

#[test]
fn a_loop_without_end_is_an_error() {
    let (mut m, _, ok) = machine(method("TEST", 0, &[whil(i(1), &[vec![0xA3]])]), 64);
    assert!(ok);
    assert!(m.invoke_path("\\TEST", &[]).is_err());
}

/// A table with one of nearly everything, for the damage test.
fn good_table() -> Vec<u8> {
    cat(&[
        region("REG", 0, 0x100, 0x20),
        field("REG", 3, &[unit("AAA", 8), skip(20), unit("BBB", 12), vec![1, 2, 0], unit("CCC", 64)]),
        region("PRT", 1, 0x70, 2),
        field("PRT", 1, &[unit("INDX", 8), unit("DATA", 8)]),
        op(&[0x5B, 0x86], &[pk(cat(&[n("INDX"), n("DATA"), vec![1], skip(80), unit("REGA", 8)]))]),
        op(&[0x5B, 0x01], &[n("MUTX"), vec![0]]),
        name("BUF", buffer(16, &[1, 2, 3, 4])),
        op(&[0x8A], &[n("BUF"), i(2), n("DWD")]),
        name("PKG", package(4, &[i(1), s("text"), package(2, &[i(2), n("\\BUF")]), i(3)])),
        scope("\\_SB", &[device("PCI0", &[
            name("_HID", s("PNP0A08")),
            method("_STA", 0, &[iff(n("AAA"), &[ret(i(0xF))]), els(&[ret(i(0))])]),
        ])]),
        op(&[0x5B, 0x85], &[pk(cat(&[n("\\_TZ.THRM"), method("_TMP", 0, &[ret(add(n("REGA"), i(0xAAC)))])]))]),
        method("LOOP", 1, &[
            store(i(0), local(0)),
            whil(op(&[0x95], &[local(0), arg(0)]), &[
                store(local(0), index(n("BUF"), op(&[0x7B], &[local(0), i(15), none()]))),
                op(&[0x75], &[local(0)]),
            ]),
            ret(op(&[0x73], &[n("BUF"), s("end"), none()])),
        ]),
        event(),
        method("SYNC", 0, &[
            iff(acquire("MUTX"), &[ret(i(0))]),
            op(&[0x5B, 0x24], &[n("EVNT")]),
            store(op(&[0x5B, 0x25], &[n("EVNT"), i(5)]), local(0)),
            op(&[0x5B, 0x21], &[i(20)]),
            op(&[0x5B, 0x22], &[i(1)]),
            release("MUTX"),
            ret(op(&[0x5B, 0x33], &[])),
        ]),
        name("TBUF", buffer(60, &sealed(&name("\\XTRA", i(1))))),
        method("MORE", 0, &[ret(op(&[0x5B, 0x20], &[n("TBUF"), local(0)]))]),
    ])
}

/// Forty of them under one device each: about the size of a real machine's table.
fn big_table() -> Vec<u8> {
    let good = good_table();
    let devices: Vec<Vec<u8>> = (0..48).map(|k| device(&format!("DV{k:02}"), &[good.clone()])).collect();
    scope("\\_SB", &devices)
}

/// `good` with one to four pieces of damage.
fn damaged(good: &[u8], d: &mut Dice) -> Vec<u8> {
    let mut t = good.to_vec();
    for _ in 0..1 + d.next() % 4 {
        let at = (d.next() % t.len().max(1) as u64) as usize;
        match d.next() % 5 {
            _ if t.is_empty() => break,
            0 => t[at] = d.next() as u8,
            1 => t[at] ^= 1 << (d.next() % 8),
            2 => {
                t.remove(at);
            }
            3 => t.insert(at, d.next() as u8),
            _ => t.truncate(at.max(1)),
        }
    }
    t
}

fn poke_everything(m: &mut Interpreter) {
    for p in ["\\_SB.PCI0._STA", "\\_TZ.THRM._TMP", "\\PKG", "\\DWD", "\\CCC", "\\REGA", "\\TEST", "\\SYNC", "\\MORE", "\\_SB.DV07.SYNC", "\\_SB.DV39.MORE", "\\_SB.DV39.PKG"] {
        let _ = m.eval_path(p);
    }
    let _ = m.invoke_path("\\LOOP", &[20]);
}

struct Dice(u64);
impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn quick() -> Limits {
    Limits { max_iterations: 2_000, ..Limits::default() }
}

fn bench() -> Box<Bench> {
    Box::new(Bench(Arc::new(Mutex::new(Log { mem: vec![1; 4096], io: vec![0; 4096], seen: Vec::new(), ..Default::default() }))))
}

#[test]
fn the_good_table_is_good() {
    let (mut m, _, ok) = machine(good_table(), 64);
    assert!(ok);
    assert_eq!(m.eval_path("\\_SB.PCI0._HID").unwrap(), text("PNP0A08"));
    assert_eq!(m.eval_path("\\_TZ.THRM._TMP").unwrap(), int(0x0B + 0xAAC));
    assert!(m.invoke_path("\\LOOP", &[20]).is_ok());
}

#[test]
fn a_hundred_thousand_random_tables() {
    on_a_small_stack(|| {
        let mut d = Dice(0x9E37_79B9_7F4A_7C15);
        for _ in 0..100_000 {
            let len = (d.next() % 200) as usize;
            let code: Vec<u8> = (0..len).map(|_| d.next() as u8).collect();
            let mut m = Interpreter::new(bench(), 64, quick());
            let _ = m.load(&table(&code));
            let mut m = Interpreter::new(bench(), 64, quick());
            let _ = m.load(&table(&method("TEST", 0, &[code])));
            let _ = m.invoke_path("\\TEST", &[]);
        }
    });
}

#[test]
fn a_hundred_thousand_damaged_tables() {
    on_a_small_stack(|| {
        let good = good_table();
        let mut d = Dice(0xD1B5_4A32_D192_ED03);
        for round in 0..100_000u64 {
            let t = damaged(&good, &mut d);
            let bits = if round % 8 == 0 { 32 } else { 64 };
            let mut m = Interpreter::new(bench(), bits, quick());
            let _ = m.load(&table(&t));
            poke_everything(&mut m);
        }
    });
}

#[test]
fn ten_thousand_damaged_tables_of_a_real_size() {
    on_a_small_stack(|| {
        let good = big_table();
        assert!(good.len() > 16 << 10, "{}", good.len());
        let mut d = Dice(0xA076_1D64_78BD_642F);
        let mut longest = core::time::Duration::ZERO;
        for _ in 0..10_000 {
            let t = damaged(&good, &mut d);
            let began = std::time::Instant::now();
            let mut m = Interpreter::new(bench(), 64, quick());
            let _ = m.load(&table(&t));
            poke_everything(&mut m);
            longest = longest.max(began.elapsed());
        }
        println!("longest {longest:?}");
        assert!(longest < core::time::Duration::from_secs(1), "{longest:?}");
    });
}

/// The whole test program may use one gigabyte. On 17 Dec a run of these tests took
/// 278 GB in seven minutes and brought the Mac to a stop: the interpreter let a table
/// make objects without end. That is a finding, not a reason to raise the number. The
/// interpreter needs a budget for the bytes of all living objects (one megabyte is
/// plenty for a real machine), checked wherever an object is made or grows.
struct Capped;
static IN_USE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
const MOST: usize = 1 << 30;

#[global_allocator]
static CAPPED: Capped = Capped;

unsafe impl std::alloc::GlobalAlloc for Capped {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        use core::sync::atomic::Ordering::Relaxed;
        let before = IN_USE.fetch_add(l.size(), Relaxed);
        if before <= MOST && before + l.size() > MOST {
            // Straight to the terminal: the test runner keeps what eprintln! says to
            // itself, and nobody would read it after the abort.
            let _ = std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!(
                    "\nOUT OF BUDGET: test {:?} made the program use more than 1 GB. The interpreter needs a limit on the bytes of all living objects; see the end of accept.rs.\n",
                    std::thread::current().name()
                ),
            );
            std::process::abort();
        }
        unsafe { std::alloc::System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        IN_USE.fetch_sub(l.size(), core::sync::atomic::Ordering::Relaxed);
        unsafe { std::alloc::System.dealloc(p, l) }
    }
}
