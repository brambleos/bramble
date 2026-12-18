//! The wire, byte by byte. Every message in this file is laid out by hand from the figure in the
//! section named beside it, because input built with the encoder under test proves only that the
//! two halves of one file agree with each other. The checksum is the one field a test cannot
//! write by hand and is filled in over the bytes as they stand.
//!
//! This is the set the review of 17 Dec asked for: the shapes the first pass got wrong.

use crate::net::mcast::*;
use crate::net::udp::{Join, Ports, Want};
use crate::net::{Ip, Ip6};

// The address of the router on the other end of the link in these tests, and the host
// whose report comes back to us from a bridge: never the address of this interface.
const OTHER: Ip = [192, 168, 77, 9];

const LL: Ip6 = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x0a, 0x5e, 0xff, 0xfe, 0, 0, 0, 1];
const HERE: Src = Src { v4: Some([10, 0, 0, 2]), ll: Some(LL) };
const NO_V6: Src = Src { v4: Some([10, 0, 0, 2]), ll: None };

fn g4(a: u8, b: u8) -> Ip6 {
    crate::net::ipv6::mapped([239, a, b, 3])
}

fn g6(b: u8) -> Ip6 {
    [0xff, 0x1e, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, b]
}

fn v4g(a: u8, b: u8, c: u8, d: u8) -> Ip6 {
    crate::net::ipv6::mapped([a, b, c, d])
}

/// The IGMP checksum, over the message alone with the field itself zero, and never sent as zero
/// (RFC 1112 §4).
fn ck(msg: &mut [u8]) {
    msg[2] = 0;
    msg[3] = 0;
    let c = igmp_sum(msg);
    let c = if c == 0 { 0xffff } else { c }.to_be_bytes();
    msg[2] = c[0];
    msg[3] = c[1];
}

fn talk(t: &Talk) -> Vec<u8> {
    match t {
        Talk::Four { msg, .. } | Talk::Six { msg, .. } => msg.clone(),
    }
}

fn query(i: In) -> Query {
    match i {
        In::Query(q) => q,
        o => panic!("not a query: {o:?}"),
    }
}

fn heard(i: In) -> Vec<Ip6> {
    match i {
        In::Heard(v) => v,
        o => panic!("not a report: {o:?}"),
    }
}

/// An IGMPv1 or IGMPv2 query: eight bytes (RFC 1112 §4, RFC 2236 §2).
fn q4(version: u8, code: u8, group: Option<Ip>) -> Vec<u8> {
    let mut m = vec![IGMP_QUERY, code, 0, 0, 0, 0, 0, 0];
    if let Some(g) = group {
        m[4..8].copy_from_slice(&g);
    }
    ck(&mut m);
    debug_assert_eq!(m.len(), 8);
    let _ = version;
    m
}

// ------------------------------------------------------------------ what a query is made of

#[test]
fn a_version_1_query_is_believed_without_a_router_alert() {
    // RFC 1112 §4 and Appendix I: a version 1 query is eight bytes with the code zero and no
    // option of any kind on it, the option being younger than the protocol. RFC 2236 §4 is the
    // text that reads its zero delay as ten seconds.
    let m = q4(1, 0, None);
    let q = query(hear4(1, [224, 0, 0, 1], false, OTHER, false, &m).expect("a version 1 query with nothing on it"));
    assert_eq!((q.version, q.group, q.max_us), (1, None, 10_000_000), "RFC 1112 §4, RFC 2236 §4");
}

