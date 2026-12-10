use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::CONTROL;

const ANSWER: Duration = Duration::from_secs(10);

pub struct Reply {
    pub status: i32,
    pub text: String,
}

pub fn request(args: &[String]) -> Result<Reply, String> {
    let mut stream = UnixStream::connect(CONTROL).map_err(|e| format!("cannot reach launchd at {CONTROL}: {e}"))?;
    let _ = stream.set_read_timeout(Some(ANSWER));
    let body = args.join("\0");
    let mut message = (body.len() as u32).to_le_bytes().to_vec();
    message.extend_from_slice(body.as_bytes());
    stream.write_all(&message).map_err(|e| format!("cannot talk to launchd: {e}"))?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| match e.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => format!("launchd did not answer within {} s", ANSWER.as_secs()),
        _ => format!("no answer from launchd: {e}"),
    })?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, rest) = text.split_once('\n').ok_or("launchd closed the connection without answering")?;
    let status = head.trim().parse().map_err(|_| String::from("launchd sent an answer that does not parse"))?;
    Ok(Reply { status, text: rest.to_string() })
}

pub fn absolute(path: &str) -> String {
    if path.starts_with('/') {
        return path.to_string();
    }
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| String::from("/"));
    let mut parts: Vec<&str> = Vec::new();
    for p in cwd.split('/').chain(path.split('/')) {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}
