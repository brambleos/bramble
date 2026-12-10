use crate::rules::{self, Action, Dir, FIREWALL_ANCHOR, Ip6, Policy, parse, rule_text};
use crate::settings::{DEFAULT_CONF, Firewall, Service};
use crate::state::{Filter, Inner, Pkt, Verdict};

const ME4: [u8; 4] = [10, 0, 2, 15];
const HOST4: [u8; 4] = [10, 0, 2, 2];

fn ip4(a: [u8; 4]) -> Ip6 {
    rules::mapped(a)
}

fn ip6(s: &str) -> Ip6 {
    rules::parse_ip6(s).unwrap()
}

fn me6() -> Ip6 {
    ip6("fec0::5054:ff:fe12:3456")
}

fn mine(a: &Ip6) -> bool {
    *a == ip4(ME4) || *a == me6()
}

fn tcp(dir: Dir, src: Ip6, sport: u16, dst: Ip6, dport: u16, flags: u8) -> Pkt<'static> {
    Pkt { dir, iface: "eth0", v6: rules::v4(&src).is_none(), src, dst, proto: 6, sport, dport, flags, icmp: None, len: 60, inner: None }
}

fn udp(dir: Dir, src: Ip6, sport: u16, dst: Ip6, dport: u16) -> Pkt<'static> {
    Pkt { proto: 17, flags: 0, ..tcp(dir, src, sport, dst, dport, 0) }
}

fn icmp(dir: Dir, src: Ip6, dst: Ip6, t: u8, id: u16) -> Pkt<'static> {
    let v6 = rules::v4(&src).is_none();
    Pkt { proto: if v6 { 58 } else { 1 }, icmp: Some((t, 0)), sport: id, dport: id, ..tcp(dir, src, 0, dst, 0, 0) }
}

fn filter(text: &str) -> Filter {
    let mut f = Filter::new();
    f.load(parse(text).unwrap());
    f.enable(0);
    f
}

fn with_firewall(fw: &Firewall) -> Filter {
    let mut f = filter(DEFAULT_CONF);
    f.load_anchor(FIREWALL_ANCHOR, parse(&fw.anchor(22)).unwrap().rules);
    f
}

fn verdict(f: &mut Filter, p: &Pkt, now: u64) -> Verdict {
    f.check(p, now, &mine).verdict
}

const SYN: u8 = rules::SYN;
const ACK: u8 = rules::ACK;
const SYNACK: u8 = rules::SYN | rules::ACK;
const RETURN: Verdict = Verdict::Block(Policy::Return);
const DROP: Verdict = Verdict::Block(Policy::Drop);

#[test]
fn parses_and_prints_rules_like_pfctl() {
    let set = parse(
        "ext = \"eth0\"\nweb = \"{ 80, 443 }\"\nblock return in log quick on $ext inet proto tcp from 10.0.0.0/8 to any port $web\npass in proto tcp to port ssh\npass out all\nblock drop out inet6 proto udp from any port 1000:2000 to ! fe80::/10 port != 53\npass in inet proto icmp icmp-type echoreq no state\n",
    )
    .unwrap();
    let text: Vec<String> = set.rules.iter().map(rule_text).collect();
    assert_eq!(
        text,
        [
            "block return in log quick on eth0 inet proto tcp from 10.0.0.0/8 to any port = 80",
            "block return in log quick on eth0 inet proto tcp from 10.0.0.0/8 to any port = 443",
            "pass in proto tcp from any to any port = 22 flags S/SA keep state",
            "pass out all flags S/SA keep state",
            "block drop out inet6 proto udp from any port 1000:2000 to ! fe80::/10 port != 53",
            "pass in inet proto icmp all icmp-type echoreq no state",
        ]
    );
    for line in &text {
        let again = parse(line).unwrap();
        assert_eq!(rule_text(&again.rules[0]), *line, "printing is not stable for {line}");
    }
}

#[test]
fn block_policy_applies_to_later_rules() {
    let set = parse("block in all\nset block-policy return\nblock out all\nblock drop in proto udp all\n").unwrap();
    let text: Vec<String> = set.rules.iter().map(rule_text).collect();
    assert_eq!(text, ["block drop in all", "block return out all", "block drop in proto udp all"]);
}

