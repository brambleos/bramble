use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

pub const MAX_SERVICES: usize = 16;
pub const SSHD_PORT: u16 = 22;

#[derive(Clone, PartialEq, Debug)]
pub struct Service {
    pub proto: u8,
    pub port: u16,
    pub sshd: bool,
    pub allow: bool,
}

impl Service {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s == "sshd" || s == "ssh" {
            return Some(Self { proto: 6, port: SSHD_PORT, sshd: true, allow: true });
        }
        let (port, proto) = match s.split_once('/') {
            Some((p, "tcp")) => (p, 6),
            Some((p, "udp")) => (p, 17),
            Some(_) => return None,
            None => (s, 6),
        };
        let port: u16 = port.parse().ok().filter(|p| *p > 0)?;
        Some(Self { proto, port, sshd: false, allow: true })
    }

    pub fn spec(&self) -> String {
        if self.sshd { "sshd".to_string() } else { format!("{}/{}", self.port, self.kind()) }
    }

    fn kind(&self) -> &'static str {
        if self.proto == 17 { "udp" } else { "tcp" }
    }

    pub fn name(&self) -> String {
        if self.sshd { "Remote Login (SSH)".to_string() } else { format!("{} port {}", self.kind().to_uppercase(), self.port) }
    }

    pub fn port_text(&self, sshd_port: u16) -> String {
        format!("{} {}", self.kind().to_uppercase(), if self.sshd { sshd_port } else { self.port })
    }

    fn same(&self, other: &Self) -> bool {
        self.sshd == other.sshd && (self.sshd || (self.proto, self.port) == (other.proto, other.port))
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Firewall {
    pub enabled: bool,
    pub block_all: bool,
    pub stealth: bool,
    pub services: Vec<Service>,
}

impl Default for Firewall {
    fn default() -> Self {
        Self { enabled: false, block_all: false, stealth: false, services: vec![Service { proto: 6, port: SSHD_PORT, sshd: true, allow: true }] }
    }
}

fn yes(v: &str) -> Option<bool> {
    match v.trim() {
        "yes" | "on" | "1" | "true" => Some(true),
        "no" | "off" | "0" | "false" => Some(false),
        _ => None,
    }
}

impl Firewall {
    pub fn parse(text: &str) -> Self {
        let mut f = Self { services: Vec::new(), ..Self::default() };
        let mut listed = false;
        for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            let Some((k, v)) = line.split_once('=') else { continue };
            match (k.trim(), yes(v)) {
                ("enabled", Some(b)) => f.enabled = b,
                ("blockall", Some(b)) => f.block_all = b,
                ("stealth", Some(b)) => f.stealth = b,
                ("allow" | "block", _) => {
                    listed = true;
                    if let Some(mut s) = Service::parse(v)
                        && f.services.len() < MAX_SERVICES
                        && !f.services.iter().any(|x| x.same(&s))
                    {
                        s.allow = k.trim() == "allow";
                        f.services.push(s);
                    }
                }
                _ => {}
            }
        }
        if !listed {
            f.services = Self::default().services;
        }
        f
    }

    pub fn text(&self) -> String {
        let on = |b: bool| if b { "yes" } else { "no" };
        let mut t = format!(
            "# Bramble firewall: System Settings > Network > Firewall, socketfilterfw(8) and pfctl -e and -d\nenabled={}\nblockall={}\nstealth={}\n",
            on(self.enabled),
            on(self.block_all),
            on(self.stealth)
        );
        if self.services.is_empty() {
            t += "allow=\n";
        }
        for s in &self.services {
            t += &format!("{}={}\n", if s.allow { "allow" } else { "block" }, s.spec());
        }
        t
    }

    pub fn find(&self, spec: &str) -> Option<usize> {
        let s = Service::parse(spec)?;
        self.services.iter().position(|x| x.same(&s))
    }

    pub fn add(&mut self, spec: &str) -> Result<bool, String> {
        let s = Service::parse(spec).ok_or_else(|| format!("{spec}: give sshd, or a port such as 8080/tcp or 5353/udp"))?;
        if let Some(k) = self.services.iter().position(|x| x.same(&s)) {
            let was = self.services[k].allow;
            self.services[k].allow = true;
            return Ok(!was);
        }
        if self.services.len() >= MAX_SERVICES {
            return Err(format!("at most {MAX_SERVICES} services can be listed"));
        }
        self.services.push(s);
        Ok(true)
    }

    pub fn remove(&mut self, spec: &str) -> Result<(), String> {
        let k = self.find(spec).ok_or_else(|| format!("{spec} is not in the list"))?;
        self.services.remove(k);
        Ok(())
    }

    pub fn set_allow(&mut self, spec: &str, allow: bool) -> Result<(), String> {
        let k = self.find(spec).ok_or_else(|| format!("{spec} is not in the list"))?;
        self.services[k].allow = allow;
        Ok(())
    }

    pub fn anchor(&self, sshd_port: u16) -> String {
        let mut t = String::from(if self.stealth { "block drop in all\n" } else { "block return in all\n" });
        t += "pass in quick proto udp from any to any port 5353 keep state label \"bonjour\"\n";
        if !self.stealth {
            t += "pass in quick inet proto icmp all icmp-type echoreq keep state label \"ping\"\n";
            t += "pass in quick inet6 proto icmp6 all icmp6-type echoreq keep state label \"ping\"\n";
        }
        if !self.block_all {
            for s in self.services.iter().filter(|s| s.allow) {
                let port = if s.sshd { sshd_port } else { s.port };
                t += &format!("pass in quick proto {} from any to any port {port} keep state label \"{}\"\n", s.kind(), s.spec());
            }
        }
        t
    }
}

pub const DEFAULT_CONF: &str = "# /etc/pf.conf: Bramble's packet filter rules, in the pf.conf(5) language.
# Bramble keeps this file on the SD card and loads it at every start. After
# changing it, run pfctl -f /etc/pf.conf to use the new rules and keep them.
# The filter is off until you turn it on in System Settings > Network >
# Firewall, with socketfilterfw --setglobalstate on, or with pfctl -e.
#
# DHCP, DHCPv6, neighbour discovery and router advertisements always pass,
# and so do replies to connections already made. The console and local
# sockets never reach the filter.

set skip on lo0
set block-policy return

# What System Settings > Network > Firewall allows: incoming connections
# are blocked except to the allowed services, such as SSH.
anchor \"com.bramble.firewall\"

# Let this computer start connections, and let the replies back in.
pass out all keep state
";
