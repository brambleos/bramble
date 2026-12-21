//! The test peer for `scripts/wg-test.py`: a WireGuard responder on this Mac,
//! built from the same pinned boringtun as the daemon, with no root rights.
//!
//! It answers pings and serves one small HTTP page from inside the tunnel
//! itself — the inner packets are parsed and written here, so the peer needs no
//! interface of its own and nothing on this machine changes. Its state goes to a
//! status file the test reads: the public key to configure, the time of the last
//! handshake, keepalives seen, counters.
//!
//! Dev scaffolding for the proof; it is not installed anywhere.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};

const KEY: [u8; 32] = {
    // A fixed identity for the test; it guards nothing.
    let mut k = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        k[i] = (0xa1 + i as u8).wrapping_mul(0x5b ^ i as u8);
        i += 1;
    }
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    k
};

#[derive(Default)]
struct Stats {
    seen: u64,
    last_err: String,
    replies: u64,
    first_hex: String,
    src_seen: String,
    reply_hex: String,
    reply0: String,
    replyd: String,
    dec_res: String,
    res0: String,
    handshake: u64,
    keepalives: u64,
    pings: u64,
    http: u64,
    rx: u64,
    tx: u64,
    echo6: u64,
    big_tx: u64,
    step: String,
    mss_seen: String,
    seg6: String,
    big_no: u64,
    win_seen: u16,
    up_rx: u64,
    up_ok: i32,
    up_sha: String,
    orphan: u32,
    up_sha64k: String,
}