#[test]
fn options_timeouts_and_limits() {
    let set = parse("set block-policy return\nset skip on { lo0 eth1 }\nset timeout { tcp.established 600, udp.first 5 }\nset limit states 100\nset loginterface eth0\n").unwrap();
    assert_eq!(set.options.policy, Policy::Return);
    assert_eq!(set.options.skip, ["lo0", "eth1"]);
    assert_eq!(set.options.timeouts[rules::T_TCP_ESTABLISHED], 600);
    assert_eq!(set.options.timeouts[rules::T_UDP_FIRST], 5);
    assert_eq!(set.options.states, 100);
    assert_eq!(set.options.loginterface.as_deref(), Some("eth0"));
}

#[test]
fn errors_name_the_line() {
    for (text, line, what) in [
        ("pass in all\nfrobnicate\n", 2, "syntax error"),
        ("pass in proto tcp to port 99999\n", 1, "unknown port"),
        ("\n\npass in from 10.0.0.1 to fe80::1\n", 3, "family"),
        ("block in all keep state\n", 1, "cannot keep state"),
        ("pass in proto icmp to port 22\n", 1, "port only applies"),
        ("pass in from <bad> to any\n", 1, "tables"),
        ("pass in all \\\n  label \"x\" bogus\n", 1, "unexpected"),
        ("nat on eth0 from any to any -> 1.2.3.4\n", 1, "not supported"),
        ("pass in to port $nope\n", 1, "not defined"),
        ("pass in proto tcp to port 10:5\n", 1, "backwards"),
    ] {
        let e = parse(text).unwrap_err();
        assert_eq!(e.line, line, "{text:?}: {e:?}");
        assert!(e.text.contains(what), "{text:?}: {e:?}");
    }
}

#[test]
fn port_operators() {
    let set = parse("pass in proto tcp to port { < 1024, 6000 >< 6010, 7000 <> 8000, >= 9000 }\n").unwrap();
    let has = |k: usize, p: u16| set.rules[k].dport.unwrap().has(p);
    assert!(has(0, 1023) && !has(0, 1024));
    assert!(has(1, 6005) && !has(1, 6000) && !has(1, 6010));
    assert!(has(2, 6999) && has(2, 8001) && !has(2, 7500));
    assert!(has(3, 9000) && !has(3, 8999));
}

#[test]
fn last_match_wins_and_quick_stops() {
    let mut f = filter("block return in all\npass in proto tcp to port 22\nblock drop in quick proto tcp to port 23\npass in proto tcp to port 23\n");
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 4000, ip4(ME4), 22, SYN), 1), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 4001, ip4(ME4), 23, SYN), 1), DROP);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 4002, ip4(ME4), 24, SYN), 1), RETURN);
    assert_eq!(verdict(&mut f, &tcp(Dir::Out, ip4(ME4), 4003, ip4(HOST4), 80, SYN), 1), Verdict::Pass);
}

#[test]
fn tcp_state_lets_replies_in_and_follows_the_handshake() {
    let mut f = filter("block return in all\npass out all keep state\n");
    let (me, host) = ((ip4(ME4), 40000), (ip4(HOST4), 80));
    assert_eq!(verdict(&mut f, &tcp(Dir::Out, me.0, me.1, host.0, host.1, SYN), 0), Verdict::Pass);
    assert_eq!(f.state_count(), 1);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, host.0, host.1, me.0, me.1, SYNACK), 10), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::Out, me.0, me.1, host.0, host.1, ACK), 20), Verdict::Pass);
    let lines = f.states_text(30, true);
    assert_eq!(lines[0], "all tcp 10.0.2.15:40000 -> 10.0.2.2:80       ESTABLISHED:ESTABLISHED");
    assert!(lines[1].contains("2:1 pkts") && lines[1].contains("rule 1"), "{lines:?}");
    assert_eq!(verdict(&mut f, &tcp(Dir::In, host.0, 81, me.0, me.1, SYNACK), 40), RETURN);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, host.0, host.1, me.0, me.1, rules::FIN | ACK), 50), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::Out, me.0, me.1, host.0, host.1, rules::FIN | ACK), 60), Verdict::Pass);
    assert!(f.states_text(70, false)[0].ends_with("CLOSING:FIN_WAIT_2"), "{:?}", f.states_text(70, false));
    assert_eq!(verdict(&mut f, &tcp(Dir::In, host.0, host.1, me.0, me.1, ACK), 80), Verdict::Pass);
    assert!(f.states_text(90, false)[0].ends_with("FIN_WAIT_2:FIN_WAIT_2"), "{:?}", f.states_text(90, false));
}

