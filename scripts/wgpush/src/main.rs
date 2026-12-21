//! One test step: post a file over plain TCP to an address the tunnel owns,
//! and print what comes back. The peer echoes the checksum of the bytes it
//! took, so one line of output proves both directions of the second family.
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(addr), Some(path)) = (args.next(), args.next()) else {
        eprintln!("usage: wgpush ADDR:PORT FILE");
        std::process::exit(2);
    };
    let body = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let url = format!("/up");
    let head = format!(
        "POST {url} HTTP/1.1\r\nHost: tunnel\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let sa: SocketAddr = addr.parse().unwrap_or_else(|e| panic!("{addr}: {e}"));
    let mut sock = TcpStream::connect(sa).unwrap_or_else(|e| panic!("connect {addr}: {e}"));
    sock.write_all(head.as_bytes()).unwrap();
    sock.write_all(&body).unwrap();
    sock.shutdown(std::net::Shutdown::Write).unwrap();
    let mut answer = Vec::new();
    sock.read_to_end(&mut answer).unwrap();
    let text = String::from_utf8_lossy(&answer).into_owned();
    match text.rsplit_once("\r\n\r\n") {
        Some((_, body)) => println!("{}", body.trim()),
        None => eprintln!("no answer: {text:?}"),
    }
}
