pub mod bplist;
pub mod client;
pub mod clock;
pub mod kmsg;
pub mod mdns;
pub mod plist;
pub mod sys;

pub const CONTROL: &str = "/var/run/launchd.sock";
pub const SYSLOG: &str = "/dev/log";
pub const SYSTEM_LOG: &str = "/var/log/system.log";
pub const ROTATED: usize = 5;