struct Tcp {
    client: Ipv4Addr,
    cport: u16,
    next_in: u32,
    our: u32,
    opened: bool,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut port = 51_820u16;
    let mut host = String::from("0.0.0.0");
    let mut announce = String::new();
    let mut out = String::from("/tmp/wg-peer-status.txt");
    let mut seconds = 600u64;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--host" => {
                i += 1;
                host = args.get(i).cloned().expect("--host wants an address");
            }
            "--announce" => {
                i += 1;
                announce = args.get(i).cloned().expect("--announce wants an address");
            }
            "--port" => {
                i += 1;
                port = args.get(i).and_then(|v| v.parse().ok()).expect("--port wants a number");
            }
            "--out" => {
                i += 1;
                out = args.get(i).cloned().expect("--out wants a path");
            }
            "--seconds" => {
                i += 1;
                seconds = args.get(i).and_then(|v| v.parse().ok()).expect("--seconds wants a number");
            }
            other => panic!("unknown argument {other}"),
        }
        i += 1;
    }
    let secret = StaticSecret::from(KEY);
    let public = PublicKey::from(&secret);
    let udp = UdpSocket::bind((host.as_str(), port)).expect("the peer binds a routable address the emulator's guest can reach both ways");
    let port = udp.local_addr().unwrap().port();
    if announce.is_empty() {
        announce = host.clone();
    }
    let mut status = String::new();
    status += &format!("public_key={}\n", base64::engine::general_purpose::STANDARD.encode(public.as_bytes()));
    status += &format!("port={port}\n");
    status += &format!("address={announce}\n");
    status += &format!("client_private={}\n", base64::engine::general_purpose::STANDARD.encode(client_key()));
    std::fs::write(&out, status.clone()).expect("status file");
    udp.set_read_timeout(Some(std::time::Duration::from_millis(400))).ok();

    let mut peer: Option<(Tunn, SocketAddr)> = None;
    let mut stats = Stats::default();
    let mut tcp: Option<Tcp> = None;
    let mut tcp6: Vec<Tcp6> = Vec::new();
    let mut buf = vec![0u8; 2048];
    let mut out_buf = vec![0u8; 2048];
    let started = SystemTime::now();
    let mut last_write = 0u64;
    loop {
        if started.elapsed().unwrap().as_secs() > seconds {
            break;
        }
        match udp.recv_from(&mut buf) {
            Ok((len, src)) => {
                if len < 4 {
                    continue;
                }
                stats.seen += 1;
                stats.src_seen = format!("{src}");
                if stats.first_hex.is_empty() {
                    stats.first_hex = buf[..len.min(20)].iter().map(|b| format!("{:02x}", b)).collect::<Vec<_>>().join(" ");
                    let full = buf[..len].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join("");
                    std::fs::write(out.clone() + ".first", full).ok();
                }
                if buf[0] == 1 {
                    // A fresh initiation replaces the session, as a rekey does.
                    let mut t = Tunn::new(secret.clone(), expected_peer_public(), None, None, 7, None);
                    match handle(&mut t, src, &buf[..len], &mut out_buf, &udp, &mut stats, &mut tcp, &mut tcp6) {
                        Handle::Up => peer = Some((t, src)),
                        Handle::No => {}
                    }
                    continue;
                }
                if len == 28 && buf[0] == 2 {
                    stats.keepalives += 1;
                }
                if let Some((t, _)) = peer.as_mut() {
                    handle(t, src, &buf[..len], &mut out_buf, &udp, &mut stats, &mut tcp, &mut tcp6);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
        let now = now();
        if now != last_write {
            last_write = now;
            let mut text = status.clone();
            text += &format!("step={}\n", stats.step);
            text += &format!("mss_seen={}\n", stats.mss_seen);
            text += &format!("seg6={}\n", stats.seg6);
            text += &format!("seen={}\n", stats.seen);
            text += &format!("first_hex={}\n", stats.first_hex);
            text += &format!("replies={}\n", stats.replies);
            text += &format!("src_seen={}\n", stats.src_seen);
            text += &format!("reply_hex={}\n", stats.reply_hex);
            text += &format!("reply0={}\n", stats.reply0);
            text += &format!("replyd={}\n", stats.replyd);
            text += &format!("dec_res={}\n", stats.dec_res);
            text += &format!("res0={}\n", stats.res0);
            if !stats.last_err.is_empty() {
                text += &format!("last_err={}\n", stats.last_err);
            }
            text += &format!("handshake={}\n", stats.handshake);
            text += &format!("keepalives={}\n", stats.keepalives);
            text += &format!("pings={}\n", stats.pings);
            text += &format!("http={}\n", stats.http);
            text += &format!("rx={}\n", stats.rx);
            text += &format!("tx={}\n", stats.tx);
            text += &format!("echo6={}\n", stats.echo6);
            text += &format!("big_tx={}\n", stats.big_tx);
            text += &format!("big_no={}\n", stats.big_no);
            text += &format!("win_seen={}\n", stats.win_seen);
            text += &format!("up_rx={}\n", stats.up_rx);
            text += &format!("orphan={}\n", stats.orphan);
            text += &format!("up_ok={}\n", stats.up_ok);
            text += &format!("up_sha={}\n", stats.up_sha);

            text += &format!("up_sha64k={}\n", stats.up_sha64k);

            std::fs::write(&out, text).ok();
        }
    }
}

/// The client key the test uses. A wrong-key run initiates from another key, which
/// simply fails to decrypt and changes nothing.
fn expected_peer_public() -> PublicKey {
    let text = std::env::var("WG_PEER_EXPECT").unwrap_or_default();
    if let Some(b) = decode_b64(&text) {
        return PublicKey::from(b);
    }
    // Derive the public key of the test client key, fixed below.
    PublicKey::from(&StaticSecret::from(client_key()))
}

fn client_key() -> [u8; 32] {
    let mut k = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        k[i] = (0x11 + i as u8).wrapping_mul(0x9e ^ i as u8);
        i += 1;
    }
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    k
}

fn decode_b64(text: &str) -> Option<[u8; 32]> {
    let raw = base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()?;
    raw.as_slice().try_into().ok()
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

enum Handle {
    Up,
    No,
}

fn handle(t: &mut Tunn, src: SocketAddr, datagram: &[u8], out_buf: &mut [u8], udp: &UdpSocket, stats: &mut Stats, tcp: &mut Option<Tcp>, tcp6: &mut Vec<Tcp6>) -> Handle {
    let mut again: Option<&[u8]> = Some(datagram);
    if datagram.len() == 32 && datagram[0] == 4 {
        stats.keepalives += 1;
    }
    let mut up = false;
    let mut replies: Vec<(bool, Vec<u8>)> = Vec::new();
    loop {
        let res = match again.take() {
            Some(d) => t.decapsulate(Some(src.ip()), d, out_buf),
            None => t.decapsulate(None, &[], out_buf),
        };
        if stats.res0.is_empty() {
            stats.res0 = match &res {
                TunnResult::Done => "done".to_string(),
                TunnResult::Err(e) => format!("err {e:?}"),
                TunnResult::WriteToNetwork(p) => format!("network {}", p.len()),
                TunnResult::WriteToTunnelV4(p, _) => format!("v4 {}", p.len()),
                TunnResult::WriteToTunnelV6(p, _) => format!("v6 {}", p.len()),
            };
        }
        match res {
            TunnResult::WriteToNetwork(packet) => {
                let n = packet.len();
                if packet.first() == Some(&3) {
                }
                match packet.first() {
                    Some(2) => stats.handshake += 1,
                    Some(3) => stats.keepalives += 1,
                    _ => {}
                }
                if stats.replies == 0 {
                    stats.reply_hex = packet.iter().map(|b| format!("{b:02x}")).collect();
                }
                match udp.send_to(&out_buf[..n], src) {
                    Ok(_) => stats.replies += 1,
                    Err(e) => stats.last_err = format!("reply to {src}: {e}"),
                }
                up = true;
                again = Some(&[]);
            }
            TunnResult::WriteToTunnelV4(packet, _from) => {
                up = true;
                stats.rx += packet.len() as u64;
                replies.push((false, packet.to_vec()));
                again = Some(&[]);
            }
            TunnResult::WriteToTunnelV6(packet, _from) => {
                up = true;
                stats.rx += packet.len() as u64;
                replies.push((true, packet.to_vec()));
                again = Some(&[]);
            }
            TunnResult::Done => break,
            TunnResult::Err(e) => {
                stats.last_err = format!("{:?}", e);
                break;
            }
            _ => break,
        }
    }
    for (six, packet) in replies {
        let mut outbox: Vec<Vec<u8>> = Vec::new();
        let reply = if six { serve_inner6(&packet, stats, tcp6, &mut outbox) } else { serve_inner(&packet, stats, tcp) };
        let mut answers = Vec::new();
        if let Some(reply) = reply {
            answers.push(reply);
        }
        answers.extend(outbox.drain(..));
        for reply in answers.iter().rev() {
        }
        for reply in answers {
            let res = t.encapsulate(&reply, out_buf);
            if let TunnResult::WriteToNetwork(packet) = res {
                let n = packet.len();
                let _ = udp.send_to(&out_buf[..n], src);
                stats.tx += reply.len() as u64;
            }
        }
    }
    if up {
        Handle::Up
    } else {
        Handle::No
    }
}

/// Answer one inner IPv4 packet: ICMP echo becomes an echo reply, TCP port 8080
/// becomes the page, and everything else dies quietly.
fn serve_inner(packet: &[u8], stats: &mut Stats, tcp: &mut Option<Tcp>) -> Option<Vec<u8>> {
    if packet.len() < 20 || packet[0] >> 4 != 4 {
        return None;
    }
    let ihl = (packet[0] & 0xf) as usize * 4;
    let total = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    if total > packet.len() || ihl < 20 {
        return None;
    }
    let src: [u8; 4] = packet[12..16].try_into().ok()?;
    let dst: [u8; 4] = packet[16..20].try_into().ok()?;
    match packet[9] {
        1 => {
            let icmp = &packet[ihl..total];
            if icmp.is_empty() || icmp[0] != 8 {
                return None;
            }
            stats.pings += 1;
            let mut reply = packet[..total].to_vec();
            reply[..ihl].copy_from_slice(&packet[..ihl]);
            reply[12..16].copy_from_slice(&dst);
            reply[16..20].copy_from_slice(&src);
            let mut icmp = icmp.to_vec();
            icmp[0] = 0;
            write_icmp_sum(&mut icmp);
            reply.splice(ihl..total, icmp.iter().copied());
            write_ip_sum(&mut reply[..ihl]);
            Some(reply)
        }
        6 => {
            let tcpseg = &packet[ihl..total];
            serve_tcp(tcpseg, src, dst, stats, tcp).map(|reply| {
                if stats.reply0.is_empty() {
                    stats.reply0 = reply.iter().map(|b| format!("{b:02x}")).collect();
                }
                let mut pkt = vec![0u8; 20];
                pkt[0] = 0x45;
                let l = 20 + reply.len();
                pkt[2..4].copy_from_slice(&(l as u16).to_be_bytes());
                pkt[8] = 64;
                pkt[9] = 6;
                pkt[12..16].copy_from_slice(&dst);
                pkt[16..20].copy_from_slice(&src);
                write_ip_sum(&mut pkt);
                pkt.extend_from_slice(&reply);
                pkt
            })
        }
        _ => None,
    }
}

const PAGE: &str = "hello through wireguard\n";

fn serve_tcp(seg: &[u8], src: [u8; 4], dst: [u8; 4], stats: &mut Stats, state: &mut Option<Tcp>) -> Option<Vec<u8>> {
    if seg.len() < 20 {
        return None;
    }
    let thl = (seg[12] >> 4) as usize * 4;
    let flags = seg[13];
    let cport = u16::from_be_bytes([seg[0], seg[1]]);
    let dport = u16::from_be_bytes([seg[2], seg[3]]);
    if dport != 8080 {
        return None;
    }
    let seq = u32::from_be_bytes([seg[4], seg[5], seg[6], seg[7]]);
    let payload = &seg[thl..];
    // Leading bytes a retransmission repeated; everything below the front of
    // the queue has already been counted.
    let mut skip = 0usize;
    let client = Ipv4Addr::from(src);
    let our_ip = Ipv4Addr::from(dst);
    let syn = flags & 0x02 != 0;
    let rst = flags & 0x04 != 0;
    if rst {
        *state = None;
        return None;
    }
    if syn && payload.is_empty() {
        *state = Some(Tcp {
            client,
            cport,
            next_in: seq.wrapping_add(1),
            our: 77_000_002,
            opened: true,
        });
        return Some(tcp_packet(8080, cport, 77_000_001, seq.wrapping_add(1), 0x12, &[], our_ip, client));
    }
    let st = state.as_mut()?;
    if st.client != client {
        return None;
    }
    if payload.is_empty() {
        return None;
    }
    st.next_in = seq.wrapping_add(payload.len() as u32);
    stats.step = format!("in{}:{}", flags, payload.len());
    stats.http += 1;
    let body = format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}", PAGE.len());
    st.opened = true;
    let reply = tcp_packet(8080, st.cport, st.our, st.next_in, 0x18, body.as_bytes(), our_ip, client);
    if stats.replyd.is_empty() {
        stats.replyd = format!("{}|{}|{}", our_ip, client, reply.iter().map(|b| format!("{b:02x}")).collect::<String>());
    }
    st.our = st.our.wrapping_add(body.len() as u32);
    Some(reply)
}

fn tcp_packet(sport: u16, dport: u16, seq: u32, ack: u32, flags: u8, payload: &[u8], src: Ipv4Addr, dst: Ipv4Addr) -> Vec<u8> {
    let mut p = vec![0u8; 20];
    p[0..2].copy_from_slice(&sport.to_be_bytes());
    p[2..4].copy_from_slice(&dport.to_be_bytes());
    p[4..8].copy_from_slice(&seq.to_be_bytes());
    p[8..12].copy_from_slice(&ack.to_be_bytes());
    p[12] = 5 << 4;
    p[13] = flags;
    p[14..16].copy_from_slice(&65535u16.to_be_bytes());
    p.extend_from_slice(payload);
    let mut sum = 0u32;
    let oct = [src.octets(), dst.octets()];
    for a in oct.iter() {
        sum += u16::from_be_bytes([a[0], a[1]]) as u32;
        sum += u16::from_be_bytes([a[2], a[3]]) as u32;
    }
    sum += 6 + p.len() as u32;
    let mut i = 0;
    while i + 1 < p.len() {
        sum += ((p[i] as u32) << 8) | p[i + 1] as u32;
        i += 2;
    }
    if i < p.len() {
        sum += (p[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    p[16..18].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    p
}

fn write_ip_sum(head: &mut [u8]) {
    head[10] = 0;
    head[11] = 0;
    let mut sum = 0u32;
    let mut i = 0;
    while i + 1 < head.len() {
        sum += ((head[i] as u32) << 8) | head[i + 1] as u32;
        i += 2;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    let c = !(sum as u16);
    head[10] = (c >> 8) as u8;
    head[11] = c as u8;
}

fn write_icmp_sum(body: &mut [u8]) {
    body[2] = 0;
    body[3] = 0;
    let mut sum = 0u32;
    let mut i = 0;
    while i + 1 < body.len() {
        sum += ((body[i] as u32) << 8) | body[i + 1] as u32;
        i += 2;
    }
    if i < body.len() {
        sum += (body[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    let c = !(sum as u16);
    body[2] = (c >> 8) as u8;
    body[3] = c as u8;
}

// ---------------------------------------------------------------- IPv6 inside the tunnel

/// The second conversation, for the family the first one predates.
struct Tcp6 {
    caddr: [u8; 16],
    cport: u16,
    next_in: u32,
    our: u32,
    mode: u8,
    want_up: usize,
    off: usize,
    up: Vec<u8>,
    /// What the other side acknowledged and the room it still has open. The
    /// peer that ignores these sends packets the kernel drops on the floor.
    acked: u32,
    /// The first sequence number the other side will send. Nothing may be
    /// measured against a guess of it: one connection is one frame of
    /// reference, and this is it.
    base: u32,
    win: u16,
    acks: String,
}

/// Every megabyte the test downloads is this byte at this offset, and every
/// megabyte it uploads is checked against it: a checksum at both ends.
/// Parse the inner addresses and the TCP head of a wrapped segment, either family.
fn wire_desc(p: &[u8]) -> String {
    let six = p.len() > 40 && (p[6] == 41 || p[6] == 6) && p.get(40 + 13).is_some();
    let (a, b, base) = if six {
        (&p[8..24], &p[24..40], 40usize)
    } else if p.len() > 20 {
        (&p[12..16], &p[16..20], 20usize)
    } else {
        return format!("short{}", p.len());
    };
    let src: Vec<String> = a.chunks(4).map(|c| u32::from_be_bytes(c.try_into().unwrap()).to_string()).collect();
    let dst: Vec<String> = b.chunks(4).map(|c| u32::from_be_bytes(c.try_into().unwrap()).to_string()).collect();
    let thl = (p[base + 12] >> 4) as usize * 4;
    format!(
        "{} {}->{} sp{} dp{} seq{} ack{} fl{:02x} pl{} win{}",
        if six { "6" } else { "4" },
        src.join("."),
        dst.join("."),
        u16::from_be_bytes([p[base], p[base + 1]]),
        u16::from_be_bytes([p[base + 2], p[base + 3]]),
        u32::from_be_bytes([p[base + 4], p[base + 5], p[base + 6], p[base + 7]]),
        u32::from_be_bytes([p[base + 8], p[base + 9], p[base + 10], p[base + 11]]),
        p[base + 13],
        p.len().saturating_sub(base + thl),
        u16::from_be_bytes([p[base + 14], p[base + 15]]),
    )
}

const BIG_TOTAL: usize = 1_048_576;
const BIG_CHUNK: usize = 1_400;

/// The MSS the guest advertised on the last SYN, capped by what the tunnel
/// can carry. A peer that ignores it sends packets too wide for the interface.
static PEER_MSS: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(1400);

fn mss_opt(seg: &[u8]) -> Option<u16> {
    let doff = ((seg[12] >> 4) as usize) * 4;
    if doff <= 20 || seg.len() < doff {
        return None;
    }
    let mut i = 20;
    let stop = doff.min(seg.len());
    while i + 2 <= stop {
        match seg[i] {
            0 => break,
            1 => i += 1,
            2 if i + 4 <= stop => return Some(u16::from_be_bytes([seg[i + 2], seg[i + 3]])),
            k => {
                let l = seg[i + 1].max(2) as usize;
                let _ = k;
                i += l;
            }
        }
    }
    None
}

fn big_byte(i: usize) -> u8 {
    ((i.wrapping_mul(31).wrapping_add(7)) % 256) as u8
}

fn serve_inner6(packet: &[u8], stats: &mut Stats, tcp: &mut Vec<Tcp6>, outbox: &mut Vec<Vec<u8>>) -> Option<Vec<u8>> {
    if packet.len() < 40 || packet[0] >> 4 != 6 {
        return None;
    }
    let plen = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    if 40 + plen > packet.len() {
        return None;
    }
    let (nh, src, dst) = (packet[6], packet[8..24].to_vec(), packet[24..40].to_vec());
    let body = &packet[40..40 + plen];
    match nh {
        58 => {
            if body.is_empty() || body[0] != 128 {
                return None;
            }
            stats.echo6 += 1;
            let mut reply = body.to_vec();
            reply[0] = 129;
            reply[2..4].copy_from_slice(&0u16.to_be_bytes());
            let sum = sum6(&dst, &src, 58, &reply);
            reply[2..4].copy_from_slice(&sum.to_be_bytes());
            Some(wrap6(&reply, 58, &dst, &src))
        }
        6 => {
            if body.len() < 20 {
                return None;
            }
            stats.seg6 = format!("{:02x}/{}/{}/{}", body[13], body.len() - (body[12] >> 4) as usize * 4, u32::from_be_bytes([body[8], body[9], body[10], body[11]]), u16::from_be_bytes([body[14], body[15]]));
            let reply = serve_tcp6(body, src.clone(), dst.clone(), stats, tcp, outbox)?;
            let extras: Vec<Vec<u8>> = outbox.drain(..).map(|seg| wrap6(&seg, 6, &dst, &src)).collect();
            outbox.extend(extras);
            Some(wrap6(&reply, 6, &dst, &src))
        }
        _ => None,
    }
}

fn serve_tcp6(seg: &[u8], src: Vec<u8>, dst: Vec<u8>, stats: &mut Stats, state: &mut Vec<Tcp6>, outbox: &mut Vec<Vec<u8>>) -> Option<Vec<u8>> {
    if seg.len() < 20 {
        return None;
    }
    let thl = (seg[12] >> 4) as usize * 4;
    let flags = seg[13];
    let cport = u16::from_be_bytes([seg[0], seg[1]]);
    let dport = u16::from_be_bytes([seg[2], seg[3]]);
    if dport != 8080 {
        return None;
    }
    let seq = u32::from_be_bytes([seg[4], seg[5], seg[6], seg[7]]);
    let payload = &seg[thl..];
    // Leading bytes a retransmission repeated; everything below the front of
    // the queue has already been counted.
    let mut skip = 0usize;
    {
        let peer16 = <[u8; 16]>::try_from(src.as_slice()).unwrap_or([0u8; 16]);
        let next = state.iter().find(|t| t.cport == cport && t.caddr == peer16).map_or(0, |t| t.next_in);
    }
    if flags & 0x04 != 0 {
        let keep = |t: &Tcp6| !(t.cport == cport && t.caddr == <[u8; 16]>::try_from(src.as_slice()).unwrap_or([0u8; 16]));
        state.retain(keep);
        return None;
    }
    if flags & 0x02 != 0 && payload.is_empty() {
        stats.mss_seen = format!("{:?} off{} len{} {}", mss_opt(seg), (seg[12] >> 4) * 4, seg.len(), &seg[..seg.len().min(40)].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" "));
        if let Some(m) = mss_opt(seg) {
            PEER_MSS.store(m.min(1400), std::sync::atomic::Ordering::Relaxed);
        }
        state.retain(|t| t.cport != cport);
        if state.len() >= 12 {
            state.remove(0);
        }
        state.push(Tcp6 {
            caddr: src[..].try_into().ok()?,
            cport,
            next_in: seq.wrapping_add(1),
            our: 77_100_001,
            base: seq.wrapping_add(1),
            mode: 0,
            want_up: 0,
            off: 0,
            up: Vec::new(),
            acked: 77_100_001,
            acks: String::new(),
            win: u16::from_be_bytes([seg[14], seg[15]]).max(1220),
        });
        // the SYN-ACK carries options, so the far side knows the tunnel's
        // real segment size instead of guessing the smallest legal one
        let mut synack = tcp6_packet(8080, cport, 77_100_000, seq.wrapping_add(1), 0x12, &[], &dst, &src);
        synack[12] = 8 << 4;
        let mss: u16 = 1360;
        synack.extend_from_slice(&[2, 4, (mss >> 8) as u8, mss as u8, 1, 3, 3, 3, 1, 1, 4, 2]);
        synack[16] = 0;
        synack[17] = 0;
        let sum = sum6(&dst, &src, 6, &synack);
        synack[16] = (sum >> 8) as u8;
        synack[17] = (sum & 0xff) as u8;
        return Some(synack);
    }
    let Ok(peer) = <[u8; 16]>::try_from(src.as_slice()) else { return None; };
    let Some(st) = state.iter_mut().find(|t| t.cport == cport && t.caddr == peer) else {
        // Payload for a connection with no place in the table is payload
        // thrown away; a tunnel that looks busy while losing every byte of it
        // is the worst kind of lie, so count it.
        stats.step = format!("nostate {:02x}/{}", flags, payload.len());
        if !payload.is_empty() {
            stats.orphan += 1;
        }
        return None;
    };
    let came = u32::from_be_bytes([seg[8], seg[9], seg[10], seg[11]]);
    // A reader that hangs up stops being owed a page. Without this the
    // sender of a transfer nobody waits for answers a duplicate
    // acknowledgement forever, and a tunnel busy with a dead download has
    // nothing left for the connection that comes next.
    if flags & 0x01 != 0 && st.mode == 1 {
        st.mode = 4;
        stats.step = String::from("fin-read");
        return Some(tcp6_packet(8080, st.cport, st.our, st.next_in, 0x10, &[], &dst, &src));
    }
    if payload.is_empty() && flags & 0x12 == 0x10 {
        if st.acks.len() < 400 {
            st.acks.push_str(&format!("{}:{} ", came == st.acked, came.wrapping_sub(77_100_001)));
        }
    }
    if (came.wrapping_sub(st.acked) as i32) > 0 {
        st.acked = came;
    }
    let tail: String = st.acks.chars().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect();
    stats.step = format!("seg{}|{}", came.wrapping_sub(77_100_001), tail);
    st.win = u16::from_be_bytes([seg[14], seg[15]]);
    if payload.is_empty() {
        // An acknowledgement of a chunk: the next chunk rides it out, no
        // farther than the window the other side has open under it.
        if st.mode == 4 {
            return None;
        }
        if st.mode == 1 {
            if came == st.acked {
                // The same word twice means a byte went missing. Put that one
                // byte's segment back on the wire, not the window behind it:
                // go-back-N under a lossy link is how a megabyte becomes
                // seventeen and the tunnel carries nothing else.
                stats.big_no += 1;
                st.our = st.acked;
                let one = big_segment(st, &dst, &src, stats, st.win as usize);
                return if one.is_empty() { None } else { Some(one) };
            }
            let run = chunk_run(st, &dst, &src, stats, outbox);
            return if run.is_empty() { None } else { Some(run) };
        }
        stats.step = format!("empty-mode{}", st.mode);
        return None;
    }
    // Acknowledge in-order bytes and nothing else. A number past a gap is a
    // lie, and a kernel that sees one it did not send throws the segment out
    // and answers with a challenge of its own, which is how a connection
    // that looked perfectly healthy ends up stuck forever at one sequence.
    let gap = seq.wrapping_sub(st.next_in) as i32;
    if gap != 0 {
        if gap > 0 {
            // Out of the front of the queue: repeat the last honest word, and
            // let the sender's own recovery do the rest.
            stats.big_no += 1;
            return Some(tcp6_packet(8080, st.cport, st.our, st.next_in, 0x10, &[], &dst, &src));
        }
        // Overlaps bytes already taken: the front of the segment is a repeat,
        // and only what stands past the queue is new. Appending the whole of a
        // retransmission is how a megabyte arrives with its own echo inside it
        // and a digest that matches nothing.
        let end = seq.wrapping_add(payload.len() as u32);
        if (end.wrapping_sub(st.next_in) as i32) > 0 {
            let seen = (st.next_in.wrapping_sub(seq) as usize).min(payload.len());
            st.next_in = end;
            stats.step = format!("tail{}", payload.len() - seen);
            skip = seen;
        } else {
            stats.step = format!("dup{}", payload.len());
            return Some(tcp6_packet(8080, st.cport, st.our, st.next_in, 0x10, &[], &dst, &src));
        }
    } else {
        st.next_in = seq.wrapping_add(payload.len() as u32);
    }
    stats.step = format!("in{}:{}", flags, payload.len());
    if st.mode == 2 {
        let body = &payload[skip..];
        let total = if st.want_up > 0 { st.want_up } else { BIG_TOTAL };
        let want = (total - st.up.len()).min(body.len());
        st.up.extend_from_slice(&body[..want]);
        stats.up_rx = st.up.len() as u64;
        if st.up.len() > total {
            st.up.truncate(total);
        }
        if flags & 0x01 != 0 || st.up.len() >= total {
            stats.up_rx = st.up.len() as u64;
            stats.up_sha = hex(&sha256(&st.up));

            stats.up_sha64k = hex(&sha256(&st.up[..st.up.len().min(65536)]));
            stats.up_ok = 1;
            let body = format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}\n", stats.up_sha.len(), stats.up_sha);
            st.mode = 3;
            let reply = tcp6_packet(8080, st.cport, st.our, st.next_in, 0x18, body.as_bytes(), &dst, &src);
            st.our = st.our.wrapping_add(body.len() as u32);
            return Some(reply);
        }
        let reply = tcp6_packet(8080, st.cport, st.our, st.next_in, 0x10, &[], &dst, &src);
        return Some(reply);
    }
    let text = String::from_utf8_lossy(&payload[skip..]).into_owned();
    stats.http += 1;
    if text.starts_with("POST ") {
        // A push: take the promised length out of the headers, keep whatever
        // body already rode with them, and let the mode-2 path above collect
        // the rest one acknowledgement at a time.
        let head_end = text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(0);
        let rest = &payload[skip..];
        let total = text[..head_end]
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length:").or_else(|| l.strip_prefix("content-length:")))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(BIG_TOTAL);
        st.want_up = total;
        st.up = rest[head_end..].to_vec();
        st.mode = 2;
        stats.step = String::from("push");
        stats.up_rx = st.up.len() as u64;
        return Some(tcp6_packet(8080, st.cport, st.our, st.next_in, 0x10, &[], &dst, &src));
    }
    if text.starts_with("GET /big") {
        stats.step = String::from("big");
        st.mode = 1;
        return Some(chunk_run(st, &dst, &src, stats, outbox));
    }
    st.mode = 3;
    let body = format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}", PAGE.len());
    let reply = tcp6_packet(8080, st.cport, st.our, st.next_in, 0x18, body.as_bytes(), &dst, &src);
    st.our = st.our.wrapping_add(body.len() as u32);
    Some(reply)
}

/// As many pieces as the window and a run limit allow, on one acknowledgement:
/// a stop-and-go sender would move the megabyte at the pace of a timer.
fn chunk_run(st: &mut Tcp6, dst: &[u8], src: &[u8], stats: &mut Stats, outbox: &mut Vec<Vec<u8>>) -> Vec<u8> {
    let mut first = None;
    for _ in 0..1 {
        // Both cursors in our own space: bytes put on the wire minus bytes
        // the other side says it has read. Measured across the two sequence
        // spaces at once, a fresh connection reports a full window and the
        // first segment of a terabyte is never sent.
        let inflight = (st.our.wrapping_sub(st.acked) as i64).max(0) as usize;
        let room = (st.win as usize).saturating_sub(inflight);
        if room < 1220 {
            if first.is_none() {
                stats.big_no += 1;
                stats.win_seen = st.win;
                let tail: String = st.acks.chars().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect();
                stats.step = format!("room{}:win{}:ack{}|{}", room, st.win, st.acked.wrapping_sub(77_100_001), tail);
            }
            break;
        }
        let seg = big_segment(st, dst, src, stats, room);
        if seg.is_empty() {
            break;
        }
        if first.is_none() {
            first = Some(seg);
        } else {
            outbox.push(seg);
        }
    }
    first.unwrap_or_default()
}

/// The next piece of the megabyte, or the closing FIN of it. The position
/// chases the acknowledgement rather than a private cursor: a lost segment
/// is answered by the next duplicate acknowledgement with the same bytes,
/// which is the whole of loss recovery for a sender this simple.
fn big_segment(st: &mut Tcp6, dst: &[u8], src: &[u8], stats: &mut Stats, room: usize) -> Vec<u8> {
    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {BIG_TOTAL}\r\nConnection: close\r\n\r\n");
    // The byte to send next is the one at our own sequence number, not the
    // one the other side has read up to: measuring fresh bytes from the
    // acknowledgement makes every segment of a run carry the same bytes at
    // different numbers, and the reader sits on a hole behind a wall of
    // duplicate acknowledgements. Recovery rewinds our number to the lost
    // byte instead, which is the whole of go-back-N for a sender this simple.
    let hole = st.our.wrapping_sub(77_100_001) as usize;
    stats.step = format!("seg{}@{}", hole, room);
    if hole >= head.len() + BIG_TOTAL {
        st.off = BIG_TOTAL;
        if st.mode == 4 {
            return Vec::new();
        }
        st.mode = 4;
        let reply = tcp6_packet(8080, st.cport, st.our, st.next_in, 0x19, &[], dst, src);
        st.our = st.our.wrapping_add(1);
        return reply;
    }
    let mss = PEER_MSS.load(std::sync::atomic::Ordering::Relaxed) as usize;
    let cap = mss.min(BIG_CHUNK).min(room);
    let mut bytes: Vec<u8> = Vec::with_capacity(cap + head.len());
    let mut at = 0usize;
    if hole < head.len() {
        bytes.extend_from_slice(head.as_bytes());
        at = head.len();
    }
    let first = hole < head.len();
    let off = hole.saturating_sub(head.len());
    let want = if first { cap - (head.len() - hole) } else { cap };
    let end = (off + want).min(BIG_TOTAL);
    bytes.extend((off..end).map(big_byte));
    let _ = at;
    st.off = end;
    stats.big_tx += 1;
    let reply = tcp6_packet(8080, st.cport, st.our, st.next_in, if end >= BIG_TOTAL { 0x19 } else { 0x18 }, &bytes, dst, src);
    st.our = st.our.wrapping_add(bytes.len() as u32);
    reply
}

fn wrap6(payload: &[u8], nh: u8, src: &[u8], dst: &[u8]) -> Vec<u8> {
    let mut p = vec![0u8; 40];
    p[0] = 0x60;
    p[4..6].copy_from_slice(&(payload.len() as u16).to_be_bytes());
    p[6] = nh;
    p[7] = 64;
    p[8..24].copy_from_slice(src);
    p[24..40].copy_from_slice(dst);
    p.extend_from_slice(payload);
    p
}

fn tcp6_packet(sport: u16, dport: u16, seq: u32, ack: u32, flags: u8, payload: &[u8], src: &[u8], dst: &[u8]) -> Vec<u8> {
    let mut p = vec![0u8; 20];
    p[0..2].copy_from_slice(&sport.to_be_bytes());
    p[2..4].copy_from_slice(&dport.to_be_bytes());
    p[4..8].copy_from_slice(&seq.to_be_bytes());
    p[8..12].copy_from_slice(&ack.to_be_bytes());
    p[12] = 5 << 4;
    p[13] = flags;
    p[14..16].copy_from_slice(&65535u16.to_be_bytes());
    p.extend_from_slice(payload);
    let sum = sum6(src, dst, 6, &p);
    p[16..18].copy_from_slice(&sum.to_be_bytes());
    p
}

fn sum6(src: &[u8], dst: &[u8], nh: u8, body: &[u8]) -> u16 {
    let mut sum = 0u32;
    for a in [src, dst] {
        let mut i = 0;
        while i + 1 < a.len() {
            sum += ((a[i] as u32) << 8) | a[i + 1] as u32;
            i += 2;
        }
    }
    let len = body.len() as u32;
    sum += (len >> 16) + (len & 0xffff);
    sum += nh as u32;
    let mut i = 0;
    while i + 1 < body.len() {
        sum += ((body[i] as u32) << 8) | body[i + 1] as u32;
        i += 2;
    }
    if i < body.len() {
        sum += (body[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256, the whole of it: the peer has no crypto crate and needs this one.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let bits = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(v);
        }
    }
    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}