#[test]
fn no_state_blocks_replies() {
    let mut f = filter("block in all\npass out all no state\n");
    assert_eq!(verdict(&mut f, &tcp(Dir::Out, ip4(ME4), 40000, ip4(HOST4), 80, SYN), 0), Verdict::Pass);
    assert_eq!(f.state_count(), 0);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 80, ip4(ME4), 40000, SYNACK), 1), DROP);
}

#[test]
fn udp_and_icmp_states_expire() {
    let mut f = filter("set timeout { udp.first 5, udp.single 5, icmp.first 2, interval 1 }\nblock in all\npass out all keep state\n");
    let six = ip6("fec0::2");
    assert_eq!(verdict(&mut f, &udp(Dir::Out, me6(), 5000, six, 53), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &udp(Dir::In, six, 53, me6(), 5000), 1000), Verdict::Pass);
    assert!(f.states_text(1000, false)[0].starts_with("all udp fec0::5054:ff:fe12:3456[5000] -> fec0::2[53]"));
    assert_eq!(verdict(&mut f, &udp(Dir::In, six, 53, me6(), 5000), 7000), DROP);
    assert_eq!(verdict(&mut f, &icmp(Dir::Out, ip4(ME4), ip4(HOST4), 8, 77), 10_000), Verdict::Pass);
    assert_eq!(verdict(&mut f, &icmp(Dir::In, ip4(HOST4), ip4(ME4), 0, 77), 11_000), Verdict::Pass);
    assert_eq!(verdict(&mut f, &icmp(Dir::In, ip4(HOST4), ip4(ME4), 0, 78), 11_000), DROP);
    assert_eq!(verdict(&mut f, &icmp(Dir::In, ip4(HOST4), ip4(ME4), 8, 9), 11_000), DROP);
    f.purge(100_000);
    assert_eq!(f.state_count(), 0);
}

#[test]
fn related_icmp_errors_pass_with_their_state() {
    let mut f = filter("block in all\npass out all keep state\n");
    assert_eq!(verdict(&mut f, &udp(Dir::Out, ip4(ME4), 5000, ip4(HOST4), 9), 0), Verdict::Pass);
    let mut err = icmp(Dir::In, ip4(HOST4), ip4(ME4), 3, 0);
    err.sport = 0;
    err.dport = 0;
    err.inner = Some(Inner { src: ip4(ME4), dst: ip4(HOST4), proto: 17, sport: 5000, dport: 9 });
    assert_eq!(verdict(&mut f, &err, 1), Verdict::Pass);
    err.inner = Some(Inner { src: ip4(ME4), dst: ip4(HOST4), proto: 17, sport: 5001, dport: 9 });
    assert_eq!(verdict(&mut f, &err, 1), DROP);
}

#[test]
fn multicast_queries_take_replies_from_anyone() {
    let mut f = filter("block in all\npass out all keep state\n");
    let group = ip4([224, 0, 0, 251]);
    assert_eq!(verdict(&mut f, &udp(Dir::Out, ip4(ME4), 50000, group, 5353), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &udp(Dir::In, ip4([10, 0, 2, 9]), 5353, ip4(ME4), 50000), 1), Verdict::Pass);
    assert_eq!(verdict(&mut f, &udp(Dir::In, ip4([10, 0, 2, 9]), 5353, ip4(ME4), 50001), 1), DROP);
}

