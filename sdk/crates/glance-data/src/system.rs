use std::fs;

use crate::SystemInfo;

const THERMAL: &str = "/sys/class/thermal/thermal_zone0/temp";

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn ctl(req: &str) -> Option<String> {
    const DESK_CTL: u64 = 1039;
    let mut cap = 1024usize;
    loop {
        let mut buf = vec![0u8; cap];
        let n: i64;
        unsafe {
            core::arch::asm!(
                "svc #0",
                inlateout("x0") req.as_ptr() as u64 => n,
                in("x1") req.len() as u64,
                in("x2") buf.as_mut_ptr() as u64,
                in("x3") cap as u64,
                in("x8") DESK_CTL,
                options(nostack)
            )
        };
        if n < 0 {
            return None;
        }
        if n as usize <= cap {
            buf.truncate(n as usize);
            return Some(String::from_utf8_lossy(&buf).into_owned());
        }
        cap = n as usize;
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn ctl(req: &str) -> Option<String> {
    const DESK_CTL: u64 = 1039;
    let mut cap = 1024usize;
    loop {
        let mut buf = vec![0u8; cap];
        let n: i64;
        unsafe {
            core::arch::asm!(
                "syscall",
                inlateout("rax") DESK_CTL => n,
                in("rdi") req.as_ptr() as u64,
                in("rsi") req.len() as u64,
                in("rdx") buf.as_mut_ptr() as u64,
                out("rcx") _,
                out("r11") _,
                options(nostack)
            )
        };
        if n < 0 {
            return None;
        }
        if n as usize <= cap {
            buf.truncate(n as usize);
            return Some(String::from_utf8_lossy(&buf).into_owned());
        }
        cap = n as usize;
    }
}

#[cfg(not(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64"))))]
fn ctl(_: &str) -> Option<String> {
    None
}

pub fn bars(rssi: i32) -> u8 {
    match rssi {
        r if r >= -60 => 3,
        r if r >= -72 => 2,
        _ => 1,
    }
}

pub fn wifi(text: &str) -> Option<(String, u8)> {
    let value = |k: &str| text.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('\t'))).unwrap_or("");
    let network = value("network");
    if text.starts_with("error") || network.is_empty() {
        return None;
    }
    Some((network.to_string(), value("rssi").parse().map_or(3, bars)))
}

pub fn ip(if_inet: &str) -> Option<String> {
    if_inet
        .lines()
        .filter_map(|l| l.split_once(' '))
        .filter(|(name, _)| *name != "lo")
        .find_map(|(_, a)| a.split('/').next().filter(|a| !a.is_empty() && !a.starts_with("127.") && *a != "0.0.0.0"))
        .map(str::to_string)
}

pub fn uptime(text: &str) -> u64 {
    text.split_whitespace().next().and_then(|s| s.parse::<f64>().ok()).map_or(0, |s| s as u64)
}

pub fn read() -> SystemInfo {
    SystemInfo {
        wifi: ctl("wifi").as_deref().and_then(wifi),
        ip: ip(&fs::read_to_string("/proc/net/if_inet").unwrap_or_default()),
        cpu_temp_c: fs::read_to_string(THERMAL).ok().and_then(|t| t.trim().parse::<f32>().ok()).map(|m| m / 1000.0),
        uptime_secs: uptime(&fs::read_to_string("/proc/uptime").unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(wifi("chip\tBCM43455\nmac\taa:bb\nrssi\t-65\nnetwork\tHome Net\njoining\t\n"), Some((String::from("Home Net"), 2)));
        assert_eq!(wifi("chip\tsimulated\nmac\tx\nrssi\t\nnetwork\t\njoining\t\n"), None);
        assert_eq!(wifi("error\tno Wi-Fi chip\n"), None);
        assert_eq!(ip("lo 127.0.0.1/8\neth0 10.0.2.15/24\n").as_deref(), Some("10.0.2.15"));
        assert_eq!(ip(""), None);
        assert_eq!(uptime("1234.56 789.00\n"), 1234);
    }
}