#[test]
fn a_query_of_version_two_or_three_without_the_option_is_ignored() {
    // RFC 3376 §9.1 and RFC 2236 §2: a querier of these versions must put the option on, and a
    // query without it is not acted on.
    let m = q4(2, 100, None);
    assert_eq!(hear4(1, [224, 0, 0, 1], false, OTHER, false, &m), None, "RFC 3376 §9.1");
    assert_eq!(query(hear4(1, [224, 0, 0, 1], true, OTHER, false, &m).unwrap()).version, 2, "code 100 in an eight-byte query");

    // RFC 3376 §4.1: twelve bytes, byte 8 the reserved field with the S flag, byte 9 the Query
    // Interval Code, bytes 10 and 11 the source count.
    let mut m = vec![IGMP_QUERY, 100, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    ck(&mut m);
    assert_eq!(hear4(1, [224, 0, 0, 1], false, OTHER, false, &m), None, "the same test on a version 3 query");
    let q = query(hear4(1, [224, 0, 0, 1], true, OTHER, false, &m).unwrap());
    assert_eq!((q.version, q.max_us, q.sources), (3, 10_000_000, false), "RFC 3376 §4.1.1");
    assert_eq!(hear4(1, [239, 1, 2, 3], true, OTHER, false, &m), None, "a general query comes to all-systems (RFC 3376 §4.1.12)");
}

#[test]
fn a_query_with_sources_is_measured_four_bytes_a_source_in_one_family_sixteen_in_the_other() {
    // RFC 3376 §4.1: twelve bytes and four per source, and §4.1.10 allows data after the last one
    // which a reader walks past rather than refusing the query over.
    let mut m = vec![IGMP_QUERY, 100, 0, 0, 239, 1, 2, 3, 0, 0, 0, 1, 203, 0, 113, 1];
    ck(&mut m);
    let q = query(hear4(1, [239, 1, 2, 3], true, OTHER, false, &m).expect("twelve bytes and one source (RFC 3376 §4.1.8)"));
    assert_eq!((q.version, q.sources, q.group), (3, true, Some(g4(1, 2))));
    let mut more = m.clone();
    more.extend_from_slice(&[0, 0, 0, 0]);
    ck(&mut more);
    assert!(hear4(1, [239, 1, 2, 3], true, OTHER, false, &more).is_some(), "RFC 3376 §4.1.10: what follows the sources is theirs to ignore");
    assert_eq!(hear4(1, [239, 1, 2, 3], true, OTHER, false, &m[..15]), None, "a source cut in half is not a query");

    // RFC 3810 §5.1: twenty-eight bytes and sixteen per source, §5.1.12 the same allowance after.
    let mut m = vec![MLD_QUERY, 0, 0, 0, 0x0f, 0xa0, 0, 0];
    m.extend_from_slice(&[0u8; 16]);
    m.extend_from_slice(&[0, 0, 0, 2]);
    assert_eq!(hear6(1, true, &LL, &MLD_ROUTERS6, false, &m), None, "twenty-eight bytes claiming two sources");
    m.extend_from_slice(&LL);
    m.extend_from_slice(&LL);
    assert_eq!(m.len(), 60, "28 + 16 * 2 (RFC 3810 §5.1)");
    assert_eq!(hear6(1, true, &LL, &MLD_ROUTERS6, false, &m), None, "a general query to the listeners address of a Report (RFC 3810 §6.2, §9.3)");
    let q = query(hear6(1, true, &LL, &ALL_NODES6, false, &m).expect("a general MLDv2 query with two sources (RFC 3810 §5.1)"));
    assert_eq!((q.version, q.sources, q.group), (2, true, None));
    let mut more = m.clone();
    more.extend_from_slice(&[0; 8]);
    assert!(hear6(1, true, &LL, &ALL_NODES6, false, &more).is_some(), "RFC 3810 §5.1.12: bytes after the last source are walked past");
}

#[test]
fn an_mldv1_query_delays_in_milliseconds() {
    // RFC 2710 §3.4: the Maximum Response Delay field counts milliseconds. RFC 2236 §2.2 counts
    // tenths of a second, and the two documents are not speaking about the same field.
    let mut m = vec![MLD_QUERY, 0, 0, 0, 0, 100, 0, 0];
    m.extend_from_slice(&g6(4));
    let q = query(hear6(1, true, &LL, &g6(4), false, &m).expect("a 24-byte MLDv1 query (RFC 2710 §3)"));
    assert_eq!((q.version, q.max_us), (1, 100_000), "the field of 100 means 100 ms, not 10 s (RFC 2710 §3.4)");
    m[4] = 0x01;
    m[5] = 0xf4;
    ck_6(&mut m, &LL, &g6(4));
    assert_eq!(query(hear6(1, true, &LL, &g6(4), false, &m).unwrap()).max_us, 500_000, "500 is half a second");
    m[4] = 0;
    m[5] = 0;
    ck_6(&mut m, &LL, &g6(4));
    assert_eq!(query(hear6(1, true, &LL, &g6(4), false, &m).unwrap()).max_us, 0, "and a zero is no delay at all (RFC 2710 §4)");
}

/// The ICMPv6 checksum over the pseudo-header, which the MLD reader leaves to its caller.
fn ck_6(m: &mut [u8], src: &Ip6, dst: &Ip6) {
    m[2] = 0;
    m[3] = 0;
    let mut acc: u32 = (m.len() as u32) + 58;
    for w in src.chunks(2).chain(dst.chunks(2)) {
        acc += u32::from(u16::from_be_bytes([w[0], w[1]]));
    }
    for w in m.chunks(2) {
        acc += u32::from(u16::from_be_bytes([w[0], w.get(1).copied().unwrap_or(0)]));
    }
    while acc > 0xffff {
        acc = (acc & 0xffff) + (acc >> 16);
    }
    let c = (!acc as u16).to_be_bytes();
    m[2] = c[0];
    m[3] = c[1];
}

#[test]
fn an_mldv2_report_reads_its_count_before_its_address() {
    // RFC 3810 §5.2.4: one byte of record type, one of auxiliary length in four-byte words, two
    // of source count, then the address. Two records here, the second over two sources, and a
    // third with a word of auxiliary data after the address.
    let mut m = vec![MLD_V2_REPORT, 0, 0, 0, 0, 0, 0, 3];
    m.extend_from_slice(&[REC_MODE_IS_EX, 0, 0, 0]);
    m.extend_from_slice(&g6(4));
    m.extend_from_slice(&[REC_TO_EX, 0, 0, 2]);
    m.extend_from_slice(&g6(9));
    m.extend_from_slice(&LL);
    m.extend_from_slice(&[0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]);
    m.extend_from_slice(&[REC_TO_IN, 1, 0, 0]);
    m.extend_from_slice(&g6(11));
    m.extend_from_slice(&[7, 7, 7, 7]);
    ck_6(&mut m, &LL, &MLD_ROUTERS6);
    let got = match read_mld(&m, &MLD_ROUTERS6).expect("8 + 20 + 20 + 32 + 20 + 4 bytes of MLDv2 report") {
        Mld::Reports(_, v) => v,
        o => panic!("{o:?}"),
    };
    assert_eq!(got.len(), 3, "the auxiliary word is not a fourth record");
    assert_eq!(got[0].group, g6(4));
    assert_eq!(got[1].group, g6(9), "the address begins at the fourth byte of the record");
    assert_eq!(got[1].sources, 2, "and the count is at the second, not the sixth (RFC 3810 §5.2.3)");
    assert!(!got[1].leaving());
    assert_eq!(got[2].group, g6(11), "a record with auxiliary data still names its address");
    assert!(got[2].leaving(), "a change to include over no source is the end of a group (RFC 3810 §6.1)");
    let short = m[..28].to_vec();
    assert_eq!(read_mld(&short, &MLD_ROUTERS6), None, "a record cut short of its address");
}

#[test]
fn an_igmpv3_report_skips_the_auxiliary_words_it_is_given() {
    // RFC 3376 §4.2.4: type, auxiliary length, source count, group address, sources, and the
    // auxiliary data §4.2.10 allows. None of it is a reason to throw the message away.
    let mut m = vec![IGMP_V3_REPORT, 0, 0, 0, 0, 0, 0, 3];
    m.extend_from_slice(&[REC_TO_IN, 0, 0, 0, 239, 1, 2, 3]);
    m.extend_from_slice(&[REC_MODE_IS_EX, 1, 0, 0, 239, 5, 6, 7, 1, 2, 3, 4]);
    m.extend_from_slice(&[REC_TO_EX, 0, 0, 1, 239, 9, 9, 9, 203, 0, 113, 1]);
    ck(&mut m);
    let got = match read_igmp(&m).expect("8 + 8 + 12 + 12 bytes of IGMPv3 report") {
        Igmp::Reports(_, v) => v,
        o => panic!("{o:?}"),
    };
    assert_eq!(got.len(), 3, "the auxiliary word is data, not a record");
    assert!(got[0].leaving(), "RFC 3376 §4.2.12: a change to include over no source is an end");
    assert_eq!(got[1].group, [239, 5, 6, 7]);
    assert_eq!((got[2].kind, got[2].sources, got[2].leaving()), (REC_TO_EX, 1, false), "a change to exclude over one source is a join");
}

// --------------------------------------------------------------------- the versions we speak

#[test]
fn a_host_speaks_its_newest_version_until_an_older_querier_is_heard() {
    // RFC 3376 §7.2.1: IGMPv3 is the default, and the older form is only used while the timer of
    // that older querier runs. RFC 3810 §8.2.1 is the same for MLD.
    let m = Mcast::new();
    assert_eq!(m.version4(100), 3, "nothing heard yet (RFC 3376 §7.2.1)");
    assert_eq!(m.version6(100), 2, "nothing heard yet (RFC 3810 §8.2.1)");

    let mut m = Mcast::new();
    m.query(&Query { version: 2, group: None, max_us: 10_000_000, sources: false, ..Query::at(2, 10_000_000) }, 100, 0);
    assert_eq!(m.version4(200), 2);
    // The credit runs out; nothing clears it early.
    let runs_out = 100 + 2 * 125_000_000 + 10_000_000;
    assert_eq!(m.version4(runs_out - 1), 2, "still believed a moment before it ends");
    assert_eq!(m.version4(runs_out + 1), 3, "and IGMPv3 again (RFC 3376 §8.12)");

    let mut m = Mcast::new();
    m.query(&Query { version: 1, group: None, max_us: 10_000_000, sources: false, ..Query::at(1, 10_000_000) }, 100, 0);
    assert_eq!(m.version4(200), 1, "a version 1 query, whatever it asks about (RFC 3376 §7.2.1)");
    m.query(&Query { version: 3, group: None, max_us: 10_000_000, sources: false, ..Query::at(3, 10_000_000) }, 300, 0);
    assert_eq!(m.version4(400), 1, "a version 3 query does not clear the version 1 credit");
    m.query(&Query { version: 2, group: Some(g4(1, 2)), max_us: 10_000_000, ..Query::at(2, 10_000_000) }, 500, 0);
    assert_eq!(m.version4(600), 1, "and a version 2 group query does not set the version 2 credit either");
    m.query(&Query { version: 2, group: None, max_us: 10_000_000, sources: false, ..Query::at(2, 10_000_000) }, 700, 0);
    assert_eq!(m.version4(800), 1, "the older of the two still rules (RFC 3376 §7.2.1)");

    let mut m = Mcast::new();
    m.query6(&Query { version: 1, group: None, max_us: 10_000_000, sources: false, ..Query::at(1, 10_000_000) }, 100, 0);
    assert_eq!(m.version6(200), 1);
    m.query6(&Query { version: 2, group: None, max_us: 10_000_000, sources: false, ..Query::at(2, 10_000_000) }, 300, 0);
    assert_eq!(m.version6(400), 1, "an MLDv2 query does not clear the MLDv1 credit (RFC 3810 §8.2.1)");
}

#[test]
fn a_change_of_version_calls_back_what_was_waiting() {
    // RFC 3376 §7.2.1 and RFC 3810 §8.2.1: a host that changes compatibility mode cancels its
    // pending responses and retransmission timers, which are of the version it is leaving.
    let mut m = Mcast::new();
    m.join(&g4(1, 2), 10, 0).unwrap();
    m.tick(10, HERE); // the join report, owed a repeat under version 3
    m.query(&Query::at(2, 10_000_000), 11, 0);
    assert_eq!(m.tick(12, HERE).len(), 1, "the version 2 query called back the version 3 retransmission, and only the answer to it goes (RFC 3376 §7.2.1)");
    assert_eq!(m.wake(), 11 + 2 * 125_000_000 + 10_000_000, "and all that is owed after that is the credit the querier asked for (RFC 3376 §8.12)");
}

// ------------------------------------------------------------------------- answers and their delay

#[test]
fn the_report_of_a_join_is_repeated_once_in_either_modern_form() {
    // RFC 3376 §5.1 and RFC 3810 §9.2: an unsolicited report is sent, then repeated once inside
    // the Unsolicited Report Interval, in both version 3 and MLDv2. Neither older form has an
    // unsolicited report to repeat at all (RFC 2236 §3, RFC 2710 §5), and none of them repeats a
    // goodbye.
    let mut m = Mcast::new();
    m.join(&g6(4), 10, 5).unwrap();
    assert_eq!(m.tick(10, HERE).len(), 1, "MLDv2 reports a join");
    // REPEAT is the two seconds of RFC 3376 §8.11, and the draw is over the whole of it.
    let out = m.tick(10 + 2_000_000, HERE);
    assert_eq!(out.len(), 1, "and repeats it once, which is MLDv2 too (RFC 3810 §9.2)");
    assert_eq!(talk(&out[0])[0], 0x8f, "an MLD report, of version 2: {out:?}");
    assert!(m.tick(10 + 2_000_000 + 1, HERE).is_empty(), "once is the whole of it");
    let _ = m.release(&g6(4), 20 + 2_000_000, false);
    assert_eq!(m.tick(20 + 2_000_000, HERE).len(), 1, "the goodbye, which is owed once");
    assert!(m.tick(20 + 2_000_000 + 1, HERE).is_empty(), "and is never repeated");
}

#[test]
fn a_query_that_asks_for_an_immediate_answer_gets_one() {
    // RFC 3376 §4.1.1: a version 3 Max Response Code of zero is a Max Resp Time of zero. RFC 2710
    // §4 says the same of an MLDv1 query with a zero delay: "the timer is effectively set to
    // zero, and the action ... is performed immediately".
    for (v, _dst) in [(3u8, ALL_MCAST_ROUTERS), (2, [224, 0, 0, 1])] {
        let mut m = Mcast::new();
        m.join(&g4(1, 2), 10, 0).unwrap();
        let _ = m.tick(10, HERE);
        let _ = m.tick(17, HERE); // the report of the join and its repeat, out of the way
        m.query(&Query::at(v, 0), 100, 7);
        let out = m.tick(100, HERE);
        assert_eq!(out.len(), 1, "answered on the spot, version {v}");
        assert_eq!(talk(&out[0])[0], if v == 3 { IGMP_V3_REPORT } else { IGMP_V2_REPORT });
    }
    let mut m = Mcast::new();
    m.join(&g6(4), 10, 0).unwrap();
    let _ = m.tick(10, HERE);
    let _ = m.tick(17, HERE);
    m.query6(&Query::at(1, 0), 100, 7);
    assert_eq!(m.tick(100, HERE).len(), 1, "the same in MLDv1 (RFC 2710 §4)");
}

#[test]
fn the_delay_is_drawn_from_the_whole_interval_the_query_named() {
    // RFC 3376 §5.2 and RFC 2236 §3: a random value from the interval the query gave. A low draw
    // must be able to answer almost at once; a high one must not go past what was asked; and a
    // value over the local cap is capped, not obeyed.
    let mut m = Mcast::new();
    m.join(&g4(1, 2), 10, 0).unwrap();
    m.query(&Query { version: 2, group: None, max_us: 10_000_000, sources: false, ..Query::at(2, 10_000_000) }, 100, 0);
    assert_eq!(m.tick(101, HERE).len(), 1, "a draw of nothing answers on the next tick");

    let mut m = Mcast::new();
    m.join(&g4(1, 2), 10, 0).unwrap();
    m.query(&Query { version: 2, group: None, max_us: 10_000_000, sources: false, ..Query::at(2, 10_000_000) }, 100, u32::MAX);
    assert!(m.tick(100 + 10_000_000 + 1, HERE).len() == 1, "the whole ten seconds of it is available");

    for (ask, last) in [(2_000_000u64, 2_000_001u64), (10_000_000, 10_000_001), (60_000_000, 12_800_001)] {
        let mut m = Mcast::new();
        m.join(&g4(1, 2), 10, 0).unwrap();
        m.query(&Query { version: 2, group: None, max_us: ask, sources: false, ..Query::at(2, ask) }, 100, u32::MAX);
        assert!(m.tick(100 + last, HERE).len() == 1, "a query asking {ask} us is answered by {}", if ask > 12_800_000 { "the cap" } else { "itself" });
        assert!(m.tick(100 + last - 1, HERE).is_empty(), "and not one microsecond before that");
    }
}

#[test]
fn the_family_that_cannot_talk_is_the_one_that_waits() {
    // A report cannot go out with no address of its family to come from (RFC 3590 §3), and it
    // waits a second rather than being lost. That second belongs to the family that cannot speak:
    // an IPv6 group held with no IPv6 address must not set the IPv4 answers going again.
    let mut m = Mcast::new();
    m.join(&g4(1, 2), 10, 0).unwrap();
    m.join(&g6(4), 10, 0).unwrap();
    let out = m.tick(10, NO_V6);
    assert_eq!(out.len(), 1, "the group of the family that can speak is reported at once");
    assert_eq!(talk(&out[0])[0], IGMP_V3_REPORT);
    assert_eq!(m.tick(11, NO_V6).len(), 1, "and its one repeat is owed, which is IPv4 too");
    for at in [12, 1_000, 999_999, 1_000_005] {
        assert!(m.tick(at, NO_V6).is_empty(), "nothing goes out at {at}: the second IPv4 message was no debt, and the IPv6 wait is not the IPv4 timer's business");
    }
    let out = m.tick(1_000_010, HERE);
    assert_eq!(out.len(), 1, "the group that waited for an address is not lost");
    assert!(matches!(&out[0], Talk::Six { .. }));
}

// -------------------------------------------------------------------- the groups, and their words

#[test]
fn a_group_every_host_is_in_may_be_joined_and_is_never_reported() {
    // RFC 2236 §6 for 224.0.0.1, RFC 3810 §6.1 and RFC 2710 §5 for ff02::1 and for a scope under
    // link: no message is ever sent for them. A program may still ask to listen.
    let cases = [
        (v4g(224, 0, 0, 1), "224.0.0.1 (RFC 2236 §6)"),
        (ALL_NODES6, "ff02::1 (RFC 3810 §6.1)"),
        ([0xff, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1], "ff01::1, interface-local (RFC 3810 §6.1)"),
        ([0xff, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2], "ff01::2 (RFC 2710 §5)"),
        (MLD_ROUTERS6, "ff02::16, the address MLDv2 speaks to"),
    ];
    for (g, why) in cases {
        let mut m = Mcast::new();
        assert!(joinable(&g), "{why} may be joined");
        assert!(!reportable(&g), "{why} is never reported");
        assert_eq!(m.join(&g, 10, 0), Ok(()), "{why} takes a join quietly");
        assert_eq!(m.count(), 1, "{why} is listened to");
        assert!(m.member(&g), "{why} is in the receive filter");
        assert!(m.tick(11, HERE).is_empty(), "{why} puts nothing on the wire when it is joined");
        let _ = m.release(&g, 12, false);
        assert_eq!(m.count(), 0, "{why} lets go again");
        assert!(m.tick(13, HERE).is_empty(), "{why} puts nothing on the wire when it is left");
    }
    // All-routers and the version 3 router address are groups like any other.
    assert!(joinable(&ALL_ROUTERS6) && reportable(&ALL_ROUTERS6), "ff02::2 is joinable and reported");
    assert!(joinable(&v4g(224, 0, 0, 22)) && reportable(&v4g(224, 0, 0, 22)), "224.0.0.22 likewise");
    assert!(joinable(&v4g(232, 1, 2, 3)) && reportable(&v4g(232, 1, 2, 3)), "and a source-specific block address");
    assert!(!joinable(&v4g(224, 0, 0, 0)), "224.0.0.0 is not a group (RFC 1112 §4)");
    assert!(!joinable(&[0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]), "nor a scope of zero");
    assert!(!joinable(&crate::net::ipv6::mapped([10, 0, 0, 1])), "and a unicast address is not a join");
}

#[test]
fn a_group_of_the_link_local_block_is_left_like_any_other() {
    // The old refusal to say a Leave for 224.0.0.0/24 is gone: we did report the group, so the
    // end of it is ours to say (RFC 2236 §3, §6).
    let mut m = Mcast::new();
    let mdns = v4g(224, 0, 0, 251);
    m.join(&mdns, 10, 0).unwrap();
    assert_eq!(m.tick(10, HERE).len(), 1, "joined, so reported");
    let _ = m.tick(2_000_011, HERE);
    let _ = m.release(&mdns, 20, false);
    let out = m.tick(20, HERE);
    assert_eq!(out.len(), 1, "left, so said");
    assert_eq!(talk(&out[0])[0], IGMP_V3_REPORT, "in the form of a querier nobody has been heard of, which is version 3 (RFC 3376 §7.2.1)");
    assert_eq!(dst4(&out[0]), ALL_MCAST_ROUTERS);
}

fn dst4(t: &Talk) -> Ip {
    match t {
        Talk::Four { dst, .. } => *dst,
        o => panic!("not IPv4: {o:?}"),
    }
}

#[test]
fn where_the_version_has_no_suppression_a_leave_is_always_said() {
    // RFC 3376 §5.1 and RFC 3810 §6.1: a version 3 or MLDv2 host reports every change of state,
    // and has no message that could mean "somebody else may still be listening"; suppression is
    // a thing of the older versions (RFC 3376 §A.2).
    let mut m = Mcast::new();
    m.query(&Query::at(2, 10_000_000), 5, 0); // a version 2 querier, so that suppression is on
    m.join(&g4(1, 2), 10, 0).unwrap();
    m.tick(10, HERE);
    let mut r = vec![IGMP_V2_REPORT, 100, 0, 0, 239, 1, 2, 3];
    ck(&mut r);
    for g in heard(hear4(1, [239, 1, 2, 3], true, OTHER, false, &r).unwrap()) {
        m.reported(&g);
    }
    let _ = m.release(&g4(1, 2), 30, false);
    let out = m.tick(30, HERE);
    assert_eq!(out.len(), 0, "in version 2 the other host's report is the reason to keep quiet (RFC 2236 §6): {out:?}");

    let mut m = Mcast::new();
    m.join(&g4(1, 2), 10, 0).unwrap();
    m.tick(10, HERE);
    for g in heard(hear4(1, ALL_MCAST_ROUTERS, true, OTHER, false, &v3_report(&[g4(1, 2)])).unwrap()) {
        m.reported(&g);
    }
    let _ = m.release(&g4(1, 2), 30, false);
    let out = m.tick(30, HERE);
    assert_eq!(out.len(), 1, "a version 3 report from elsewhere buys nothing: the record goes (RFC 3376 §7.2.2)");
    assert_eq!(talk(&out[0])[0], IGMP_V3_REPORT);
}

fn v3_report(gs: &[Ip6]) -> Vec<u8> {
    let mut m = vec![IGMP_V3_REPORT, 0, 0, 0, 0, 0, 0, gs.len() as u8];
    for g in gs {
        m.extend_from_slice(&[REC_MODE_IS_EX, 0, 0, 0]);
        m.extend_from_slice(&crate::net::ipv6::v4(g).unwrap());
    }
    ck(&mut m);
    m
}

#[test]
fn a_report_from_another_host_is_for_one_group_only() {
    // RFC 2236 §6: hearing a version 1 or 2 Report stops the report we owe for the group it names,
    // and for nothing else.
    let mut m = Mcast::new();
    m.join(&g4(1, 2), 10, 0).unwrap();
    m.join(&g4(5, 6), 10, 0).unwrap();
    let _ = m.tick(10, HERE);
    let _ = m.tick(11, HERE);
    m.query(&Query::at(2, 10_000_000), 40, 0);
    let mut r = vec![IGMP_V2_REPORT, 100, 0, 0, 239, 1, 2, 3];
    ck(&mut r);
    assert_eq!(heard(hear4(1, [239, 1, 2, 3], true, OTHER, false, &r).unwrap()), vec![g4(1, 2)], "one group, the one it named");
    for g in heard(hear4(1, [239, 1, 2, 3], true, OTHER, false, &r).unwrap()) {
        m.reported(&g);
    }
    let out = m.tick(50, HERE);
    assert_eq!(out.len(), 1, "the other group is still owed its answer");
    assert_eq!(talk(&out[0])[4..8], [239, 5, 6, 3]);
}

#[test]
fn an_mldv1_report_silences_our_own_as_it_always_did() {
    let mut m = Mcast::new();
    m.join(&g6(4), 10, 0).unwrap();
    m.query6(&Query { version: 1, group: None, max_us: 10_000_000, sources: false, ..Query::at(1, 10_000_000) }, 20, 0);
    let mut r = vec![MLD_V1_REPORT, 0, 0, 0, 0, 0, 0, 0];
    r.extend_from_slice(&g6(4));
    ck_6(&mut r, &LL, &g6(4));
    assert_eq!(heard(hear6(1, true, &LL, &g6(4), false, &r).unwrap()), vec![g6(4)], "RFC 2710 §4, §5");
    m.reported(&g6(4));
    assert!(m.tick(30, HERE).is_empty(), "and we keep quiet about that group");
}

// ---------------------------------------------------------------------------- the bounds, and the checks

#[test]
fn the_lists_hold_forty_eight_groups_and_twenty_per_socket() {
    assert_eq!(GROUPS, 48, "the ceiling of one interface's list");
    assert_eq!(PER_SOCKET, 20, "the ceiling of one socket's list");
    let mut m = Mcast::new();
    for i in 1..=GROUPS as u8 {
        assert_eq!(m.join(&g6(i), 10, 0), Ok(()), "group {i}");
    }
    assert_eq!(m.join(&g6(200), 11, 0), Err(Why::Full), "one past the end is refused");
    assert_eq!(m.count(), GROUPS, "and nothing was lost to make room");

    let mut p = Ports::new();
    let id = p.open(5353, Want { addr: None, families: (true, false), share: false }, 0, 0).unwrap().1;
    for i in 1..=PER_SOCKET as u8 {
        assert!(p.get_mut(id).unwrap().hold(Join { group: g6(i), link: 1 }), "socket group {i}");
    }
    assert!(!p.get_mut(id).unwrap().hold(Join { group: g6(200), link: 1 }), "and the socket's own ceiling");
}

#[test]
fn a_message_is_checked_before_any_of_it_is_used() {
    // RFC 2710 §3.7, §4 and RFC 3810 §5.1, §6.2, with the source and destination tests of
    // RFC 3810 §7.1. The bytes of an MLDv1 query for one group, written out by hand.
    let mut q = vec![MLD_QUERY, 0, 0, 0, 0x0f, 0xa0, 0, 0];
    q.extend_from_slice(&g6(4));
    ck_6(&mut q, &LL, &g6(4));
    assert_eq!(hear6(2, true, &LL, &g6(4), false, &q), None, "hop limit 1 (RFC 2710 §3.7)");
    assert_eq!(hear6(1, false, &LL, &g6(4), false, &q), None, "the Router Alert option (RFC 3810 §7.1)");
    let global = [0xff, 0x02, 0, 0, 0, 0, 0, 0, 0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 1];
    assert_eq!(hear6(1, true, &global, &g6(4), false, &q), None, "a query from a global address (RFC 3810 §6.2)");
    let elsewhere = [0xff, 0x0e, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9];
    assert_eq!(hear6(1, true, &LL, &elsewhere, false, &q), None, "a query that came to a group it may not use");
    assert!(hear6(1, true, &LL, &g6(4), false, &q).is_some(), "and the same query, in order");
}


// ----------------------------------------------------------------------- the frames themselves

fn v6g(a: u8, b: u8, h: u8) -> Ip6 {
    let mut g = [0u8; 16];
    g[0] = a;
    g[1] = b;
    g[15] = h;
    g
}

#[test]
fn an_igmp_message_travels_in_a_header_of_its_own_making() {
    // RFC 1112 §4: protocol 2, TTL 1, and the checksum of the message over the message alone.
    // RFC 2113 §4: the Router Alert option asks a router to look at a message it would otherwise
    // send on, and it is type 148, length 4, value 0. RFC 2236 §4 and RFC 3376 §9.1 ask for it of
    // the versions that have it; RFC 1112 appendix I carries none for version 1.
    let me = [192, 168, 77, 2];
    let group = [239, 12, 34, 56];
    let msg = report4(group, 3, true, me);
    // Eight bytes of header and eight for a record that names no source, with nothing behind the
    // last of them (RFC 3376 §4.2, §4.2.12.1, §4.2.10: the auxiliary words are zero).
    assert_eq!(msg.len(), 16, "one group, one record, nothing else in the message");
    assert_eq!(&msg[4..8], &[0, 0, 0, 1], "two reserved bytes and the count of records");
    // The message here is the answer to a query, so the record is of the state the host is in
    // (RFC 3376 §4.2.12.1, §5.2); the report of a join, which is a change, is tested on the wire.
    assert_eq!(&msg[8..16], &[REC_MODE_IS_EX, 0, 0, 0, 239, 12, 34, 56], "type, no auxiliary words, no sources, the group as four bytes of IPv4");
    let p = packet4(me, ALL_MCAST_ROUTERS, 7, true, &msg);
    assert_eq!(p[0], 0x46, "version 4, twenty-four bytes of header");
    assert_eq!(p[8], 1, "one hop, and no further (RFC 1112 §4)");
    assert_eq!(p[9], 2, "the protocol of the message itself");
    assert_eq!(&p[12..16], &me, "from this machine");
    assert_eq!(&p[16..20], &[224, 0, 0, 22], "to the routers of version 3 (RFC 3376 §4.2.14)");
    assert_eq!(&p[20..24], &[148, 4, 0, 0], "the Router Alert option (RFC 2113 §4)");
    assert_eq!(u16::from_be_bytes([p[2], p[3]]) as usize, p.len(), "the length in the header is the packet");
    // The header's checksum covers the option too, so it is one sum over twenty-four bytes with
    // both of its own fields zero (RFC 1112 §4, RFC 2113 §4).
    let mut h = p[..24].to_vec();
    h[10] = 0;
    h[11] = 0;
    let c = igmp_sum(&h).to_be_bytes();
    assert_eq!(&[p[10], p[11]], &[c[0], c[1]], "one sum over the whole header, option included");
    assert_eq!(igmp_sum(&msg), 0, "and the message adds up on its own, checksum included (RFC 1112 §4)");

    let plain = packet4(me, group, 7, false, &report4(group, 1, true, me));
    assert_eq!(plain[0], 0x45, "a version 1 report carries no option (RFC 1112 appendix I)");
    assert_eq!(plain.len(), 20 + 8);
    let v2 = packet4(me, group, 7, true, &report4(group, 2, true, me));
    assert_eq!(&v2[20..24], &[148, 4, 0, 0], "a version 2 report does (RFC 2236 §4)");
    assert_eq!(v2.len(), 24 + 8);
}

#[test]
fn an_mld_message_travels_with_a_hop_by_hop_header() {
    // RFC 2710 §3.7 and RFC 3810 §7.1: the hop limit of one that stops the packet on this link, in
    // front of a hop-by-hop options header carrying the Router Alert of RFC 2711 §2.2, which is
    // type 5, length 2, value 0, with ICMPv6 named as what follows and two Pad1 filling the eight.
    let msg = reports6(&LL, &[g6(4)], 2, true);
    // Eight bytes of header and twenty for a record of no sources, and RFC 3810 §5.2.11 is plain
    // that nothing follows the last record — no four-byte auxiliary count, no padding.
    assert_eq!(msg.len(), 28, "one group, one record of twenty bytes, and the message ends there");
    assert_eq!(&msg[4..8], &[0, 0, 0, 1], "two reserved bytes and the count of records (RFC 3810 §5.2)");
    assert_eq!(&msg[8..12], &[REC_MODE_IS_EX, 0, 0, 0], "type, no auxiliary words, no sources (§5.2.4, §5.2.6, §5.2.7)");
    assert_eq!(&msg[12..28], &g6(4)[..], "the group in the sixteen bytes the family has (§5.2.4)");
    let p = packet6(&LL, &ALL_NODES6, true, &msg);
    assert_eq!(p[0] >> 4, 6, "version 6");
    assert_eq!(p[6], 0, "a hop-by-hop header comes first (RFC 2711 §3)");
    assert_eq!(p[7], 1, "one hop, and no further (RFC 2710 §3.7)");
    assert_eq!(p.len(), 48 + msg.len(), "the header, the option, and the message");
    assert_eq!(u16::from_be_bytes([p[4], p[5]]) as usize, p.len() - 40, "the payload is the option and the message");
    assert_eq!(&p[40..48], &[58, 0, 5, 2, 0, 0, 1, 0], "ICMPv6 next, no more options, and the Router Alert option of type 5, length 2, value 0, with two Pad1 (RFC 2711 §2.1)");
    assert_eq!(p[48], MLD_V2_REPORT, "and the report behind it (RFC 3810 §5.2)");
    let one = report6(&LL, &g6(4));
    let plain = packet6(&LL, &g6(4), false, &one);
    assert_eq!(plain[6], 58, "a version 1 report with no option follows the header at once (RFC 2710 §3.7)");
    assert_eq!(one.len(), 24, "an MLDv1 report is twenty-four bytes (RFC 2710 §4)");
    assert_eq!(plain.len(), 40 + one.len());
    assert_eq!(&plain[8..24], &LL, "from this interface");
    assert_eq!(&plain[24..40], &g6(4), "to the group reported, which is where RFC 2710 §4 sends it");
    assert_eq!(plain[40], MLD_V1_REPORT);
}

#[test]
fn the_ethernet_address_of_a_group_is_its_low_23_bits() {
    // RFC 1112 §6.4: 01-00-5E with the low 23 bits of the group under it, the 24th bit of the
    // address dropped on the way. RFC 2464 §7: 33-33 and the low 32 bits of an IPv6 group.
    assert_eq!(group_mac(&v4g(239, 12, 34, 56)), [0x01, 0x00, 0x5e, 0x0c, 0x22, 0x38]);
    assert_eq!(group_mac(&v4g(224, 0, 0, 1)), [0x01, 0x00, 0x5e, 0x00, 0x00, 0x01]);
    assert_eq!(group_mac(&v4g(224, 0, 0, 2)), [0x01, 0x00, 0x5e, 0x00, 0x00, 0x02]);
    assert_eq!(group_mac(&v4g(232, 0, 0, 1)), [0x01, 0x00, 0x5e, 0x00, 0x00, 0x01],
        "232 and 224 differ only in the bit that is dropped, so they share an address (RFC 1112 §6.4)");
    assert_eq!(group_mac(&v4g(239, 0, 0, 251)), [0x01, 0x00, 0x5e, 0x00, 0x00, 0xfb]);
    assert_eq!(group_mac(&v4g(239, 255, 255, 255)), [0x01, 0x00, 0x5e, 0x7f, 0xff, 0xff]);
    assert_eq!(group_mac(&g6(4)), [0x33, 0x33, 0, 0, 0, 4]);
    assert_eq!(group_mac(&v6g(0xff, 0x02, 0x16)), [0x33, 0x33, 0, 0, 0, 0x16]);
    assert_eq!(group_mac(&v6g(0xff, 0x02, 0xfb)), [0x33, 0x33, 0, 0, 0, 0xfb]);
}


/// The two codes of a query, written out by hand because the first pass read one as the other.
#[test]
fn the_codes_of_a_query_count_in_the_units_their_own_section_names() {
    // RFC 3376 §4.1.1 gives the Max Resp Code as tenths of a second and §4.1.7 the QQIC as
    // seconds, both in the same `1 | exp | mant` shape above 127; RFC 3810 §5.1.3 gives MLDv2 a
    // sixteen-bit code in milliseconds with the mantissa twelve bits wide, and §5.1.9 the QQIC in
    // seconds again. Four numbers that look alike and are four different scales.
    let mut m = vec![IGMP_QUERY, 0x80, 0, 0, 0, 0, 0, 0, 0x03, 0x0a, 0, 0];
    ck(&mut m);
    let q = query(hear4(1, ALL_SYSTEMS, true, OTHER, false, &m).expect("twelve bytes of general query (RFC 3376 §4.1)"));
    assert_eq!(q.max_us, 12_800_000, "0x80 is the first code of the floating form, (0|16) << 3 tenths (RFC 3376 §4.1.1)");
    assert_eq!(q.qi, 10_000_000, "10 of interval code is ten seconds, which is not the two seconds the tenths reading gives (RFC 3376 §4.1.7)");
    assert_eq!(q.robust, 3, "the Querier's Robustness Variable in the low three bits (§4.1.6)");
    assert!(!q.suppress, "and the S flag above them, clear here (§4.1.5)");
    m[8] = 0x0b;
    ck(&mut m);
    let q = query(hear4(1, ALL_SYSTEMS, true, OTHER, false, &m).unwrap());
    assert!(q.suppress && q.robust == 3, "0x0b is the flag set and three of robustness (§4.1.5, §4.1.6)");
    m[8] = 0x30;
    ck(&mut m);
    let q = query(hear4(1, ALL_SYSTEMS, true, OTHER, false, &m).unwrap());
    assert!(!q.suppress && q.robust == 2, "the four reserved bits are ignored, and a robustness of zero is read as the default of §8.1 (§4.1.4, §4.1.6)");

    // An MLDv2 query of the same shape, with the sixteen-bit code at its widest linear value and
    // the first of the floating form (RFC 3810 §5.1.3).
    let mut m = vec![MLD_QUERY, 0, 0, 0, 0x7f, 0xff, 0, 0];
    m.extend_from_slice(&[0; 16]);
    m.extend_from_slice(&[0, 0x80, 0, 0]);
    ck_6(&mut m, &LL, &ALL_NODES6);
    let q = query(hear6(1, true, &LL, &ALL_NODES6, false, &m).expect("an MLDv2 general query (RFC 3810 §5.1)"));
    assert_eq!(q.max_us, 32_767_000, "32767 milliseconds, the last that is coded outright (§5.1.3)");
    assert_eq!(q.qi, 128_000_000, "0x80 of QQIC is (0|16) << 3, in seconds, where the same code in the response field is twelve point eight (§5.1.9 with §5.1.3)")
;
    m[4] = 0x80;
    m[5] = 0x00;
    ck_6(&mut m, &LL, &ALL_NODES6);
    let q = query(hear6(1, true, &LL, &ALL_NODES6, false, &m).unwrap());
    assert_eq!(q.max_us, 32_768_000, "0x8000 is the first of the floating form, (0|0x1000) << 3 milliseconds (§5.1.3)");
}

/// The report of another host, and which reports speak for us.
#[test]
fn only_another_host_older_report_can_silence_ours() {
    // RFC 2236 §5 has the host allow its report to be suppressed by a version 1 or version 2 report
    // — of *another* host. RFC 3376 appendix A.2 took the suppression out of version 3 entirely.
    // A report whose source is the unspecified address or a group is not a host speaking at all,
    // the source of a report being the interface it came from (RFC 3376 §4.2.1); and a report that
    // carries our own address is our own voice back from the loop, which cannot be the report that
    // says we need not speak.
    let mut m = vec![IGMP_V2_REPORT, 100, 0, 0, 239, 1, 2, 3];
    ck(&mut m);
    assert_eq!(heard(hear4(1, [239, 1, 2, 3], false, OTHER, false, &m).unwrap()), vec![v4g(239, 1, 2, 3)],
        "a version 2 report from another host names its group (RFC 2236 §5, RFC 2710 §4)");
    assert_eq!(heard(hear4(1, [239, 1, 2, 3], false, OTHER, true, &m).unwrap()), Vec::<Ip6>::new(),
        "the same report with our own address on it names nothing (RFC 2236 §5)");
    assert_eq!(heard(hear4(1, [239, 1, 2, 3], false, [239, 1, 2, 3], false, &m).unwrap()), Vec::<Ip6>::new(),
        "a report from a group address is not a host (RFC 3376 §4.2.1)");
    assert_eq!(heard(hear4(1, [239, 1, 2, 3], false, [0, 0, 0, 0], false, &m).unwrap()), Vec::<Ip6>::new(),
        "nor is one from the unspecified address (§4.2.1)");
    let m = v3_report(&[v4g(239, 1, 2, 3)]);
    assert_eq!(heard(hear4(1, [239, 1, 2, 3], true, OTHER, false, &m).unwrap()), Vec::<Ip6>::new(),
        "a version 3 report silences nothing at all (RFC 3376 appendix A.2)");
}

/// An IPv4 header's Router Alert option, written out a field at a time.
#[test]
fn the_router_alert_option_is_type_148_length_four_and_value_zero() {
    // RFC 2113 §2.1's figure is `10010100 00000100` and then two octets of value, of which only 0
    // means anything (§2.1's list); §2.2 says an unrecognised value is silently ignored, which for
    // a host means the same as no option, and RFC 3376 §9.1 then says a query with no alert on it
    // is not a query to answer.
    let no = [4u8 << 4 | 5, 0, 0, 28, 0, 0, 0x40, 0, 1, 2, 0, 0, 192, 168, 1, 1, 224, 0, 0, 1];
    assert!(!router_alert4(&no), "a header with no options (RFC 791 §3.1)");
    let mut alert = no.to_vec();
    alert[0] = 4 << 4 | 6;
    alert.extend_from_slice(&[148, 4, 0, 0]);
    assert!(router_alert4(&alert), "type 148, length 4, value 0 (RFC 2113 §2.1)");
    let mut reserved = alert.clone();
    reserved[22] = 1;
    assert!(!router_alert4(&reserved), "value 1 is reserved and §2.2 ignores it, which is no alert");
    let mut other = alert.clone();
    other[20] = 136;
    assert!(!router_alert4(&other), "the record-route option is not an alert");
    let mut padded = alert.clone();
    padded[0] = 4 << 4 | 8;
    padded.extend_from_slice(&[1, 1, 0, 0]);
    assert!(router_alert4(&padded), "Pad1 and an end before nothing else (RFC 791 §4.2)");
    let mut after = no.to_vec();
    after[0] = 4 << 4 | 8;
    after.extend_from_slice(&[1, 1, 148, 4, 0, 0]);
    assert!(router_alert4(&after), "two pads and then the alert");
    let mut short = no.to_vec();
    short[0] = 4 << 4 | 6;
    short.extend_from_slice(&[148, 2, 0]);
    assert!(!router_alert4(&short), "a 148 option that is not four long is not the option (§2.1)");
}

/// The record types, one by one, at the offsets the figures give them.
#[test]
fn the_six_record_types_are_the_numbers_the_tables_give_them() {
    // RFC 3376 §4.2.12 and RFC 3810 §5.2.12 both run 1 to 6 and neither has a seventh value or a
    // delete record; a join is a change to exclude over no sources, the answer to a query is the
    // state as it stands, and RFC 3376 §3's leave — `INCLUDE, {}` — is a change to include over no
    // sources, which is the only way the documents say goodbye in the newest forms (§5.1, §5.2.14).
    assert_eq!((REC_MODE_IS_IN, REC_MODE_IS_EX, REC_TO_IN, REC_TO_EX, REC_ALLOW_NEW, REC_BLOCK_OLD), (1, 2, 3, 4, 5, 6));
    let join = reports4(&[[239, 1, 2, 3]], 3, false, [10, 0, 0, 2]);
    assert_eq!(&join[8..16], &[REC_TO_EX, 0, 0, 0, 239, 1, 2, 3], "the report of a join (RFC 3376 §5.1)");
    let answer = reports4(&[[239, 1, 2, 3]], 3, true, [10, 0, 0, 2]);
    assert_eq!(&answer[8..16], &[REC_MODE_IS_EX, 0, 0, 0, 239, 1, 2, 3], "the answer to a query (§4.2.12)");
    let (bye, _) = leave4([239, 1, 2, 3], 3);
    assert_eq!(&bye[8..16], &[REC_TO_IN, 0, 0, 0, 239, 1, 2, 3], "and the goodbye, which is RFC 3376 §3's INCLUDE over an empty list (§5.1)");
    let join6 = reports6(&LL, &[g6(4)], 2, false);
    assert_eq!(&join6[8..12], &[REC_TO_EX, 0, 0, 0], "MLDv2 numbers the same six the same way (RFC 3810 §5.2.12)");
    let (bye6, _) = leave6(&LL, &g6(4), 2);
    assert_eq!(&bye6[8..12], &[REC_TO_IN, 0, 0, 0], "and says goodbye the same way (§5.2.14, §9.3)");
}