#[test]
fn essentials_always_pass() {
    let mut f = filter("block drop all\n");
    let any = ip4([255, 255, 255, 255]);
    assert_eq!(verdict(&mut f, &udp(Dir::Out, ip4([0; 4]), 68, any, 67), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &udp(Dir::In, ip4(HOST4), 67, any, 68), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &udp(Dir::In, ip6("fe80::1"), 547, ip6("fe80::2"), 546), 0), Verdict::Pass);
    for t in [133, 134, 135, 136, 130, 143] {
        assert_eq!(verdict(&mut f, &icmp(Dir::In, ip6("fe80::1"), ip6("ff02::1"), t, 0), 0), Verdict::Pass, "icmp6 type {t}");
    }
    assert_eq!(verdict(&mut f, &icmp(Dir::In, ip6("fe80::1"), me6(), 128, 1), 0), DROP);
    assert_eq!(verdict(&mut f, &udp(Dir::In, ip4(HOST4), 68, ip4(ME4), 67), 0), DROP);
}

#[test]
fn skip_interfaces() {
    let mut f = filter("set skip on lo0\nblock all\n");
    let mut p = tcp(Dir::In, ip4([127, 0, 0, 1]), 1, ip4([127, 0, 0, 1]), 2, SYN);
    p.iface = "lo0";
    assert_eq!(verdict(&mut f, &p, 0), Verdict::Pass);
}

#[test]
fn self_and_interfaces() {
    let mut f = filter("block in all\npass in on eth0 proto tcp from any to self port 22\npass in on ! eth0 proto tcp to port 23\n");
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 1, ip4(ME4), 22, SYN), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 2, ip4([10, 0, 2, 99]), 22, SYN), 0), DROP);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 3, ip4(ME4), 23, SYN), 0), DROP);
    let mut p = tcp(Dir::In, ip4(HOST4), 4, ip4(ME4), 23, SYN);
    p.iface = "wlan0";
    assert_eq!(verdict(&mut f, &p, 0), Verdict::Pass);
}

#[test]
fn rate_and_state_limits() {
    let mut f = filter("block return in all\npass in proto tcp to port 22 keep state (max-src-conn-rate 3/10)\npass in proto tcp to port 23 keep state (max 2)\npass in proto tcp to port 24 keep state (max-src-states 1)\n");
    for k in 0..3 {
        assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 1000 + k, ip4(ME4), 22, SYN), k as u64 * 100), Verdict::Pass);
    }
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 1003, ip4(ME4), 22, SYN), 500), DROP);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4([10, 0, 2, 3]), 1004, ip4(ME4), 22, SYN), 500), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 1005, ip4(ME4), 22, SYN), 10_500), Verdict::Pass);
    assert_eq!(f.counters.src_limit, 1);
    for k in 0..2 {
        assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4([10, 0, 3, k]), 2000, ip4(ME4), 23, SYN), 0), Verdict::Pass);
    }
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4([10, 0, 3, 9]), 2000, ip4(ME4), 23, SYN), 0), DROP);
    assert_eq!(f.counters.state_limit, 1);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 3000, ip4(ME4), 24, SYN), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 3001, ip4(ME4), 24, SYN), 0), DROP);
    let mut g = filter("set limit states 2\npass all keep state\n");
    for k in 0..2 {
        assert_eq!(verdict(&mut g, &udp(Dir::Out, ip4(ME4), 100 + k, ip4(HOST4), 53), 0), Verdict::Pass);
    }
    assert_eq!(verdict(&mut g, &udp(Dir::Out, ip4(ME4), 200, ip4(HOST4), 53), 0), DROP);
}

#[test]
fn logging_names_the_rule_and_packet() {
    let mut f = filter("pass in all\nblock return in log quick inet6 proto tcp to port 2323\npass in log (all) proto udp to port 5300\n");
    let d = f.check(&tcp(Dir::In, ip6("fec0::2"), 4000, me6(), 2323, SYN), 0, &mine);
    assert_eq!(d.log.as_deref(), Some("rule 1/0(match): block in on eth0: fec0::2.4000 > fec0::5054:ff:fe12:3456.2323: tcp S"));
    let d = f.check(&udp(Dir::In, ip4(HOST4), 9, ip4(ME4), 5300), 0, &mine);
    assert_eq!(d.log.as_deref(), Some("rule 2/0(match): pass in on eth0: 10.0.2.2.9 > 10.0.2.15.5300: udp"));
    let d = f.check(&udp(Dir::Out, ip4(ME4), 5300, ip4(HOST4), 9), 1, &mine);
    assert!(d.log.as_deref().is_some_and(|l| l.starts_with("state 2: pass out")), "{d:?}");
    assert_eq!(f.check(&tcp(Dir::In, ip4(HOST4), 1, ip4(ME4), 22, SYN), 0, &mine).log, None);
}

