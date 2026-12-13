use alloc::format;
use alloc::string::String;

use crate::accounts::Account;

struct System {
    name: &'static str,
    id: u32,
    about: &'static str,
}

const LIST: [System; 1] = [System { name: "_www", id: 70, about: "World Wide Web Server" }];
const HOME: &str = "/var/empty";
const SHELL: &str = "/bin/false";

fn free(s: &System, taken: &[Account]) -> bool {
    !taken.iter().any(|a| a.name == s.name || a.uid == s.id || a.gid == s.id)
}

pub fn passwd(taken: &[Account]) -> String {
    LIST.iter().filter(|s| free(s, taken)).map(|s| format!("{}:*:{}:{}:{}:{HOME}:{SHELL}\n", s.name, s.id, s.id, s.about)).collect()
}

pub fn group(taken: &[Account]) -> String {
    LIST.iter().filter(|s| free(s, taken)).map(|s| format!("{}:x:{}:\n", s.name, s.id)).collect()
}

pub fn id(name: &str) -> Option<u32> {
    if name == "root" {
        return Some(0);
    }
    if let Ok(n) = name.parse() {
        return Some(n);
    }
    let taken = crate::accounts::list();
    taken.iter().find(|a| a.name == name).map(|a| a.uid).or_else(|| LIST.iter().find(|s| s.name == name && free(s, &taken)).map(|s| s.id))
}
