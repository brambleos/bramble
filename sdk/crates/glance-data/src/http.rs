use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);
const AGENT: &str = "Bramble-Glance/1.0";
const MAX_REPLY: usize = 1 << 20;

#[cfg(feature = "tls")]
pub const SCHEME: &str = "https";
#[cfg(not(feature = "tls"))]
pub const SCHEME: &str = "http";

pub struct Reply {
    pub status: u16,
    pub body: String,
}

pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn split(url: &str) -> Result<(bool, &str, u16, &str), String> {
    let (tls, rest) = match url.split_once("://") {
        Some(("https", r)) => (true, r),
        Some(("http", r)) => (false, r),
        _ => return Err(format!("unsupported address {url}")),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| format!("bad port in {url}"))?),
        None => (authority, if tls { 443 } else { 80 }),
    };
    Ok((tls, host, port, path))
}

pub fn unreachable(e: &str) -> bool {
    e.contains("could not look up") || e.contains("could not connect") || e.contains("did not answer")
}

fn left(deadline: Instant) -> Result<Duration, String> {
    let now = Instant::now();
    if now >= deadline { Err(String::from("did not answer within 10 seconds")) } else { Ok(deadline - now) }
}

fn connect(host: &str, port: u16, deadline: Instant) -> Result<TcpStream, String> {
    let mut addrs: Vec<SocketAddr> = (host, port).to_socket_addrs().map_err(|_| format!("could not look up {host}"))?.collect();
    if addrs.is_empty() {
        return Err(format!("could not look up {host}"));
    }
    addrs.sort_by_key(|a| !a.is_ipv4());
    let mut last = String::new();
    for a in &addrs {
        match TcpStream::connect_timeout(a, left(deadline)?) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("could not connect to {host}: {last}"))
}

fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()))
}

fn unchunk(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    loop {
        let line = data.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&data[..line]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        data = &data[line + 2..];
        if size == 0 {
            return Some(out);
        }
        if data.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn body(buf: &[u8], end: bool) -> Option<Vec<u8>> {
    let at = head_end(buf)?;
    let head = std::str::from_utf8(&buf[..at]).ok()?;
    let rest = &buf[at..];
    if header(head, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked")) {
        return if end || rest.ends_with(b"0\r\n\r\n") { unchunk(rest) } else { None };
    }
    match header(head, "content-length").and_then(|v| v.parse::<usize>().ok()) {
        Some(n) if rest.len() >= n => Some(rest[..n].to_vec()),
        Some(_) => None,
        None => end.then(|| rest.to_vec()),
    }
}

fn exchange<S: Read + Write>(s: &mut S, limit: fn(&mut S, Duration), request: &str, deadline: Instant) -> Result<(u16, Vec<u8>), String> {
    s.write_all(request.as_bytes()).map_err(|e| format!("could not send the request: {e}"))?;
    let _ = s.flush();
    let mut buf = Vec::with_capacity(16 << 10);
    let mut chunk = vec![0u8; 16 << 10];
    let done = loop {
        if let Some(b) = body(&buf, false) {
            break b;
        }
        limit(s, left(deadline)?);
        match s.read(&mut chunk) {
            Ok(0) => break body(&buf, true).ok_or_else(|| String::from("the reply was cut short"))?,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => break body(&buf, true).ok_or_else(|| String::from("the reply was cut short"))?,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err(String::from("did not answer within 10 seconds")),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(tls_reason(&e.to_string())),
        }
        if buf.len() > MAX_REPLY {
            return Err(String::from("the reply was too long"));
        }
    };
    let head = std::str::from_utf8(&buf[..head_end(&buf).unwrap_or(0)]).unwrap_or("");
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| String::from("the reply was not HTTP"))?;
    Ok((status, done))
}

fn tls_reason(e: &str) -> String {
    if e.contains("NotValidYet") || e.contains("Expired") { String::from("the secure connection failed because the clock is wrong") } else { format!("the connection failed: {e}") }
}

fn limit_tcp(s: &mut TcpStream, d: Duration) {
    let _ = s.set_read_timeout(Some(d));
    let _ = s.set_write_timeout(Some(d));
}

#[cfg(feature = "tls")]
fn limit_tls(s: &mut rustls::StreamOwned<rustls::ClientConnection, TcpStream>, d: Duration) {
    limit_tcp(&mut s.sock, d);
}

#[cfg(feature = "tls")]
fn tls_config() -> Result<std::sync::Arc<rustls::ClientConfig>, String> {
    use std::sync::{Arc, OnceLock};
    static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            rustls::ClientConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])
                .map(|b| Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
                .map_err(|e| format!("secure connections are not available: {e}"))
        })
        .clone()
}

#[cfg(feature = "tls")]
fn secure(sock: TcpStream, host: &str, request: &str, deadline: Instant) -> Result<(u16, Vec<u8>), String> {
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| format!("bad host name {host}"))?;
    let conn = rustls::ClientConnection::new(tls_config()?, name).map_err(|e| format!("the secure connection failed: {e}"))?;
    exchange(&mut rustls::StreamOwned::new(conn, sock), limit_tls, request, deadline)
}

#[cfg(not(feature = "tls"))]
fn secure(_: TcpStream, _: &str, _: &str, _: Instant) -> Result<(u16, Vec<u8>), String> {
    Err(String::from("secure connections are not built in"))
}

pub fn get(url: &str) -> Result<Reply, String> {
    let (tls, host, port, path) = split(url)?;
    let deadline = Instant::now() + TIMEOUT;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {AGENT}\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n");
    let mut sock = connect(host, port, deadline)?;
    let (status, raw) = if tls { secure(sock, host, &request, deadline)? } else { exchange(&mut sock, limit_tcp, &request, deadline)? };
    let body = String::from_utf8(raw).map_err(|_| String::from("the reply was not text"))?;
    Ok(Reply { status, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies() {
        let r = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(body(r, false).as_deref(), Some(&b"hello world"[..]));
        assert_eq!(body(&r[..r.len() - 4], false), None);
        let r = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcdef";
        assert_eq!(body(r, false).as_deref(), Some(&b"abc"[..]));
        assert_eq!(split("https://a.b:8443/x?y=1").unwrap(), (true, "a.b", 8443, "/x?y=1"));
        assert_eq!(encode("São Paulo/x"), "S%C3%A3o%20Paulo%2Fx");
    }
}