#[test]
fn adopted_connections_survive_turning_the_filter_on() {
    let mut f = filter("block return in all\n");
    assert!(f.adopt((ip4(ME4), 22), (ip4(HOST4), 50000), false, 0));
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 50000, ip4(ME4), 22, ACK), 1), Verdict::Pass);
    assert_eq!(f.states_text(1, false)[0], "all tcp 10.0.2.15:22 <- 10.0.2.2:50000       ESTABLISHED:ESTABLISHED");
}

#[test]
fn reloading_rules_keeps_states() {
    let mut f = filter("block in all\npass out all keep state\n");
    assert_eq!(verdict(&mut f, &tcp(Dir::Out, ip4(ME4), 40000, ip4(HOST4), 80, SYN), 0), Verdict::Pass);
    f.load(parse("block in all\n").unwrap());
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 80, ip4(ME4), 40000, SYNACK), 1), Verdict::Pass);
    assert_eq!(f.flush_states(), 1);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 80, ip4(ME4), 40000, ACK), 2), DROP);
}

#[test]
fn default_conf_and_firewall_settings() {
    let off = Firewall::default();
    let mut f = with_firewall(&off);
    assert_eq!(f.options.policy, Policy::Return);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 1, ip4(ME4), 22, SYN), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 2, ip4(ME4), 2323, SYN), 0), RETURN);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip6("fec0::2"), 3, me6(), 22, SYN), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip6("fec0::2"), 4, me6(), 2323, SYN), 0), RETURN);
    assert_eq!(verdict(&mut f, &icmp(Dir::In, ip4(HOST4), ip4(ME4), 8, 5), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &icmp(Dir::Out, ip4(ME4), ip4(HOST4), 0, 5), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &udp(Dir::In, ip4([10, 0, 2, 9]), 5353, ip4([224, 0, 0, 251]), 5353), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &udp(Dir::In, ip4(HOST4), 9, ip4(ME4), 5300), 0), RETURN);
    assert_eq!(verdict(&mut f, &tcp(Dir::Out, ip4(ME4), 40000, ip4(HOST4), 80, SYN), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 80, ip4(ME4), 40000, SYNACK), 0), Verdict::Pass);

    let mut fw = off.clone();
    fw.stealth = true;
    fw.add("5300/udp").unwrap();
    let mut f = with_firewall(&fw);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 2, ip4(ME4), 2323, SYN), 0), DROP);
    assert_eq!(verdict(&mut f, &icmp(Dir::In, ip4(HOST4), ip4(ME4), 8, 5), 0), DROP);
    assert_eq!(verdict(&mut f, &udp(Dir::In, ip4(HOST4), 9, ip4(ME4), 5300), 0), Verdict::Pass);

    fw.block_all = true;
    let mut f = with_firewall(&fw);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 1, ip4(ME4), 22, SYN), 0), DROP);
    assert_eq!(verdict(&mut f, &udp(Dir::In, ip4(HOST4), 9, ip4(ME4), 5300), 0), DROP);
    assert_eq!(verdict(&mut f, &udp(Dir::In, ip4([10, 0, 2, 9]), 5353, ip4([224, 0, 0, 251]), 5353), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::Out, ip4(ME4), 40001, ip4(HOST4), 80, SYN), 0), Verdict::Pass);
    assert_eq!(verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 80, ip4(ME4), 40001, SYNACK), 0), Verdict::Pass);

    let shown = f.rules_text(0);
    assert!(shown.iter().any(|l| l == "anchor \"com.bramble.firewall\" all {"), "{shown:?}");
    assert!(shown.iter().any(|l| l == "  block drop in all"), "{shown:?}");
}

#[test]
fn firewall_file_round_trip() {
    let mut fw = Firewall::default();
    assert_eq!(fw.services.len(), 1);
    assert!(fw.services[0].sshd && fw.services[0].allow);
    fw.enabled = true;
    fw.stealth = true;
    assert!(fw.add("8080/tcp").unwrap());
    assert!(!fw.add("8080").unwrap());
    fw.add("5300/udp").unwrap();
    fw.set_allow("sshd", false).unwrap();
    fw.remove("8080/tcp").unwrap();
    assert!(fw.add("nonsense").is_err());
    assert!(fw.remove("9/tcp").is_err());
    let back = Firewall::parse(&fw.text());
    assert_eq!(back, fw);
    let none = Firewall { services: Vec::new(), ..Firewall::default() };
    assert_eq!(Firewall::parse(&none.text()), none);
    assert_eq!(Firewall::parse("garbage\n"), Firewall::default());
    assert_eq!(Service::parse("22/udp").unwrap().name(), "UDP port 22");
    assert!(parse(&fw.anchor(2222)).unwrap().rules.iter().all(|r| r.action != Action::Pass || r.dport.is_none_or(|p| p.a != 2222)));
    fw.set_allow("sshd", true).unwrap();
    assert!(parse(&fw.anchor(2222)).unwrap().rules.iter().any(|r| r.dport.is_some_and(|p| p.a == 2222)));
}

#[test]
fn info_and_rules_text() {
    let mut f = filter("block return in all\npass in proto tcp to port 22\n");
    verdict(&mut f, &tcp(Dir::In, ip4(HOST4), 1, ip4(ME4), 22, SYN), 0);
    verdict(&mut f, &tcp(Dir::In, ip6("fec0::2"), 1, me6(), 23, SYN), 0);
    let info = f.info_text(83_000);
    assert_eq!(info[0], "Status: Enabled for 0 days 00:01:23");
    assert!(info.iter().any(|l| l.starts_with("  current entries") && l.ends_with(" 1")), "{info:?}");
    assert!(info.iter().any(|l| l.starts_with("  In Passed") && l.contains(" 1 ") && l.ends_with(" 0")), "{info:?}");
    assert!(info.iter().any(|l| l.starts_with("  In Blocked") && l.ends_with(" 1")), "{info:?}");
    let v = f.rules_text(2);
    assert_eq!(v[0], "@0 block return in all");
    assert!(v[1].contains("Evaluations: 2"), "{v:?}");
    assert!(v[3].contains("Packets: 1") && v[3].contains("States: 1"), "{v:?}");
    f.disable();
    assert_eq!(f.info_text(0)[0], "Status: Disabled");
    assert_eq!(f.timeouts_text()[0], "tcp.first                120s");
}

#[test]
fn the_manual_examples_parse() {
    let text = "ext = \"eth0\"\nset block-policy drop\nblock in all\npass in on $ext proto tcp to self port { ssh, http } \\\n    keep state (max-src-conn-rate 10/30)\npass in inet proto icmp icmp-type echoreq\npass in inet6 proto icmp6 icmp6-type echoreq\nblock return in log quick proto tcp to port 23\npass out all keep state\npass in proto tcp to port 8000 flags any\nblock return-rst in proto tcp to port 9\npass in inet proto icmp icmp-type unreach code port-unr\n";
    let set = parse(text).unwrap();
    let shown: Vec<String> = set.rules.iter().map(rule_text).collect();
    assert_eq!(shown[1], "pass in on eth0 proto tcp from any to self port = 22 flags S/SA keep state (max-src-conn-rate 10/30)");
    assert_eq!(shown[2], "pass in on eth0 proto tcp from any to self port = 80 flags S/SA keep state (max-src-conn-rate 10/30)");
    assert_eq!(shown[3], "pass in inet proto icmp all icmp-type echoreq keep state");
    assert_eq!(shown[7], "pass in proto tcp from any to any port = 8000 flags any keep state");
    assert_eq!(shown[8], "block return in proto tcp from any to any port = 9");
    assert_eq!(shown[9], "pass in inet proto icmp all icmp-type unreach code port-unr keep state");
    assert_eq!(set.rules.len(), 10);
}

