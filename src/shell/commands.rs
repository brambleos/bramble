use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::cmp::Ordering;
use core::fmt::Write as _;

use super::net;
use super::pkg::card;
use super::pattern::{self, Mode, Regex};
use super::{Action, Poll, Tick, Utf8, Want};
use crate::accounts::{self, Account};
use crate::fiber;
use crate::vfs::{self, Error, Kind, Node, ROOT, Vfs};
#[cfg(not(feature = "wyse"))]
use crate::{clock, console, heap, print, println, sha512, timer, usb};
#[cfg(feature = "wyse")]
use crate::{clock, console, heap, print, println, sha512, timer, usb};

pub(super) const OUT_MAX: usize = 8 << 20;
const CHUNK: usize = 512;
const TERMINAL_MAX: usize = 1 << 20;
const COPY_STEP: usize = 4 << 20;

#[derive(Clone, Copy)]
pub struct Info {
    pub board: &'static str,
    pub ram_bytes: u64,
    pub boot: u64,
}

pub enum Out {
    Console,
    Buffer(Vec<u8>),
}

pub struct Ctx<'a> {
    pub pid: u32,
    pub user: Account,
    pub cwd: &'a mut String,
    pub oldpwd: &'a mut String,
    pub env: &'a mut Vec<(String, String)>,
    pub status: i32,
    pub history: &'a mut Vec<String>,
    pub info: &'a Info,
    pub tick: Tick<'a>,
    pub action: Option<Action>,
    pub logout: bool,
    pub interrupted: bool,
    pub overflow: bool,
    pub keep_interrupt: bool,
}

pub fn set_env(env: &mut Vec<(String, String)>, name: &str, value: &str) {
    match env.iter_mut().find(|(k, _)| k == name) {
        Some(slot) => slot.1 = value.to_string(),
        None => env.push((name.to_string(), value.to_string())),
    }
}

macro_rules! out {
    ($ctx:expr, $out:expr, $($arg:tt)*) => { $ctx.emit($out, format!($($arg)*).as_bytes()) };
}

impl Ctx<'_> {
    pub fn interrupt(&mut self) {
        if !self.interrupted {
            println!("^C");
            self.interrupted = true;
        }
    }

    fn listen(&self) -> Want {
        if self.keep_interrupt { Want::Quiet } else { Want::Signal }
    }

    pub fn poll(&mut self) -> bool {
        let want = self.listen();
        if !self.interrupted && matches!((self.tick)(None, want), Poll::Interrupt | Poll::Hangup) {
            self.interrupt();
        }
        self.interrupted
    }

    pub fn sleep_until(&mut self, until: u64) {
        while !self.interrupted && timer::now() < until {
            let want = self.listen();
            if matches!((self.tick)(Some(until), want), Poll::Interrupt | Poll::Hangup) {
                self.interrupt();
            }
        }
    }

    pub fn emit(&mut self, out: &mut Out, data: &[u8]) -> bool {
        if self.interrupted {
            return false;
        }
        match out {
            Out::Buffer(b) => {
                let take = data.len().min(OUT_MAX - b.len());
                if b.try_reserve(take).is_err() || take < data.len() {
                    if !self.overflow {
                        println!("sh: output over {} MiB was cut short", OUT_MAX >> 20);
                        self.overflow = true;
                    }
                    return false;
                }
                b.extend_from_slice(data);
                true
            }
            Out::Console => {
                let mut rest = data;
                while !rest.is_empty() {
                    let (chunk, left) = rest.split_at(whole(rest, CHUNK));
                    rest = left;
                    console::print_bytes(chunk);
                    if self.poll() {
                        return false;
                    }
                }
                true
            }
        }
    }

    pub fn end(&self, status: i32) -> i32 {
        if self.interrupted { 130 } else { status }
    }

    pub fn ids(&self) -> (u32, u32) {
        (self.user.uid, self.user.gid)
    }

    fn var(&self, name: &str) -> Option<&str> {
        self.env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    fn set_var(&mut self, name: &str, value: &str) {
        set_env(self.env, name, value);
    }
}

pub type Cmd = fn(&mut Ctx, &[String], Option<&[u8]>, &mut Out) -> i32;

pub const COMMANDS: &[(&str, &str, &str, Cmd)] = &[
    ("[", "EXPRESSION ]", "same as test", bracket),
    (":", "", "do nothing, successfully", true_),
    #[cfg(feature = "wyse")]
    ("acpi", "save [SIGNATURE] | list | eval \\PATH | temp | report", "read the firmware's ACPI tables (root only)", super::acpi::acpi),
    ("adduser", "NAME", "add a user (root only)", super::users::adduser),
    ("afplay", "[-q] FILE.wav...", "play WAV sound files (same as play)", super::sound::play),
    ("aplay", "[-q] FILE.wav...", "play WAV sound files (same as play)", super::sound::play),
    ("arch", "", "print the machine hardware name", super::more::arch),
    ("base64", "[-d] [-w COLS] [FILE]", "encode or decode base64", base64),
    ("basename", "NAME [SUFFIX]", "strip the directory and suffix from a name", basename),
    #[cfg(feature = "qemu")]
    ("blk", "sum NAME LBA COUNT [PASSES] | fill NAME LBA COUNT SEED", "test block device reads and writes", super::lsblk::blk),
    #[cfg(not(feature = "wyse"))]
    ("bluetooth", "status | on | off | scan | devices | connect ADDRESS | disconnect ADDRESS | forget ADDRESS", "show, find, pair and connect Bluetooth keyboards and mice", super::bluetooth::bluetooth),
    #[cfg(feature = "wyse")]
    ("bluetooth", "status | on | off | scan | devices | connect ADDRESS | disconnect ADDRESS | forget ADDRESS", "show, find, pair and connect Bluetooth keyboards and mice", bluetooth),
    ("cal", "[MONTH YEAR]", "print a calendar of a month", super::extra::cal),
    ("cat", "[-n] [FILE]...", "print files; with no file, type text and end with Ctrl-D", cat),
    ("cd", "[DIR]", "change the working directory", cd),
    ("chmod", "[-R] MODE FILE...", "change file modes, e.g. 755 or u+x", chmod),
    ("chsh", "[-s SHELL] [USER]", "show or change the login shell, one listed in /etc/shells", super::users::chsh),
    ("cksum", "[FILE]...", "print CRC checksums and byte counts", super::extra::cksum),
    ("clear", "", "clear the screen", clear),
    ("cmp", "FILE1 FILE2", "compare two files byte by byte", super::more::cmp),
    ("column", "[-t] [-s SEPS] [FILE]...", "columnate a list", super::extra::column),
    ("comm", "[-1] [-2] [-3] FILE1 FILE2", "compare two sorted files line by line", super::more::comm),
    ("command", "[-v] NAME [ARG]...", "run a command, or with -v print where it is", super::script::command),
    ("cp", "[-r] SOURCE... DEST", "copy files and directories", cp),
    ("curl", "[-fLsS] [-o FILE] URL", "fetch a web page (http only) to the output or a file", net::curl),
    ("cut", "-d DELIM -f LIST | -c LIST [-s] [FILE]...", "print selected fields or characters", cut),
    ("date", "[-u] [-d DATE] [-s DATE] [+FORMAT]", "print or set the date and time", date),
    ("deluser", "NAME", "delete a user, keeping their home folder (root only)", super::users::deluser),
    ("df", "[-h]", "show free space on the file system", df),
    ("dirname", "NAME...", "strip the last part of a path", dirname),
    ("dmesg", "[save]", "print the kernel log, or save it as kernel.log on the start-up disk", dmesg),
    ("du", "[-a] [-h] [-s] [PATH]...", "show the space used by files", du),
    ("echo", "[-n] [-e] [TEXT]...", "print the arguments", echo),
    ("env", "[NAME=VALUE]... [COMMAND]", "print the environment or run a command with changes", env),
    ("exit", "", "log out", exit),
    ("expand", "[-t N] [FILE]...", "convert tabs to spaces", super::more::expand),
    ("eval", "[ARG]...", "run the arguments as a shell command", super::script::eval),
    ("export", "[NAME[=VALUE]]...", "set environment variables", export),
    ("expr", "EXPRESSION", "compute integer expressions", super::extra::expr),
    ("factor", "NUMBER...", "print the prime factors of each number", super::more::factor),
    ("false", "", "do nothing, unsuccessfully", false_),
    ("file", "FILE...", "determine file types", super::extra::file),
    ("find", "[PATH]... [-name PAT] [-iname PAT] [-type f|d|l] [-maxdepth N] [-mindepth N]", "search for files", find),
    ("fold", "[-w N] [-s] [FILE]...", "wrap each line to N columns", super::more::fold),
    ("free", "[-b|-k|-m|-g|-h]", "show memory use", free),
    ("grep", "[-iEFvnclLhHrqswox] [-m N] [-e PATTERN] PATTERN [FILE]...", "print lines that match a pattern", grep),
    ("groups", "[USER]", "print the groups of a user", groups),
    ("halt", "", "shut down", poweroff),
    ("head", "[-n N] [-c N] [FILE]...", "print the first lines", head),
    ("help", "[COMMAND]", "list the commands, or show how to use one", help),
    ("hexdump", "[-C] [FILE]...", "print files as a canonical hex plus ASCII dump", super::more::hexdump),
    ("history", "[-c] [N]", "list earlier commands", history),
    ("host", "[-t A|AAAA] NAME", "look up the IPv4 and IPv6 addresses of a host name", net::host),
    ("hostname", "[NAME]", "print the host name, or set it as root", hostname),
    #[cfg(not(feature = "wyse"))]
    ("desktop", "stats [reset]", "show the desktop's frame times, input delay and memory", desktop),
    #[cfg(feature = "wyse")]
    ("desktop", "present | stats [reset]", "hand the screen to the desktop, or show its frame times, input delay and memory", desktop),
    #[cfg(not(feature = "wyse"))]
    ("gpu", "[on | off | test [SECONDS]]", "show the display engine; switch desktop compositing on it on or off, or test a plane (root)", gpu),
    #[cfg(feature = "wyse")]
    ("gpu", "[on | off | test [SECONDS]]", "show the display engine; switch desktop compositing on it on or off, or test a plane (root)", gpu),
    #[cfg(feature = "wyse")]
    ("igd", "probe | plan | try [cursor|flip|all] [SECONDS]", "read the display engine's registers, preview the writes the first flip makes, or run the pointer and the flips for real (root)", super::igd::igd),
    ("htop", "[-C] [-d TENTHS] [-u USER]", "interactive process viewer", super::top::htop),
    ("id", "[-u] [-g] [-n] [USER]", "print the user and group ids", id),
    ("ifconfig", "[DEVICE [dhcp | ADDRESS[/PREFIX] [netmask MASK] [gateway IP] [dns IP,...]]]", "show network devices, or give one a fixed address or DHCP", net::ifconfig),
    ("ip", "[-4|-6] addr|link|route [show] [dev DEVICE] | route add|change|replace|del DEST [via GATEWAY] dev DEVICE", "show addresses, links and routes, and change routes", net::ip),
    ("netstat", "[-r | -i] [-4 | -6]", "show the routing table or per-interface counters", net::netstat),
    ("join", "[-t C] FILE1 FILE2", "join lines of two sorted files on a common field", super::extra::join),
    ("keychain", "[list | forget smb://SERVER [USER]]", "list or forget the network passwords you saved", super::netfs::keychain),
    #[cfg(not(feature = "wyse"))]
    ("ctl", "hat [status | on | off | test | touch [N] | detect | calibrate | speed MHZ | orientation 0-3 | colour rgb|bgr | invert on|off] | hdmi [regs | status]", "show or change the 3.5-inch screen on the GPIO pins (changes are root only); on a Pi 5, show the HDMI audio registers", super::hatctl::ctl),
    #[cfg(feature = "wyse")]
    ("ctl", "whoami | prefs | set KEY VALUE | about | net | disks | sound | users | firewall | fwset KEY VALUE | sshd [on|off] | vnc [on|off [PORT]] | dhcp DEVICE | manual DEVICE ADDRESS ... | kiosk [apps | set | restart] | packages | eject ID | clock SECONDS | install ...", "ask or change a setting, the same request the settings panes make", ctl),
    ("kioskctl", "[status] | apps | on | off | app NAME | args [ARG...] | user NAME | screen on | screen off [SECONDS]", "show or change kiosk mode, which starts one app full-screen at boot (changes are root only)", super::kioskctl::kioskctl),
    #[cfg(feature = "wyse")]
    ("install", "[-l] [DISK] | -r DISK -y CONFIRM | -e DISK [-y CONFIRM] [-n NAME] | status | cancel", "install Bramble from the startup disk onto this machine's own disk, or erase a disk", install),
    ("logout", "", "log out", exit),
    ("killall", "[-delmqsvz] [-u USER] [-t TTY] [-c NAME] [-SIGNAL] [NAME...]", "signal processes by name", super::procps::killall),
    ("ln", "[-s] [-f] [-n] [-v] TARGET [LINK] | TARGET... DIR", "make links between files", super::extra::ln),
    ("ls", "[-aAdFhlrRStr1] [PATH]...", "list files", ls),
    ("lsblk", "[-b]", "list block devices such as USB sticks", super::lsblk::lsblk),
    ("lsusb", "", "list USB devices", lsusb),
    ("md5sum", "[FILE]...", "print MD5 checksums", super::more::md5sum),
    ("mkdir", "[-p] DIR...", "make directories", mkdir),
    ("mkswap", "[-f] [-s SIZE] [-L LABEL] FILE|/dev/DEVICE", "prepare a file or partition as swap space (root only)", super::swapcmd::mkswap),
    ("mount", "[-t smbfs|nfs] [-o OPTIONS] [SOURCE [/Volumes/NAME]]", "list mounted volumes, or connect to a network share", super::netfs::mount),
    ("mount_nfs", "[-o ro,resvport,rpcport=N,mountport=N] SERVER:/PATH [/Volumes/NAME]", "mount an NFS export in /Volumes", super::netfs::mount_nfs),
    ("mount_smbfs", "[-N] [-k] [-o ro,guest,vers=3.0] //[USER[:PASSWORD]@]SERVER[:PORT]/SHARE [/Volumes/NAME]", "mount an SMB share in /Volumes; -k saves the password in your keychain", super::netfs::mount_smbfs),
    ("mv", "SOURCE... DEST", "move or rename files", mv),
    ("nl", "[-b a] [FILE]...", "number the lines of files", super::more::nl),
    ("nproc", "", "print the number of processing units", super::more::nproc),
    ("numfmt", "--to=iec NUMBER...", "convert numbers to iec units", super::more::numfmt),
    ("od", "[-c] [FILE]...", "print files in octal and character forms", super::more::od),
    ("open", "smb://[USER@]SERVER/SHARE | nfs://SERVER/PATH", "connect to a network share and print where it is mounted", super::netfs::open),
    ("passwd", "[USER]", "change your password, or another user's as root", super::users::passwd),
    ("vncpasswd", "", "set the password for Screen Sharing (root only)", super::users::vncpasswd),
    ("paste", "[-d LIST] [-s] FILE...", "merge lines of files", super::more::paste),
    ("pfctl", "[-denvz] [-a ANCHOR] [-F rules|states|info|all] [-f FILE] [-s rules|states|info|timeouts|memory|Anchors|all]", "control the packet filter: turn it on and off, load rules, show rules, states and counters", super::pfctl::pfctl),
    ("pgrep", "[-afilnoqvx] [-d DELIM] [-P PPIDS] [-u USERS] [-g GROUPS] [-t TTYS] PATTERN...", "find processes by name or command line", super::procps::pgrep),
    ("ping", "[-4|-6] [-c COUNT] [-s SIZE] HOST", "send ICMP echo requests to a host", net::ping),
    ("ping6", "[-c COUNT] [-s SIZE] HOST", "send ICMPv6 echo requests to a host", net::ping6),
    ("poweroff", "", "shut down", poweroff),
    ("printenv", "[NAME]...", "print environment variables", printenv),
    ("pkill", "[-SIGNAL] [-afilnovx] [-P PPIDS] [-u USERS] [-g GROUPS] [-t TTYS] PATTERN...", "signal processes found by name or command line", super::procps::pkill),
    ("play", "[-q] FILE.wav...", "play WAV sound files", super::sound::play),
    ("pkg", "update | list | installed | search TEXT | info NAME | install NAME... | remove NAME... | upgrade | verify | repo [URL [KEY]]", "install apps from the signed package repository", super::pkg::pkg),
    ("printf", "FORMAT [ARG]...", "print formatted text", printf),
    ("ps", "[aux] [-AaCcefjlmrvwx] [-o COLUMNS | -O COLUMNS] [-p PIDS] [-u USERS] [-g GROUPS] [-t TTYS]", "list processes; -L lists the names of the columns", super::ps::ps),
    ("pwd", "", "print the working directory", pwd),
    ("readlink", "[-f|-e|-m] [-n] FILE...", "print where a symbolic link points", super::extra::readlink),
    ("realpath", "[-m] [-s] PATH...", "print the resolved path of each argument", super::extra::realpath),
    ("reboot", "", "restart", reboot),
    ("rev", "[FILE]...", "reverse each line", rev),
    ("rm", "[-rf] FILE...", "remove files or directories", rm),
    ("rmdir", "DIR...", "remove empty directories", rmdir),
    ("seq", "[-s SEP] [-w] [FIRST [STEP]] LAST", "print a sequence of numbers", seq),
    ("set", "[-e|+e] [-o errexit] [--] [ARG]...", "stop a script at a failing command, or set $1, $2 and on", super::script::set),
    ("sha256sum", "[FILE]...", "print SHA-256 checksums", super::more::sha256sum),
    ("sha512sum", "[FILE]...", "print SHA-512 checksums", sha512sum),
    ("showmount", "-e SERVER[:PORT]", "list the exports of an NFS server", super::netfs::showmount),
    ("shift", "[N]", "drop the first N script arguments", super::script::shift),
    ("shuf", "[-n N] [-e] [-i LO-HI] [FILE]", "shuffle lines of input", super::extra::shuf),
    ("sleep", "NUMBER[smhd]...", "wait for a time", sleep),
    ("softwareupdate", "-l | -i [-a] [--restart] | --restart | --status", "find, install and try signed Bramble system updates", super::softwareupdate::softwareupdate),
    ("smbutil", "view [-N] [-g] //[USER@]SERVER[:PORT] | statshares -a | lookup NAME", "list the shares of an SMB server, or the shares in use", super::netfs::smbutil),
    ("sound", "[volume [+|-]N | mute | unmute | output [NAME | auto] | alert [NAME] | startup on|off | test [HZ] [SECONDS] [left|right] | test hdmi [44100|48000]]", "show or change the sound output, volume and alert sound", super::sound::command),
    ("socketfilterfw", "--getglobalstate | --setglobalstate on|off | --getblockall | --setblockall on|off | --getstealthmode | --setstealthmode on|off | --listapps | --add|--remove|--blockapp|--unblockapp|--getappblocked SERVICE", "show or change the firewall settings, as in System Settings", super::pfctl::socketfilterfw),
    ("sort", "[-bfnru] [-k FIELD] [-t SEP] [FILE]...", "sort lines", sort),
    ("source", "FILE [ARG]...", "run the commands in FILE in this shell (also .)", super::script::source),
    ("stat", "[-FLnq] [-f FORMAT | -l | -r | -s | -x] [-t TIMEFORMAT] | [-L] -c FORMAT FILE...", "show file details, all or the ones a format names", super::stat::stat),
    ("sudo", "[-u USER] [-k] [-v] [-l] COMMAND [ARG]...", "run a command as root (or another user) with your own password", super::users::sudo),
    ("swapctl", "[-l] [-s] [default [auto|off|SIZE]]", if cfg!(feature = "wyse") { "list swap areas, or show or set the disk's swap file" } else { "list swap areas, or show or set the card's swap file" }, super::swapcmd::swapctl),
    ("swapoff", "[-a] FILE|/dev/DEVICE...", "stop swapping to a file or device, bringing its pages back (root only)", super::swapcmd::swapoff),
    ("swapon", "[-a] [-s] [-p PRIO] [FILE|/dev/DEVICE]...", "start swapping to a file or device, or list swap areas", super::swapcmd::swapon),
    ("sync", "", "write all cached data to the disks", sync),
    ("systemsetup", "-gettimezone | -settimezone TIMEZONE | -listtimezones", "show, set or list the time zone (setting and listing are root only)", super::systemsetup::systemsetup),
    ("tac", "[FILE]...", "print files last line first", tac),
    ("tail", "[-n N|+N] [-c N] [FILE]...", "print the last lines", tail),
    ("tee", "[-a] FILE...", "copy input to files and to the output", tee),
    ("test", "EXPRESSION", "check files and compare values", test),
    #[cfg(feature = "wyse")]
    ("thermal", "[status] | limits", "show the package thermal line; limits reads _PSV/_CRT now (root only)", super::thermal::thermal),
    ("timesync", "[SERVER[:PORT]]", "set the clock from a time server", net::timesync),
    ("top", "[-b] [-1] [-n COUNT] [-d SECONDS] [-u USER]", "show processes and CPU use, live", super::top::top),
    ("touch", "[-c] FILE...", "create files or update their times", touch),
    ("tr", "[-d] [-s] SET1 [SET2]", "translate, squeeze or delete characters", tr),
    ("tree", "[-a] [-d] [-L N] [DIR]", "list directory contents in a tree", super::extra::tree),
    ("trap", "[ACTION] [EXIT|SIGNAL]...", "run ACTION when the script ends; signal traps are accepted and ignored", super::script::trap),
    ("true", "", "do nothing, successfully", true_),
    ("tty", "", "print the terminal name", tty),
    ("type", "NAME...", "tell what a command is", type_),
    ("ulimit", "[-a] [-c [N|unlimited]] [-n] [-s]", "show or set resource limits, such as the size of core dumps", super::group::ulimit),
    ("umount", "[-f] /Volumes/NAME | URL...", "disconnect a network share or eject a volume", super::netfs::umount),
    ("uname", "[-asnrvmi]", "print system information", uname),
    ("unexpand", "[-a] [-t N] [FILE]...", "convert spaces back to tabs", super::more::unexpand),
    ("uniq", "[-cdui] [FILE]", "drop repeated adjacent lines", uniq),
    ("unset", "NAME...", "remove environment variables", unset),
    ("uptime", "[-p]", "time since the system started", uptime),
    ("useradd", "NAME", "add a user (root only)", super::users::adduser),
    ("usermod", "-aG admin NAME | -rG admin NAME", "let a user use sudo, or stop them (root only)", super::users::usermod),
    ("userdel", "NAME", "delete a user, keeping their home folder (root only)", super::users::deluser),
    #[cfg(feature = "wyse")]
    ("usb", "", "USB devices and the interrupt path's counters", usb_cmd),
    ("users", "", "list the users", super::users::users),
    #[cfg(any(feature = "pi3", feature = "pi4"))]
    ("vcgencmd", "COMMAND [ARGS]...", "ask the VideoCore firmware, for example get_config int or measure_clock pwm", super::vcgencmd::command),
    ("wc", "[-lwmc] [FILE]...", "count lines, words and bytes", wc),
    ("wget", "[-q] [-O FILE] URL", "download a file over http", net::wget),
    ("which", "NAME...", "show where a command is", which),
    ("who", "", "show who is logged in", super::top::who),
    ("whoami", "", "print the user name", whoami),
    #[cfg(not(feature = "wyse"))]
    ("wifi", "status | scan | connect SSID [PASSWORD] | disconnect | known | forget SSID", "show, scan for, join and forget Wi-Fi networks", super::wifi::wifi),
    #[cfg(feature = "wyse")]
    ("wifi", "status | scan | connect SSID [PASSWORD] | disconnect | known | forget SSID", "show, scan for, join and forget Wi-Fi networks", wifi),
    ("xxd", "[-l N] [-s N] [FILE]...", "make a hex dump of a file", super::more::xxd),
    ("yes", "[TEXT]", "print TEXT, or y, until stopped", yes),
];

const BUILTINS: &[&str] = &["cd", "command", "eval", "exit", "export", "help", "history", "logout", "set", "shift", "source", "trap", "type", "unset"];

pub fn names() -> impl Iterator<Item = &'static str> {
    COMMANDS.iter().map(|c| c.0)
}

fn valid_name(name: &str) -> bool {
    let mut b = name.bytes();
    b.next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_') && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn assignment(word: &str) -> Option<(&str, &str)> {
    word.split_once('=').filter(|(k, _)| valid_name(k))
}

pub fn run(ctx: &mut Ctx, args: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let n = args.iter().take_while(|a| assignment(a).is_some()).count();
    if n == args.len() {
        for a in args {
            if let Some((k, v)) = assignment(a) {
                ctx.set_var(k, v);
            }
        }
        return 0;
    }
    let saved = apply(ctx, &args[..n]);
    let status = dispatch(ctx, &args[n..], input, out);
    restore(ctx, saved);
    status
}

fn apply(ctx: &mut Ctx, assigns: &[String]) -> Vec<(String, Option<String>)> {
    let mut saved = Vec::new();
    for a in assigns {
        if let Some((k, v)) = assignment(a) {
            saved.push((k.to_string(), ctx.var(k).map(str::to_string)));
            ctx.set_var(k, v);
        }
    }
    saved
}

fn restore(ctx: &mut Ctx, saved: Vec<(String, Option<String>)>) {
    for (k, v) in saved.into_iter().rev() {
        match v {
            Some(v) => ctx.set_var(&k, &v),
            None => ctx.env.retain(|(n, _)| *n != k),
        }
    }
}

pub(super) fn app_path(cwd: &str, args: &[String]) -> Option<String> {
    let n = args.iter().take_while(|a| assignment(a).is_some()).count();
    let word = args.get(n)?;
    let name = word.strip_prefix("/bin/").unwrap_or(word);
    if COMMANDS.iter().any(|c| c.0 == name) {
        return None;
    }
    super::app::find(word).filter(|p| !super::script::for_sh(cwd, p))
}

pub(super) fn with_assignments<R>(ctx: &mut Ctx, args: &[String], f: impl FnOnce(&mut Ctx, &[String]) -> R) -> R {
    let n = args.iter().take_while(|a| assignment(a).is_some()).count();
    let saved = apply(ctx, &args[..n]);
    let r = f(ctx, &args[n..]);
    restore(ctx, saved);
    r
}

pub(super) fn open_redirect(ctx: &Ctx, path: &str, write: bool, append: bool) -> Result<super::files::Desc, Error> {
    use super::files::{Desc, File};
    let full = if path.starts_with('/') { String::from(path) } else { format!("{}/{}", ctx.cwd.trim_end_matches('/'), path) };
    if full == "/dev/tty" {
        return Ok(Desc::Terminal);
    }
    if let Some(d) = super::dev::Device::by_path(&full) {
        return Ok(Desc::Device(d));
    }
    if !write && super::procfs::is_proc(&full) {
        return match super::procfs::open(&full) {
            Some(o) if o.dir.is_some() => Err(Error::IsDirectory),
            Some(o) => Ok(Desc::Proc(o)),
            None => Err(Error::NotFound),
        };
    }
    let (uid, gid) = ctx.ids();
    vfs::with(|fs| {
        if path.is_empty() {
            return Err(Error::NotFound);
        }
        let cwd = here(fs, ctx.cwd);
        let id = match fs.resolve(cwd, path) {
            Ok(id) => {
                let n = node(fs, id)?;
                if n.is_dir() {
                    return Err(Error::IsDirectory);
                }
                if !n.allows(uid, gid, if write { 2 } else { 4 }) {
                    return Err(Error::Permission);
                }
                if write && !append && n.len > 0 {
                    fs.truncate(id, 0)?;
                }
                id
            }
            Err(Error::NotFound) if write => {
                let (parent, name) = fs.split(cwd, path)?;
                may_add(fs, parent, uid, gid)?;
                fs.create(parent, name, false, uid, gid)?
            }
            Err(e) => return Err(e),
        };
        let mut file = File::new(id, append, write);
        file.readable = !write;
        Ok(Desc::file(file))
    })
    .unwrap_or(Err(Error::NotFound))
}

pub(super) fn dispatch(ctx: &mut Ctx, args: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let name = args[0].strip_prefix("/bin/").unwrap_or(&args[0]);
    let name = if name == "." { "source" } else { name };
    let rest = &args[1..];
    let Some(&(_, usage, what, f)) = COMMANDS.iter().find(|c| c.0 == name) else {
        if let Some(path) = super::app::find(&args[0]) {
            if super::script::for_sh(ctx.cwd, &path) {
                return super::script::run_file(ctx, &path, args, input, out);
            }
            return super::app::run(ctx, &path, args, input, out);
        }
        if name == "sh" {
            return super::script::sh(ctx, args, input, out);
        }
        println!("sh: {}: command not found", args[0]);
        return 127;
    };
    if rest.first().is_some_and(|a| a == "--help") && name != "echo" {
        out!(ctx, out, "Usage: {name} {usage}\n{what}\n");
        return 0;
    }
    f(ctx, rest, input, out)
}

pub use pattern::Opts;

/// The long options, in pattern.rs next to the parser that reads them, so that
/// the host harness the check runs goes by the same table.
const LONG: &[(&str, &str)] = pattern::LONG_OPTS;

pub fn usage_error(cmd: &str, msg: &str) {
    println!("{cmd}: {msg}");
    println!("Try 'help {cmd}' for more information.");
}

pub fn opts(cmd: &str, args: &[String], flags: &str, valued: &str) -> Option<Opts> {
    pattern::getopt(args, flags, valued, LONG).map_err(|e| {
        usage_error(cmd, &e.text());
        e
    })
    .ok()
}

pub(super) fn here(fs: &Vfs, cwd: &str) -> usize {
    fs.resolve(ROOT, cwd).unwrap_or(ROOT)
}

pub(super) fn locate(fs: &Vfs, cwd: &str, path: &str) -> Result<usize, Error> {
    if path.is_empty() {
        return Err(Error::NotFound);
    }
    fs.resolve(here(fs, cwd), path)
}

pub(super) fn locate_link(fs: &Vfs, cwd: &str, path: &str) -> Result<usize, Error> {
    if path.is_empty() {
        return Err(Error::NotFound);
    }
    fs.resolve_link(here(fs, cwd), path)
}

fn node(fs: &Vfs, id: usize) -> Result<Node, Error> {
    fs.node(id).ok_or(Error::NotFound)
}

pub(super) fn may_unlink(fs: &Vfs, id: usize, uid: u32, gid: u32) -> Result<(), Error> {
    let n = node(fs, id)?;
    let parent = node(fs, n.parent)?;
    if !parent.allows(uid, gid, 2) {
        return Err(Error::Permission);
    }
    if parent.mode & 0o1000 != 0 && uid != 0 && n.uid != uid && parent.uid != uid {
        return Err(Error::Permission);
    }
    Ok(())
}

pub(super) fn may_add(fs: &Vfs, dir: usize, uid: u32, gid: u32) -> Result<(), Error> {
    if node(fs, dir)?.allows(uid, gid, 2) { Ok(()) } else { Err(Error::Permission) }
}

pub fn read_file(ctx: &Ctx, path: &str) -> Result<Vec<u8>, Error> {
    read_with(ctx, path, &[4], false).map(crate::app::Program::into_vec)
}

pub fn read_program(ctx: &Ctx, path: &str) -> Result<crate::app::Program, Error> {
    read_with(ctx, path, &[4, 1], true)
}

fn read_with(ctx: &Ctx, path: &str, needs: &[u16], program: bool) -> Result<crate::app::Program, Error> {
    let full = if path.starts_with('/') { String::from(path) } else { format!("{}/{}", ctx.cwd.trim_end_matches('/'), path) };
    if let Some(r) = super::files::proc_read(&full) {
        return r.map(crate::app::Program::whole);
    }
    let (uid, gid) = ctx.ids();
    let big = Cell::new(None);
    let read = crate::netfs::patient(|| {
        vfs::with(|fs| {
            let id = if program && !path.is_empty() { fs.resolve_as((uid, gid, &[]), None, here(fs, ctx.cwd), path, true) } else { locate(fs, ctx.cwd, path) }?;
            let n = node(fs, id)?;
            if n.is_dir() {
                return Err(Error::IsDirectory);
            }
            if needs.iter().any(|&bit| !n.allows(uid, gid, bit)) {
                return Err(Error::Permission);
            }
            if program
                && vfs::local(id)
                && let Some(p) = crate::app::Program::sparse(n.len, id, &mut |at, buf| fs.read_at(id, at, buf).is_ok_and(|got| got == buf.len()))
            {
                return Ok(p);
            }
            if !program && n.len > card::CHUNK as u64 && !remote(fs, id) {
                big.set(Some((id, n.len)));
                return Ok(crate::app::Program::whole(Vec::new()));
            }
            fs.read(id).map(crate::app::Program::whole)
        })
        .unwrap_or(Err(Error::NotFound))
    })?;
    match big.get() {
        Some((id, len)) => read_big(id, len).map(crate::app::Program::whole),
        None => Ok(read),
    }
}

/// A file piece by piece, with a turn for the desktop after each: one read of a file of many
/// megabytes is seconds on a stick.
fn read_big(id: usize, len: u64) -> Result<Vec<u8>, Error> {
    let mut data = Vec::new();
    data.try_reserve_exact(len as usize).map_err(|_| Error::NoSpace)?;
    while data.len() < len as usize {
        let at = data.len();
        data.resize((at + card::CHUNK).min(len as usize), 0);
        let n = vfs::with(|fs| fs.read_at(id, at as u64, &mut data[at..])).unwrap_or(Err(Error::Busy))?;
        if n < data.len() - at {
            data.truncate(at + n);
            if n == 0 {
                break;
            }
        }
        fiber::share();
        crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
    }
    Ok(data)
}

pub fn write_file(ctx: &Ctx, path: &str, data: &[u8], append: bool) -> Result<(), Error> {
    let (uid, gid) = ctx.ids();
    vfs::with(|fs| {
        if path.is_empty() {
            return Err(Error::NotFound);
        }
        let cwd = here(fs, ctx.cwd);
        let id = match fs.resolve(cwd, path) {
            Ok(id) => {
                let n = node(fs, id)?;
                if n.is_dir() {
                    return Err(Error::IsDirectory);
                }
                if !n.allows(uid, gid, 2) {
                    return Err(Error::Permission);
                }
                id
            }
            Err(Error::NotFound) => {
                let (parent, name) = fs.split(cwd, path)?;
                may_add(fs, parent, uid, gid)?;
                fs.create(parent, name, false, uid, gid)?
            }
            Err(e) => return Err(e),
        };
        let id = fs.raise(id, append)?;
        let first = if remote(fs, id) { data.len() } else { data.len().min(card::CHUNK) };
        fs.write(id, &data[..first], append)?;
        Ok((id, first, fs.volume_of(id).is_none()))
    })
    .unwrap_or(Err(Error::NotFound))
    .and_then(|(id, first, local)| {
        // The rest piece by piece, with a turn for the desktop after each.
        for piece in data[first..].chunks(card::CHUNK) {
            card::add(id, piece, local)?;
        }
        Ok(())
    })
}

fn erase_char(data: &mut Vec<u8>, start: usize) -> bool {
    if data.len() <= start {
        return false;
    }
    while data.len() > start && data.pop().is_some_and(|b| b & 0xC0 == 0x80) {}
    true
}

pub(super) fn read_piped(ctx: &mut Ctx, desc: &alloc::rc::Rc<core::cell::RefCell<super::files::Desc>>) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    loop {
        match super::files::take_input(desc, super::files::PIPE_SIZE) {
            super::files::Got::Data(d) if !d.is_empty() && data.len() < OUT_MAX => data.extend_from_slice(&d),
            super::files::Got::Data(_) | super::files::Got::End => return Some(data),
            super::files::Got::Empty => {
                if let Poll::Interrupt | Poll::Hangup = (ctx.tick)(Some(timer::now() + timer::us_to_ticks(10_000)), Want::Signal) {
                    ctx.interrupt();
                    return None;
                }
            }
        }
    }
}

fn read_terminal(ctx: &mut Ctx) -> Option<Vec<u8>> {
    if let Some(desc) = super::app::piped_stdin(ctx.pid) {
        return read_piped(ctx, &desc);
    }
    let mut data = Vec::new();
    let mut line_start = 0;
    let mut escape = 0u8;
    let mut last_cr = false;
    let mut utf8 = Utf8::default();
    loop {
        let until = timer::now() + timer::us_to_ticks(1_000_000);
        let b = match (ctx.tick)(Some(until), Want::Byte) {
            Poll::Idle => continue,
            Poll::Interrupt | Poll::Hangup => {
                ctx.interrupt();
                return None;
            }
            Poll::Byte(b) => b,
        };
        let after_cr = last_cr;
        last_cr = b == b'\r';
        match escape {
            1 => {
                escape = if b == b'[' || b == b'O' { 2 } else { 0 };
                continue;
            }
            2 => {
                if (0x40..=0x7E).contains(&b) {
                    escape = 0;
                }
                continue;
            }
            _ => {}
        }
        let decoded = utf8.push(b);
        match b {
            0x1B => escape = 1,
            0x04 if data.len() == line_start => return Some(data),
            0x04 => line_start = data.len(),
            b'\n' if after_cr => {}
            b'\r' | b'\n' => {
                data.push(b'\n');
                println!();
                line_start = data.len();
            }
            0x7F | 0x08 => {
                if erase_char(&mut data, line_start) {
                    print!("\x08 \x08");
                }
            }
            0x15 => {
                while erase_char(&mut data, line_start) {
                    print!("\x08 \x08");
                }
            }
            b'\t' | 0x20..=0x7E if data.len() < TERMINAL_MAX => {
                data.push(b);
                print!("{}", b as char);
            }
            0x80..=0xFF => {
                if let Some(c) = decoded
                    && data.len() + c.len_utf8() <= TERMINAL_MAX
                {
                    let mut tmp = [0u8; 4];
                    let text = c.encode_utf8(&mut tmp);
                    data.extend_from_slice(text.as_bytes());
                    print!("{text}");
                }
            }
            _ => {}
        }
    }
}

fn gather(ctx: &mut Ctx, cmd: &str, ops: &[String], input: Option<&[u8]>, status: &mut i32) -> Vec<(String, Vec<u8>)> {
    let dash = [String::from("-")];
    let ops = if ops.is_empty() { &dash[..] } else { ops };
    let mut input = input;
    let piped = input.is_some();
    let mut all = Vec::new();
    for op in ops {
        if ctx.interrupted {
            break;
        }
        if op == "-" {
            let data = if piped { Some(input.take().map(<[u8]>::to_vec).unwrap_or_default()) } else { read_terminal(ctx) };
            if let Some(data) = data {
                all.push((op.clone(), data));
            }
            continue;
        }
        match read_file(ctx, op) {
            Ok(data) => all.push((op.clone(), data)),
            Err(e) => {
                println!("{cmd}: {op}: {}", e.text());
                *status = 1;
            }
        }
    }
    all
}

fn input_or_terminal(ctx: &mut Ctx, input: Option<&[u8]>) -> Option<Vec<u8>> {
    match input {
        Some(data) => Some(data.to_vec()),
        None => read_terminal(ctx),
    }
}

fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let body = data.strip_suffix(b"\n").unwrap_or(data);
    let empty = data.is_empty();
    body.split(|&b| b == b'\n').filter(move |_| !empty)
}

fn line_starts(data: &[u8]) -> Vec<usize> {
    let mut starts = Vec::new();
    if !data.is_empty() {
        starts.push(0);
    }
    for (i, &b) in data.iter().enumerate() {
        if b == b'\n' && i + 1 < data.len() {
            starts.push(i + 1);
        }
    }
    starts
}

fn shown_name(name: &str) -> &str {
    if name == "-" { "standard input" } else { name }
}

pub(super) fn user_name(uid: u32) -> String {
    let mut name = None;
    accounts::each(|a| {
        if name.is_none() && a.uid == uid {
            name = Some(a.name.to_string());
        }
    });
    name.unwrap_or_else(|| uid.to_string())
}

pub(super) fn group_name(gid: u32) -> String {
    let mut name = None;
    accounts::each(|a| {
        if name.is_none() && a.gid == gid && a.uid == gid {
            name = Some(a.name.to_string());
        }
    });
    if name.is_none() {
        accounts::each(|a| {
            if name.is_none() && a.gid == gid {
                name = Some(a.name.to_string());
            }
        });
    }
    name.unwrap_or_else(|| gid.to_string())
}

pub(super) fn human(n: u64) -> String {
    if n < 1024 {
        return n.to_string();
    }
    let mut unit = 0;
    let mut div = 1024u64;
    while unit < 5 && n.div_ceil(div) >= 1024 {
        unit += 1;
        div *= 1024;
    }
    let letter = b"KMGTPE"[unit] as char;
    let tenths = (n * 10).div_ceil(div);
    if tenths < 100 { format!("{}.{}{letter}", tenths / 10, tenths % 10) } else { format!("{}{letter}", n.div_ceil(div)) }
}

fn unescape(b: &[u8], octal_needs_zero: bool, stop: &mut bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 == b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        let c = b[i];
        i += 1;
        match c {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(7),
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'v' => out.push(11),
            b'e' => out.push(0x1B),
            b'\\' => out.push(b'\\'),
            b'c' => {
                *stop = true;
                return out;
            }
            b'x' => {
                let mut v = 0u32;
                let mut n = 0;
                while n < 2 && i < b.len() && b[i].is_ascii_hexdigit() {
                    v = v * 16 + (b[i] as char).to_digit(16).unwrap_or(0);
                    i += 1;
                    n += 1;
                }
                if n == 0 {
                    out.extend_from_slice(b"\\x");
                } else {
                    out.push(v as u8);
                }
            }
            b'0'..=b'7' if !octal_needs_zero || c == b'0' => {
                let mut v = if octal_needs_zero { 0 } else { (c - b'0') as u32 };
                let max = if octal_needs_zero { 3 } else { 2 };
                let mut n = 0;
                while n < max && i < b.len() && (b'0'..=b'7').contains(&b[i]) {
                    v = v * 8 + (b[i] - b'0') as u32;
                    i += 1;
                    n += 1;
                }
                out.push(v as u8);
            }
            _ => {
                out.push(b'\\');
                out.push(c);
            }
        }
    }
    out
}

fn bracket(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    match a.split_last() {
        Some((last, rest)) if last == "]" => test_status(ctx, rest),
        _ => {
            println!("[: missing ']'");
            2
        }
    }
}

fn test(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    test_status(ctx, a)
}

fn test_status(ctx: &Ctx, a: &[String]) -> i32 {
    let mut any = false;
    for group in a.split(|w| w == "-o") {
        let mut all = true;
        for term in group.split(|w| w == "-a") {
            match test_term(ctx, term) {
                Ok(v) => all &= v,
                Err(e) => {
                    println!("test: {e}");
                    return 2;
                }
            }
        }
        any |= all;
    }
    if any { 0 } else { 1 }
}

const BINARY: &[&str] = &["=", "==", "!=", "<", ">", "-eq", "-ne", "-lt", "-le", "-gt", "-ge", "-a", "-o"];

fn test_term(ctx: &Ctx, a: &[String]) -> Result<bool, String> {
    let mut s: Vec<&str> = a.iter().map(String::as_str).collect();
    let mut negate = false;
    loop {
        match s.as_slice() {
            [_, op, _] if BINARY.contains(op) => break,
            ["!", _, ..] => {
                negate = !negate;
                s.remove(0);
            }
            ["(", _, .., ")"] => {
                s.pop();
                s.remove(0);
            }
            _ => break,
        }
    }
    let value = match s.as_slice() {
        [] => Ok(false),
        [one] => Ok(!one.is_empty()),
        [x, op, y] if BINARY.contains(op) => test_binary(x, op, y),
        [op, arg] => test_unary(ctx, op, arg),
        _ => Err("too many arguments".to_string()),
    }?;
    Ok(value != negate)
}

fn test_unary(ctx: &Ctx, op: &str, arg: &str) -> Result<bool, String> {
    match op {
        "-z" => return Ok(arg.is_empty()),
        "-n" => return Ok(!arg.is_empty()),
        _ => {}
    }
    let (uid, gid) = ctx.ids();
    let probe = |f: &dyn Fn(&Node) -> bool| {
        vfs::with(|fs| locate(fs, ctx.cwd, arg).ok().and_then(|id| fs.node(id)).is_some_and(|n| f(&n))).unwrap_or(false)
    };
    match op {
        "-e" => Ok(probe(&|_| true)),
        "-f" => Ok(probe(&|n| matches!(n.kind, Kind::File))),
        "-d" => Ok(probe(&|n| n.is_dir())),
        "-c" => Ok(probe(&|n| matches!(n.kind, Kind::Null))),
        "-p" => Ok(probe(&|n| matches!(n.kind, Kind::Fifo))),
        "-S" => Ok(probe(&|n| matches!(n.kind, Kind::Socket))),
        "-s" => Ok(probe(&|n| !n.is_dir() && n.size() > 0)),
        "-r" => Ok(probe(&|n| n.allows(uid, gid, 4))),
        "-w" => Ok(probe(&|n| n.allows(uid, gid, 2))),
        "-x" => Ok(probe(&|n| n.allows(uid, gid, 1))),
        "-L" | "-h" => Ok(vfs::with(|fs| locate_link(fs, ctx.cwd, arg).is_ok_and(|id| fs.is_link(id))).unwrap_or(false)),
        "-b" => Ok(false),
        _ => Err(format!("{op}: unary operator expected")),
    }
}

fn test_binary(x: &str, op: &str, y: &str) -> Result<bool, String> {
    let int = |s: &str| s.trim().parse::<i64>().map_err(|_| format!("{s}: integer expression expected"));
    match op {
        "=" | "==" => Ok(x == y),
        "!=" => Ok(x != y),
        "<" => Ok(x < y),
        ">" => Ok(x > y),
        "-eq" => Ok(int(x)? == int(y)?),
        "-ne" => Ok(int(x)? != int(y)?),
        "-lt" => Ok(int(x)? < int(y)?),
        "-le" => Ok(int(x)? <= int(y)?),
        "-gt" => Ok(int(x)? > int(y)?),
        "-ge" => Ok(int(x)? >= int(y)?),
        "-a" => Ok(!x.is_empty() && !y.is_empty()),
        "-o" => Ok(!x.is_empty() || !y.is_empty()),
        _ => Err(format!("{op}: binary operator expected")),
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("base64", a, "di", "w") else { return 1 };
    let wrap = match o.get('w').map(str::parse::<usize>) {
        None => 76,
        Some(Ok(w)) => w,
        Some(Err(_)) => {
            println!("base64: invalid wrap size");
            return 1;
        }
    };
    if o.ops.len() > 1 {
        usage_error("base64", &format!("extra operand '{}'", o.ops[1]));
        return 1;
    }
    let mut status = 0;
    let Some((_, data)) = gather(ctx, "base64", &o.ops, input, &mut status).pop() else { return ctx.end(status.max(1)) };
    if o.has('d') {
        let mut bits = 0u32;
        let mut nbits = 0;
        let mut decoded = Vec::new();
        for &c in &data {
            let v = match c {
                b'=' => break,
                c if c.is_ascii_whitespace() => continue,
                c => match B64.iter().position(|&x| x == c) {
                    Some(v) => v as u32,
                    None if o.has('i') => continue,
                    None => {
                        ctx.emit(out, &decoded);
                        println!("base64: invalid input");
                        return 1;
                    }
                },
            };
            bits = (bits << 6) | v;
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                decoded.push((bits >> nbits) as u8);
            }
        }
        ctx.emit(out, &decoded);
        return ctx.end(status);
    }
    let mut text = Vec::with_capacity(data.len().div_ceil(3) * 4 + data.len() / 57 + 2);
    let mut col = 0;
    for chunk in data.chunks(3) {
        let v = ((chunk[0] as u32) << 16) | ((*chunk.get(1).unwrap_or(&0) as u32) << 8) | *chunk.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            let c = if k <= chunk.len() { B64[((v >> (18 - 6 * k)) & 63) as usize] } else { b'=' };
            text.push(c);
            col += 1;
            if wrap > 0 && col == wrap {
                text.push(b'\n');
                col = 0;
            }
        }
    }
    if wrap > 0 && col > 0 {
        text.push(b'\n');
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

fn basename(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(name) = a.first() else {
        usage_error("basename", "missing operand");
        return 1;
    };
    let trimmed = name.trim_end_matches('/');
    let mut base = if trimmed.is_empty() && !name.is_empty() { "/" } else { trimmed.rsplit('/').next().unwrap_or("") };
    if let Some(suffix) = a.get(1)
        && base != suffix.as_str()
    {
        base = base.strip_suffix(suffix.as_str()).unwrap_or(base);
    }
    out!(ctx, out, "{base}\n");
    0
}

fn dirname(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    if a.is_empty() {
        usage_error("dirname", "missing operand");
        return 1;
    }
    for name in a {
        let trimmed = name.trim_end_matches('/');
        let dir = match trimmed.rfind('/') {
            None if name.starts_with('/') => "/",
            None => ".",
            Some(i) => {
                let d = trimmed[..i].trim_end_matches('/');
                if d.is_empty() { "/" } else { d }
            }
        };
        out!(ctx, out, "{dir}\n");
    }
    0
}

fn cat(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("cat", a, "nu", "") else { return 1 };
    let mut status = 0;
    let mut n = 0;
    for (_, data) in gather(ctx, "cat", &o.ops, input, &mut status) {
        if !o.has('n') {
            if !ctx.emit(out, &data) {
                break;
            }
            continue;
        }
        let mut text = Vec::with_capacity(data.len() + data.len() / 4);
        for line in lines(&data) {
            n += 1;
            let _ = write!(Bytes(&mut text), "{n:>6}\t");
            text.extend_from_slice(line);
            text.push(b'\n');
        }
        if !data.is_empty() && !data.ends_with(b"\n") {
            text.pop();
        }
        if !ctx.emit(out, &text) {
            break;
        }
    }
    ctx.end(status)
}

struct Bytes<'a>(&'a mut Vec<u8>);

impl core::fmt::Write for Bytes<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

fn tac(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut status = 0;
    for (_, data) in gather(ctx, "tac", a, input, &mut status) {
        let mut text = Vec::with_capacity(data.len() + 1);
        let all: Vec<&[u8]> = lines(&data).collect();
        for line in all.iter().rev() {
            text.extend_from_slice(line);
            text.push(b'\n');
        }
        if !ctx.emit(out, &text) {
            break;
        }
    }
    ctx.end(status)
}

fn rev(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut status = 0;
    for (_, data) in gather(ctx, "rev", a, input, &mut status) {
        let mut text = Vec::with_capacity(data.len() + 1);
        for line in lines(&data) {
            text.extend(line.iter().rev());
            text.push(b'\n');
        }
        if !ctx.emit(out, &text) {
            break;
        }
    }
    ctx.end(status)
}

fn count_arg(s: &str) -> Option<(char, usize)> {
    let (sign, digits) = match s.as_bytes().first() {
        Some(b'-') => ('-', &s[1..]),
        Some(b'+') => ('+', &s[1..]),
        _ => (' ', s),
    };
    let (digits, mult) = match digits.as_bytes().last() {
        Some(b'k' | b'K') => (&digits[..digits.len() - 1], 1024),
        Some(b'M') => (&digits[..digits.len() - 1], 1 << 20),
        _ => (digits, 1),
    };
    digits.parse::<usize>().ok().map(|n| (sign, n.saturating_mul(mult)))
}

fn head(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    head_tail(ctx, "head", a, input, out)
}

fn tail(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    head_tail(ctx, "tail", a, input, out)
}

/// The first `left` bytes or lines of a device that has no end.
fn head_endless(ctx: &mut Ctx, d: super::dev::Device, bytes: bool, mut left: usize, out: &mut Out) -> i32 {
    while left > 0 {
        let mut some = d.read(if bytes { left.min(card::CHUNK) } else { card::CHUNK });
        if bytes {
            left -= some.len();
        } else {
            let end = some.iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(i, _)| i + 1).take(left).inspect(|_| left -= 1).last();
            if left == 0 {
                some.truncate(end.unwrap_or(0));
            }
        }
        if !ctx.emit(out, &some) {
            return 1;
        }
        fiber::share();
        if ctx.poll() {
            return ctx.end(130);
        }
    }
    0
}

fn head_tail(ctx: &mut Ctx, cmd: &str, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts(cmd, a, "#qv", "nc") else { return 1 };
    let bytes = o.last_of("nc") == Some('c');
    let value = o.get(if bytes { 'c' } else { 'n' }).unwrap_or("10");
    let Some((sign, k)) = count_arg(value) else {
        println!("{cmd}: invalid number of {}: '{value}'", if bytes { "bytes" } else { "lines" });
        return 1;
    };
    if let [one] = o.ops.as_slice()
        && cmd == "head"
        && sign != '-'
        && let Some(d) = super::dev::Device::by_path(&if one.starts_with('/') { one.clone() } else { join(ctx.cwd, one) })
    {
        return head_endless(ctx, d, bytes, k, out);
    }
    let mut status = 0;
    let files = gather(ctx, cmd, &o.ops, input, &mut status);
    let many = (files.len() > 1 && !o.has('q')) || o.has('v');
    for (i, (name, data)) in files.iter().enumerate() {
        if many {
            out!(ctx, out, "{}==> {} <==\n", if i > 0 { "\n" } else { "" }, shown_name(name));
        }
        let len = data.len();
        let (start, end) = if bytes {
            match (cmd, sign) {
                ("head", '-') => (0, len.saturating_sub(k)),
                ("head", _) => (0, k.min(len)),
                (_, '+') => (k.saturating_sub(1).min(len), len),
                _ => (len.saturating_sub(k), len),
            }
        } else {
            let starts = line_starts(data);
            let at = |i: usize| starts.get(i).copied().unwrap_or(len);
            let total = starts.len();
            match (cmd, sign) {
                ("head", '-') => (0, at(total.saturating_sub(k))),
                ("head", _) => (0, at(k)),
                (_, '+') => (at(k.saturating_sub(1)), len),
                _ => (at(total.saturating_sub(k)), len),
            }
        };
        if !ctx.emit(out, &data[start..end]) {
            break;
        }
    }
    ctx.end(status)
}

fn wc(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("wc", a, "lwmc", "") else { return 1 };
    let mut want: Vec<char> = ['l', 'w', 'm', 'c'].into_iter().filter(|&c| o.has(c)).collect();
    if want.is_empty() {
        want = vec!['l', 'w', 'c'];
    }
    let mut status = 0;
    let files = gather(ctx, "wc", &o.ops, input, &mut status);
    let mut rows: Vec<([usize; 4], String)> = Vec::new();
    let mut total = [0usize; 4];
    for (name, data) in &files {
        let (mut lines, mut words, mut chars, mut in_word) = (0, 0, 0, false);
        for piece in data.chunks(card::CHUNK) {
            lines += piece.iter().filter(|&&b| b == b'\n').count();
            chars += piece.iter().filter(|&&b| b & 0xC0 != 0x80).count();
            for &b in piece {
                let space = b.is_ascii_whitespace();
                words += usize::from(!space && !in_word);
                in_word = !space;
            }
            fiber::share();
        }
        let counts = [lines, words, chars, data.len()];
        for (t, c) in total.iter_mut().zip(counts) {
            *t += c;
        }
        rows.push((counts, if name == "-" && o.ops.is_empty() { String::new() } else { name.clone() }));
    }
    if rows.len() > 1 {
        rows.push((total, "total".to_string()));
    }
    let stdin_used = files.iter().any(|(n, _)| n == "-");
    let width = if want.len() == 1 && rows.len() == 1 {
        1
    } else if stdin_used {
        7
    } else {
        total.iter().max().map_or(1, |m| m.to_string().len())
    };
    let mut text = String::new();
    for (counts, name) in rows {
        let fields: Vec<String> = want
            .iter()
            .map(|c| {
                let v = counts[match c {
                    'l' => 0,
                    'w' => 1,
                    'm' => 2,
                    _ => 3,
                }];
                format!("{v:>width$}")
            })
            .collect();
        text.push_str(&fields.join(" "));
        if !name.is_empty() {
            text.push(' ');
            text.push_str(&name);
        }
        text.push('\n');
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}

fn numeric_prefix(s: &[u8]) -> f64 {
    let s = s.trim_ascii_start();
    let mut end = 0;
    if s.first().is_some_and(|&c| c == b'-' || c == b'+') {
        end = 1;
    }
    while end < s.len() && (s[end].is_ascii_digit() || s[end] == b'.') {
        end += 1;
    }
    core::str::from_utf8(&s[..end]).ok().and_then(|t| t.parse::<f64>().ok()).unwrap_or(0.0)
}

fn sort_key(line: &[u8], field: Option<usize>, sep: Option<u8>, blanks: bool) -> &[u8] {
    let mut key = line;
    if let Some(f) = field.filter(|&f| f > 1) {
        let mut seen = 1;
        let mut i = 0;
        match sep {
            Some(s) => {
                while i < line.len() && seen < f {
                    if line[i] == s {
                        seen += 1;
                    }
                    i += 1;
                }
            }
            None => {
                while i < line.len() && seen < f {
                    while i < line.len() && line[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    while i < line.len() && !line[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    seen += 1;
                }
            }
        }
        key = if seen < f { &[] } else { &line[i..] };
    }
    if blanks { key.trim_ascii_start() } else { key }
}

fn sort(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("sort", a, "bfnru", "kt") else { return 1 };
    let field = match o.get('k') {
        None => None,
        Some(k) => match k.split([',', '.']).next().and_then(|f| f.parse::<usize>().ok()).filter(|&f| f > 0) {
            Some(f) => Some(f),
            None => {
                println!("sort: invalid field specification '{k}'");
                return 2;
            }
        },
    };
    let sep = match o.get('t') {
        None => None,
        Some(t) if t.len() == 1 => Some(t.as_bytes()[0]),
        Some(_) => {
            println!("sort: the separator must be one character");
            return 2;
        }
    };
    let (numeric, fold, reverse, unique, blanks) = (o.has('n'), o.has('f'), o.has('r'), o.has('u'), o.has('b'));
    let mut status = 0;
    let files = gather(ctx, "sort", &o.ops, input, &mut status);
    let mut all: Vec<&[u8]> = files.iter().flat_map(|(_, d)| lines(d)).collect();
    let compare_keys = |x: &[u8], y: &[u8]| -> Ordering {
        let (kx, ky) = (sort_key(x, field, sep, blanks), sort_key(y, field, sep, blanks));
        if numeric {
            numeric_prefix(kx).partial_cmp(&numeric_prefix(ky)).unwrap_or(Ordering::Equal)
        } else if fold {
            kx.iter().map(u8::to_ascii_uppercase).cmp(ky.iter().map(u8::to_ascii_uppercase))
        } else {
            kx.cmp(ky)
        }
    };
    all.sort_by(|x: &&[u8], y: &&[u8]| {
        let primary = compare_keys(x, y);
        let full = if primary == Ordering::Equal && !unique { x.cmp(y) } else { primary };
        if reverse { full.reverse() } else { full }
    });
    if unique {
        all.dedup_by(|x, y| compare_keys(x, y) == Ordering::Equal);
    }
    let mut text = Vec::new();
    for line in all {
        text.extend_from_slice(line);
        text.push(b'\n');
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

fn uniq(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("uniq", a, "cdui", "") else { return 1 };
    if o.ops.len() > 1 {
        usage_error("uniq", "writing to an output file is not supported; use > FILE");
        return 1;
    }
    let mut status = 0;
    let Some((_, data)) = gather(ctx, "uniq", &o.ops, input, &mut status).pop() else { return ctx.end(status.max(1)) };
    let same = |x: &[u8], y: &[u8]| if o.has('i') { x.eq_ignore_ascii_case(y) } else { x == y };
    let mut text = Vec::new();
    let mut it = lines(&data).peekable();
    while let Some(line) = it.next() {
        let mut n = 1;
        while it.peek().is_some_and(|next| same(line, next)) {
            it.next();
            n += 1;
        }
        if (o.has('d') && n == 1) || (o.has('u') && n > 1) {
            continue;
        }
        if o.has('c') {
            let _ = write!(Bytes(&mut text), "{n:>7} ");
        }
        text.extend_from_slice(line);
        text.push(b'\n');
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

fn walk_files(fs: &Vfs, start: usize, prefix: &str, uid: u32, gid: u32) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![(start, prefix.to_string())];
    while let Some((id, path)) = stack.pop() {
        let Some(n) = fs.node(id) else { continue };
        if !n.is_dir() {
            found.push(path);
            continue;
        }
        if !n.allows(uid, gid, 4) {
            continue;
        }
        let mut kids = sorted_children(fs, id);
        kids.reverse();
        for (c, name) in kids {
            stack.push((c, join(&path, &name)));
        }
    }
    found
}

pub(super) fn sorted_children(fs: &Vfs, dir: usize) -> Vec<(usize, String)> {
    let mut kids: Vec<(usize, String)> =
        fs.children(dir).unwrap_or_default().iter().filter_map(|&c| fs.node(c).map(|n| (c, n.name.clone()))).collect();
    kids.sort_by(|x, y| x.1.cmp(&y.1));
    kids
}

pub(super) fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}


// ---------------------------------------------------------------------------
// sed
// ---------------------------------------------------------------------------

// Not in the command table: /usr/bin/sed (toybox) also has -i, -r and -s, and a built-in command would hide it.
#[allow(dead_code)]
fn sed(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("sed", a, pattern::SED_FLAGS, pattern::SED_VALUED) else {
        return 2;
    };
    let quiet = o.has('n');
    let mode = if o.has('E') { Mode::Ere } else { Mode::Bre };

    // The script, kept as the pieces the options gave rather than one text: the
    // text of an `a` ends where its piece ends, and a message names the piece
    // and the line inside it. With -e or -f every other argument is a file to
    // read, and none of them is the script: `sed -e 's/a/b/' FILE` edits FILE.
    let mut texts: Vec<(Option<String>, String)> = Vec::new();
    let mut given = false;
    let mut seen_script = false;
    for f in o.flags.iter() {
        let piece = match f.0 {
            'e' => (None, f.1.clone()),
            'f' => match read_file(ctx, &f.1) {
                Ok(d) => (Some(f.1.clone()), String::from_utf8_lossy(&d).into_owned()),
                Err(e) => {
                    println!("sed: {}: {}", f.1, e.text());
                    return 2;
                }
            },
            _ => continue,
        };
        given = true;
        texts.push(piece);
    }
    let mut files: Vec<String> = Vec::new();
    for p in o.ops.iter() {
        // The first positional argument is the script only when no -e or -f
        // gave one. A `-` among the files keeps its place.
        if !given && !seen_script {
            seen_script = true;
            texts.push((None, p.clone()));
            continue;
        }
        files.push(p.clone());
    }
    if files.is_empty() {
        files.push("-".to_string());
    }
    if texts.iter().all(|(_, t)| t.trim().is_empty()) {
        usage_error("sed", "no script given");
        return 2;
    }
    let pieces: Vec<pattern::SedPiece<'_>> = texts
        .iter()
        .map(|(f, t)| match f {
            Some(n) => pattern::SedPiece::named(n, t),
            None => pattern::SedPiece::arg(t),
        })
        .collect();
    let cmds = match pattern::parse_sed_scripts(&pieces, mode) {
        Ok(c) => c,
        Err(e) => {
            println!("{}", e.display());
            return 1;
        }
    };
    // The files a `w` command names are opened before a line is read, in the
    // order the script gives them, and the first opening of a name empties the
    // file. Doing it here is what makes a `w` onto an input file empty that
    // file, and a name that cannot be opened end the run with nothing out.
    let mut opened: Vec<Vec<u8>> = Vec::new();
    for name in pattern::sed_wfiles(&cmds) {
        if opened.contains(&name) {
            continue;
        }
        let path = String::from_utf8_lossy(&name).into_owned();
        match write_file(ctx, &path, &[], false) {
            Ok(()) => opened.push(name),
            Err(e) => {
                println!("sed: {}: {}", path, e.text());
                return 1;
            }
        }
    }
    // The files are one stream: the line count goes on across them, and `$`
    // is the last line of the last.
    let mut run = pattern::SedRun::new(&cmds);
    let mut input = input;
    let mut status = 0;
    for (fi, name) in files.iter().enumerate() {
        let last_file = fi + 1 == files.len();
        // A name the script writes to was opened before this file was read, so
        // an input of that name stands empty by now.
        let data = if name == "-" {
            match input.take() {
                Some(d) => d.to_vec(),
                None => read_terminal(ctx).unwrap_or_default(),
            }
        } else {
            match read_file(ctx, name) {
                Ok(d) => d,
                // A file that is not there is said once and walked past; the
                // rest of the input is still edited, as in BSD sed.
                Err(e) => {
                    println!("sed: {}: {}", name, e.text());
                    status = 1;
                    continue;
                }
            }
        };
        // Output is handed to the shell as the buffer fills, so a long stream
        // costs 64 KiB and not the size of the file.
        let mut alive = true;
        // Only one closure may hold the context, so the one that writes the
        // output also asks whether the run was interrupted, and leaves the
        // answer where the other can read it.
        let stopped = core::cell::Cell::new(false);
        let mut put = |b: &[u8]| {
            if ctx.poll() {
                stopped.set(true);
            }
            if stopped.get() || !ctx.emit(out, b) {
                alive = false;
                return false;
            }
            true
        };
        let mut sink = pattern::Sink::new(&mut put);
        let r = pattern::sed_run(&cmds, &data, quiet, &mut run, last_file, &mut sink, || stopped.get());
        sink.flush();
        if !write_wfiles(ctx, &r.wrote, &mut status) {
            break;
        }
        if let Some(e) = r.err {
            println!("{}", e.display());
            status = 1;
            break;
        }
        if r.quit || !alive {
            break;
        }
        if r.stopped || ctx.interrupted {
            status = 130;
            break;
        }
    }
    status
}

/// Put the lines a `w` command collected into their files, at the end of each
/// one they were written in, which is what the Mac's sed keeps for a name that
/// two commands in a script both write to.
fn write_wfiles(ctx: &mut Ctx, wrote: &[(Vec<u8>, Vec<u8>)], status: &mut i32) -> bool {
    for (name, data) in wrote {
        let path = String::from_utf8_lossy(name).into_owned();
        // The file was opened, and emptied, when the script was read, so what
        // is added now always goes at the end of what is already there.
        match write_file(ctx, &path, data, true) {
            Ok(()) => {}
            Err(e) => {
                // A name that cannot be opened ends the run, with the lines it
                // was to have said still held back.
                println!("sed: {}: {}", path, e.text());
                *status = 1;
                return false;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// grep
// ---------------------------------------------------------------------------

fn grep(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(mut o) = opts("grep", a, pattern::GREP_FLAGS, pattern::GREP_VALUED) else {
        return 2;
    };
    // `-m` wants a number: what it is not is refused the way BSD grep refuses it.
    let limit = match o.get('m') {
        Some(v) => match pattern::parse_max(v) {
            Ok(n) => Some(n),
            Err(m) => {
                println!("grep: {m}");
                return 2;
            }
        },
        None => None,
    };
    let patterns: Vec<String> = if o.has('e') {
        o.flags.iter().filter(|f| f.0 == 'e').map(|f| f.1.clone()).collect()
    } else if o.ops.is_empty() {
        usage_error("grep", "no pattern given");
        return 2;
    } else {
        vec![o.ops.remove(0)]
    };
    let fold = o.has('i') || o.has('y');
    let fixed = o.last_of("EFG") == Some('F');
    let extended = o.last_of("EFG") == Some('E');
    let mut res = Vec::new();
    for p in patterns.iter().flat_map(|p| p.split('\n')) {
        match Regex::new(p, fold, fixed, extended) {
            Ok(r) => res.push(r),
            Err(e) => {
                println!("grep: {e}");
                return 2;
            }
        }
    }
    let recursive = o.has('r') || o.has('R');
    let quiet_errors = o.has('s');
    let mut status = 0;
    let mut files: Vec<String> = o.ops.clone();
    if recursive {
        let implicit = files.is_empty();
        if implicit {
            files.push(".".to_string());
        }
        let (uid, gid) = ctx.ids();
        let cwd = ctx.cwd.clone();
        let mut expanded = Vec::new();
        for f in files {
            let walked = vfs::with(|fs| match locate(fs, &cwd, &f) {
                Ok(id) if fs.node(id).is_some_and(|n| n.is_dir()) => Ok(walk_files(fs, id, if implicit { "" } else { &f }, uid, gid)),
                Ok(_) => Ok(vec![f.clone()]),
                Err(e) => Err(e),
            });
            match walked {
                Some(Ok(list)) => expanded.extend(list),
                Some(Err(e)) => {
                    if !quiet_errors {
                        println!("grep: {f}: {}", e.text());
                    }
                    status = 2;
                }
                None => {}
            }
        }
        files = expanded;
        if files.is_empty() && status == 0 {
            return 1;
        }
    }
    let many = files.len() > 1 || recursive;
    let prefix = (many && !o.has('h')) || o.has('H');
    let mut matched = false;
    let piped = input.is_some();
    let mut input = input;
    let list: Vec<String> = if files.is_empty() {
        vec!["-".to_string()]
    } else {
        files
    };
    let refs: Vec<&Regex> = res.iter().collect();
    for name in &list {
        if ctx.interrupted {
            break;
        }
        let data = if name == "-" {
            if piped {
                Some(input.take().map(<[u8]>::to_vec).unwrap_or_default())
            } else {
                read_terminal(ctx)
            }
        } else {
            match read_file(ctx, name) {
                Ok(d) => Some(d),
                Err(e) => {
                    if !quiet_errors {
                        println!("grep: {name}: {}", e.text());
                    }
                    status = 2;
                    None
                }
            }
        };
        let Some(data) = data else {
            continue;
        };
        let shown = if name == "-" { "(standard input)" } else { name.as_str() };
        let gf = pattern::GrepFlags {
            invert: o.has('v'),
            only_match: o.has('o'),
            line_no: o.has('n'),
            whole: o.has('x'),
            word: o.has('w'),
            count: o.has('c'),
            quiet: o.has('q'),
            list: o.has('l'),
            no_match: o.has('L'),
            max: limit,
            prefix: if prefix { shown } else { "" },
        };
        let gr = pattern::grep_input(&refs, &gf, &data, || ctx.poll());
        if refs.iter().any(|r| r.over()) {
            // The pattern is legal but too costly to answer with back
            // references; that is reported as a bad pattern, with the exit
            // status used for one.
            println!("grep: regular expression too complex");
            return 2;
        }
        if gr.matched {
            matched = true;
        }
        let mut text = gr.out;
        if o.has('q') {
            // -q suppresses all output, trailers included.
        } else if o.has('c') {
            if prefix {
                let _ = write!(Bytes(&mut text), "{shown}:");
            }
            let _ = writeln!(Bytes(&mut text), "{}", gr.count);
        } else if (o.has('l') && gr.count > 0) || (o.has('L') && gr.count == 0) {
            let _ = writeln!(Bytes(&mut text), "{shown}");
        }
        if !ctx.emit(out, &text) {
            break;
        }
        // `-m` ends the reading of one file and not of the run: the next file
        // gets its own count, as the Mac's grep was found to do. Only `-q`,
        // which wants nothing more of anything, ends the whole thing.
        if gr.quit {
            break;
        }
    }
    if o.has('q') {
        return if matched { 0 } else { 1 };
    }
    if ctx.interrupted {
        return 130;
    }
    if status == 2 {
        return 2;
    }
    if matched {
        0
    } else {
        1
    }
}

fn ranges(list: &str) -> Option<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    for part in list.split(',') {
        let (lo, hi) = match part.split_once('-') {
            Some(("", "")) => return None,
            Some((lo, hi)) => (
                if lo.is_empty() { 1 } else { lo.parse().ok()? },
                if hi.is_empty() { usize::MAX } else { hi.parse().ok()? },
            ),
            None => {
                let n = part.parse().ok()?;
                (n, n)
            }
        };
        if lo == 0 || lo > hi {
            return None;
        }
        out.push((lo, hi));
    }
    Some(out)
}

fn cut(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("cut", a, "s", "bcdf") else { return 1 };
    let (mode, list) = match (o.get('f'), o.get('c').or(o.get('b'))) {
        (Some(f), None) => ('f', f),
        (None, Some(c)) => ('c', c),
        _ => {
            usage_error("cut", "you must give one list: -f, -c or -b");
            return 1;
        }
    };
    let Some(want) = ranges(list) else {
        println!("cut: invalid list '{list}'");
        return 1;
    };
    let delim = match o.get('d') {
        None => b'\t',
        Some(d) if d.len() == 1 => d.as_bytes()[0],
        Some(_) => {
            println!("cut: the delimiter must be one character");
            return 1;
        }
    };
    let picked = |i: usize| want.iter().any(|&(lo, hi)| lo <= i && i <= hi);
    let mut status = 0;
    let mut text = Vec::new();
    for (_, data) in gather(ctx, "cut", &o.ops, input, &mut status) {
        for line in lines(&data) {
            if mode == 'c' {
                text.extend(line.iter().enumerate().filter(|(i, _)| picked(i + 1)).map(|(_, &b)| b));
            } else if !line.contains(&delim) {
                if o.has('s') {
                    continue;
                }
                text.extend_from_slice(line);
            } else {
                let mut first = true;
                for (i, field) in line.split(|&b| b == delim).enumerate() {
                    if picked(i + 1) {
                        if !first {
                            text.push(delim);
                        }
                        text.extend_from_slice(field);
                        first = false;
                    }
                }
            }
            text.push(b'\n');
        }
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

fn tr_set(spec: &str) -> Vec<u8> {
    let mut stop = false;
    let raw = unescape(spec.as_bytes(), false, &mut stop);
    let mut set = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'['
            && raw.get(i + 1) == Some(&b':')
            && let Some(len) = raw[i + 2..].windows(2).position(|w| w == b":]")
        {
            let name = &raw[i + 2..i + 2 + len];
            let test: fn(&u8) -> bool = match name {
                b"lower" => u8::is_ascii_lowercase,
                b"upper" => u8::is_ascii_uppercase,
                b"digit" => u8::is_ascii_digit,
                b"alpha" => u8::is_ascii_alphabetic,
                b"alnum" => u8::is_ascii_alphanumeric,
                b"space" => u8::is_ascii_whitespace,
                b"punct" => u8::is_ascii_punctuation,
                b"xdigit" => u8::is_ascii_hexdigit,
                b"blank" => |c: &u8| *c == b' ' || *c == b'\t',
                _ => |_: &u8| false,
            };
            set.extend((0u8..=127).filter(test));
            i += len + 4;
            continue;
        }
        if i + 2 < raw.len() && raw[i + 1] == b'-' && raw[i] <= raw[i + 2] {
            set.extend(raw[i]..=raw[i + 2]);
            i += 3;
        } else {
            set.push(raw[i]);
            i += 1;
        }
    }
    set
}

fn tr(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("tr", a, "ds", "") else { return 1 };
    let (delete, squeeze) = (o.has('d'), o.has('s'));
    let needed = if delete == squeeze { 2 } else { 1 };
    if o.ops.len() < needed || o.ops.len() > 2 || (delete && !squeeze && o.ops.len() > 1) {
        usage_error("tr", if o.ops.len() < needed { "missing operand" } else { "extra operand" });
        return 1;
    }
    let set1 = tr_set(&o.ops[0]);
    let set2 = o.ops.get(1).map(|s| tr_set(s)).unwrap_or_default();
    if !delete && o.ops.len() == 2 && set2.is_empty() && !set1.is_empty() {
        println!("tr: when not truncating set1, string2 must be non-empty");
        return 1;
    }
    let mut map: [u8; 256] = core::array::from_fn(|i| i as u8);
    let mut drop = [false; 256];
    if delete {
        for &c in &set1 {
            drop[c as usize] = true;
        }
    } else if !set2.is_empty() {
        for (i, &c) in set1.iter().enumerate() {
            map[c as usize] = *set2.get(i).unwrap_or(set2.last().unwrap_or(&c));
        }
    }
    let squeeze_set = if o.ops.len() == 2 { &set2 } else { &set1 };
    let mut squeezable = [false; 256];
    if squeeze {
        for &c in squeeze_set {
            squeezable[c as usize] = true;
        }
    }
    let Some(data) = input_or_terminal(ctx, input) else { return 130 };
    let mut text = Vec::with_capacity(data.len());
    for &b in &data {
        if drop[b as usize] {
            continue;
        }
        let c = map[b as usize];
        if squeezable[c as usize] && text.last() == Some(&c) {
            continue;
        }
        text.push(c);
    }
    ctx.emit(out, &text);
    ctx.end(0)
}

fn tee(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("tee", a, "a", "") else { return 1 };
    let Some(data) = input_or_terminal(ctx, input) else { return 130 };
    let mut status = 0;
    for f in &o.ops {
        if let Err(e) = write_file(ctx, f, &data, o.has('a')) {
            println!("tee: {f}: {}", e.text());
            status = 1;
        }
    }
    ctx.emit(out, &data);
    ctx.end(status)
}

fn sha512sum(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("sha512sum", a, "b", "") else { return 1 };
    let mut status = 0;
    let mut text = String::new();
    for (name, data) in gather(ctx, "sha512sum", &o.ops, input, &mut status) {
        let mut sum = sha512::Sha512::new();
        for piece in data.chunks(card::CHUNK) {
            sum.update(piece);
            fiber::share();
        }
        for b in sum.finish() {
            let _ = write!(text, "{b:02x}");
        }
        let _ = writeln!(text, "  {name}");
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}

fn echo(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut newline = true;
    let mut escapes = false;
    let mut start = 0;
    for w in a {
        if w.len() < 2 || !w.starts_with('-') || !w[1..].bytes().all(|b| matches!(b, b'n' | b'e' | b'E')) {
            break;
        }
        for b in w[1..].bytes() {
            match b {
                b'n' => newline = false,
                b'e' => escapes = true,
                _ => escapes = false,
            }
        }
        start += 1;
    }
    let text = a[start..].join(" ");
    let mut stop = false;
    let mut bytes = if escapes { unescape(text.as_bytes(), true, &mut stop) } else { text.into_bytes() };
    if newline && !stop {
        bytes.push(b'\n');
    }
    ctx.emit(out, &bytes);
    0
}

fn printf(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(format) = a.first() else {
        usage_error("printf", "missing operand");
        return 1;
    };
    let args = &a[1..];
    let mut used = 0;
    let mut status = 0;
    let mut text = Vec::new();
    loop {
        let before = used;
        if printf_once(format, args, &mut used, &mut text, &mut status) || used >= args.len() || used == before {
            break;
        }
    }
    ctx.emit(out, &text);
    status
}

fn next_arg<'a>(args: &'a [String], used: &mut usize) -> Option<&'a str> {
    let a = args.get(*used).map(String::as_str);
    *used += 1;
    a
}

fn printf_once(format: &str, args: &[String], used: &mut usize, text: &mut Vec<u8>, status: &mut i32) -> bool {
    let f = format.as_bytes();
    let mut i = 0;
    while i < f.len() {
        match f[i] {
            b'\\' => {
                let len = unescape_len(&f[i..]);
                let mut stop = false;
                text.extend_from_slice(&unescape(&f[i..i + len], false, &mut stop));
                if stop {
                    return true;
                }
                i += len;
            }
            b'%' => {
                i += 1;
                let start = i;
                while i < f.len() && b"-+ 0#".contains(&f[i]) {
                    i += 1;
                }
                let flags = &f[start..i];
                let mut width = 0usize;
                while i < f.len() && f[i].is_ascii_digit() {
                    width = width.saturating_mul(10).saturating_add((f[i] - b'0') as usize).min(4096);
                    i += 1;
                }
                let mut precision = None;
                if f.get(i) == Some(&b'.') {
                    i += 1;
                    let mut p = 0usize;
                    while i < f.len() && f[i].is_ascii_digit() {
                        p = p.saturating_mul(10).saturating_add((f[i] - b'0') as usize).min(4096);
                        i += 1;
                    }
                    precision = Some(p);
                }
                let Some(&conv) = f.get(i) else {
                    text.push(b'%');
                    break;
                };
                i += 1;
                let left = flags.contains(&b'-');
                let zero = flags.contains(&b'0') && !left;
                let body: String = match conv {
                    b'%' => {
                        text.push(b'%');
                        continue;
                    }
                    // What %b makes need not be text: its width and precision count bytes.
                    b'b' => {
                        let mut stop = false;
                        let mut s = unescape(next_arg(args, used).unwrap_or("").as_bytes(), true, &mut stop);
                        s.truncate(precision.unwrap_or(s.len()));
                        let pad = width.saturating_sub(s.len());
                        let at = text.len() + if left { s.len() } else { 0 };
                        text.extend_from_slice(&s);
                        text.splice(at..at, core::iter::repeat_n(b' ', pad));
                        if stop {
                            return true;
                        }
                        continue;
                    }
                    b's' => {
                        let s = next_arg(args, used).unwrap_or("");
                        match precision {
                            Some(p) => s.chars().take(p).collect(),
                            None => s.to_string(),
                        }
                    }
                    b'c' => next_arg(args, used).and_then(|s| s.chars().next()).map(String::from).unwrap_or_default(),
                    b'd' | b'i' | b'u' | b'x' | b'X' | b'o' => {
                        let raw = next_arg(args, used).unwrap_or("0");
                        let v = match raw.trim() {
                            "" => 0,
                            t => match t.strip_prefix('\'').or(t.strip_prefix('"')) {
                                Some(ch) => ch.chars().next().map_or(0, |c| c as i64),
                                None => t.parse::<i64>().unwrap_or_else(|_| {
                                    println!("printf: '{raw}': expected a numeric value");
                                    *status = 1;
                                    0
                                }),
                            },
                        };
                        let digits = match conv {
                            b'x' => format!("{:x}", v),
                            b'X' => format!("{:X}", v),
                            b'o' => format!("{:o}", v),
                            b'u' => format!("{}", v as u64),
                            _ if flags.contains(&b'+') && v >= 0 => format!("+{v}"),
                            _ if flags.contains(&b' ') && v >= 0 => format!(" {v}"),
                            _ => format!("{v}"),
                        };
                        if zero && digits.len() < width {
                            let (sign, num) = if digits.starts_with(['-', '+', ' ']) { digits.split_at(1) } else { ("", digits.as_str()) };
                            format!("{sign}{}{num}", "0".repeat(width - digits.len()))
                        } else {
                            digits
                        }
                    }
                    other => {
                        println!("printf: %{}: invalid conversion", other as char);
                        *status = 1;
                        return true;
                    }
                };
                let pad = width.saturating_sub(body.chars().count());
                if !left {
                    text.extend(core::iter::repeat_n(b' ', pad));
                }
                text.extend_from_slice(body.as_bytes());
                if left {
                    text.extend(core::iter::repeat_n(b' ', pad));
                }
            }
            c => {
                text.push(c);
                i += 1;
            }
        }
    }
    false
}

/// How much of `data` to print at once: `most` bytes, less the start of a
/// character that would be cut in two.
fn whole(data: &[u8], most: usize) -> usize {
    if data.len() <= most {
        return data.len();
    }
    (most - 3..=most).rev().find(|&i| data[i] & 0xC0 != 0x80).unwrap_or(most)
}

fn unescape_len(s: &[u8]) -> usize {
    match s.get(1) {
        Some(b'x') => 2 + s[2..].iter().take(2).take_while(|c| c.is_ascii_hexdigit()).count(),
        Some(c) if (b'0'..=b'7').contains(c) => 2 + s[2..].iter().take(2).take_while(|c| (b'0'..=b'7').contains(*c)).count(),
        Some(_) => 2,
        None => 1,
    }
}

fn seq(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut sep = String::from("\n");
    let mut equal = false;
    let mut nums = Vec::new();
    let mut i = 0;
    while i < a.len() {
        let w = &a[i];
        i += 1;
        match w.as_str() {
            "-w" => equal = true,
            "-s" => match a.get(i) {
                Some(s) => {
                    sep = s.clone();
                    i += 1;
                }
                None => {
                    usage_error("seq", "option requires an argument -- 's'");
                    return 1;
                }
            },
            _ if w.starts_with("-s") => sep = w[2..].to_string(),
            _ => match w.parse::<i64>() {
                Ok(n) => nums.push(n),
                Err(_) => {
                    println!("seq: invalid whole number argument: '{w}'");
                    return 1;
                }
            },
        }
    }
    let (first, step, last) = match nums.as_slice() {
        [l] => (1, 1, *l),
        [f, l] => (*f, 1, *l),
        [f, s, l] => (*f, *s, *l),
        [] => {
            usage_error("seq", "missing operand");
            return 1;
        }
        _ => {
            usage_error("seq", &format!("extra operand '{}'", nums[3]));
            return 1;
        }
    };
    if step == 0 {
        println!("seq: invalid zero increment value: '0'");
        return 1;
    }
    let width = if equal { first.to_string().len().max(last.to_string().len()) } else { 0 };
    let mut text = String::new();
    let mut v = first;
    let mut first_out = true;
    while (step > 0 && v <= last) || (step < 0 && v >= last) {
        if !first_out {
            text.push_str(&sep);
        }
        first_out = false;
        if v < 0 && width > 0 {
            let _ = write!(text, "-{:0>w$}", v.unsigned_abs(), w = width - 1);
        } else {
            let _ = write!(text, "{v:0>width$}");
        }
        if text.len() > 64 << 10 {
            if !ctx.emit(out, text.as_bytes()) {
                return ctx.end(0);
            }
            text.clear();
        }
        match v.checked_add(step) {
            Some(n) => v = n,
            None => break,
        }
    }
    if !first_out {
        text.push('\n');
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(0)
}

fn yes(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let line = if a.is_empty() { "y".to_string() } else { a.join(" ") } + "\n";
    let repeat = (8192 / line.len()).max(1);
    let block = line.repeat(repeat);
    loop {
        if let Out::Buffer(b) = out {
            let room = OUT_MAX - b.len();
            if room < block.len() {
                let whole = room / line.len() * line.len();
                b.extend_from_slice(&block.as_bytes()[..whole]);
                return 0;
            }
        }
        if !ctx.emit(out, block.as_bytes()) {
            return ctx.end(0);
        }
    }
}

fn true_(_: &mut Ctx, _: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    0
}

fn sync(_: &mut Ctx, _: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    match vfs::sync() {
        Ok(()) => 0,
        Err(e) => {
            println!("sync: {}", e.text());
            1
        }
    }
}

fn false_(_: &mut Ctx, _: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    1
}

fn sleep(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    if a.is_empty() {
        usage_error("sleep", "missing operand");
        return 1;
    }
    let mut total_us: u64 = 0;
    for w in a {
        let (num, mult) = match w.as_bytes().last() {
            Some(b's') => (&w[..w.len() - 1], 1),
            Some(b'm') => (&w[..w.len() - 1], 60),
            Some(b'h') => (&w[..w.len() - 1], 3600),
            Some(b'd') => (&w[..w.len() - 1], 86_400),
            _ => (w.as_str(), 1),
        };
        let (whole, frac) = num.split_once('.').unwrap_or((num, ""));
        let whole: Option<u64> = if whole.is_empty() && !frac.is_empty() { Some(0) } else { whole.parse().ok() };
        let frac_ok = frac.bytes().all(|b| b.is_ascii_digit());
        let (Some(whole), true) = (whole, frac_ok) else {
            println!("sleep: invalid time interval '{w}'");
            return 1;
        };
        let mut micros = 0u64;
        for (i, b) in frac.bytes().take(6).enumerate() {
            micros += (b - b'0') as u64 * 10u64.pow(5 - i as u32);
        }
        let us = whole.saturating_mul(1_000_000).saturating_add(micros).saturating_mul(mult);
        total_us = total_us.saturating_add(us);
    }
    let until = timer::now().saturating_add(timer::us_to_ticks(total_us.min(u64::MAX / 1000)));
    ctx.sleep_until(until);
    ctx.end(0)
}

fn env(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let n = a.iter().take_while(|w| assignment(w).is_some()).count();
    let saved = apply(ctx, &a[..n]);
    let status = if n < a.len() {
        dispatch(ctx, &a[n..], input, out)
    } else {
        let mut text = String::new();
        for (k, v) in ctx.env.iter() {
            let _ = writeln!(text, "{k}={v}");
        }
        ctx.emit(out, text.as_bytes());
        0
    };
    restore(ctx, saved);
    status
}

fn printenv(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut text = String::new();
    let mut status = 0;
    if a.is_empty() {
        for (k, v) in ctx.env.iter() {
            let _ = writeln!(text, "{k}={v}");
        }
    }
    for name in a {
        match ctx.var(name) {
            Some(v) => {
                let _ = writeln!(text, "{v}");
            }
            None => status = 1,
        }
    }
    ctx.emit(out, text.as_bytes());
    status
}

fn export(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    if a.is_empty() || a.iter().all(|w| w == "-p") {
        let mut text = String::new();
        for (k, v) in ctx.env.iter() {
            let _ = writeln!(text, "export {k}=\"{v}\"");
        }
        ctx.emit(out, text.as_bytes());
        return 0;
    }
    let mut status = 0;
    for w in a {
        match assignment(w) {
            Some((k, v)) => ctx.set_var(k, v),
            None if valid_name(w) => {
                if ctx.var(w).is_none() {
                    ctx.set_var(w, "");
                }
            }
            None => {
                println!("export: '{w}': not a valid identifier");
                status = 1;
            }
        }
    }
    status
}

fn unset(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    for name in a {
        ctx.env.retain(|(k, _)| k != name);
    }
    0
}

fn program(name: &str) -> Option<String> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let link = format!("/bin/{name}");
    if vfs::with(|fs| fs.resolve(ROOT, &link).is_ok()).unwrap_or(false) {
        return Some(link);
    }
    super::app::find(name)
}

fn which(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut status = 0;
    for name in a {
        if names().any(|c| c == name.as_str()) {
            out!(ctx, out, "/bin/{name}\n");
        } else if let Some(path) = program(name) {
            out!(ctx, out, "{path}\n");
        } else {
            status = 1;
        }
    }
    status
}

fn type_(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut status = 0;
    for name in a {
        if BUILTINS.contains(&name.as_str()) {
            out!(ctx, out, "{name} is a shell builtin\n");
        } else if names().any(|c| c == name.as_str()) {
            out!(ctx, out, "{name} is /bin/{name}\n");
        } else if let Some(path) = program(name) {
            out!(ctx, out, "{name} is {path}\n");
        } else {
            println!("sh: type: {name}: not found");
            status = 1;
        }
    }
    status
}

fn cd(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    if a.len() > 1 {
        println!("cd: too many arguments");
        return 1;
    }
    let target = match a.first().map(String::as_str) {
        None => ctx.var("HOME").unwrap_or(ctx.user.home).to_string(),
        Some("-") => ctx.oldpwd.clone(),
        Some(p) => p.to_string(),
    };
    let (uid, gid) = ctx.ids();
    let result = vfs::with(|fs| {
        let id = locate(fs, ctx.cwd, &target)?;
        let n = node(fs, id)?;
        if !n.is_dir() {
            return Err(Error::NotDirectory);
        }
        if !n.allows(uid, gid, 1) {
            return Err(Error::Permission);
        }
        Ok(fs.path(id))
    })
    .unwrap_or(Err(Error::NotFound));
    match result {
        Ok(path) => {
            if a.first().is_some_and(|p| p == "-") {
                out!(ctx, out, "{path}\n");
            }
            *ctx.oldpwd = core::mem::replace(ctx.cwd, path);
            let pwd = ctx.cwd.clone();
            let old = ctx.oldpwd.clone();
            ctx.set_var("PWD", &pwd);
            ctx.set_var("OLDPWD", &old);
            0
        }
        Err(e) => {
            println!("cd: {target}: {}", e.text());
            1
        }
    }
}

fn pwd(ctx: &mut Ctx, _: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let path = ctx.cwd.clone();
    out!(ctx, out, "{path}\n");
    0
}

struct Entry {
    name: String,
    dir: bool,
    null: bool,
    kind: Kind,
    mode: u16,
    size: usize,
    uid: u32,
    gid: u32,
    mtime: u64,
    links: usize,
    target: Option<String>,
}

fn entry(fs: &Vfs, id: usize, name: &str) -> Option<Entry> {
    let n = fs.node(id)?;
    let links = match &n.kind {
        Kind::Dir => 2 + fs.children(id).unwrap_or_default().iter().filter(|&&k| fs.node(k).is_some_and(|n| n.is_dir())).count(),
        _ => n.nlink as usize,
    };
    Some(Entry {
        name: name.to_string(),
        dir: n.is_dir(),
        null: matches!(n.kind, Kind::Null),
        kind: n.kind,
        mode: n.mode,
        size: n.size(),
        uid: n.uid,
        gid: n.gid,
        mtime: n.mtime,
        links,
        target: (n.kind == Kind::Link).then(|| fs.readlink(id).unwrap_or_default()),
    })
}

fn mode_string(e: &Entry) -> String {
    mode_letters(e.kind, e.mode)
}

/// `-rw-r--r--`: the kind of a file and who may do what with it.
pub(super) fn mode_letters(kind: Kind, m: u16) -> String {
    let mut s = String::with_capacity(10);
    s.push(match kind {
        Kind::Dir => 'd',
        Kind::Link => 'l',
        Kind::Null => 'c',
        Kind::Fifo => 'p',
        Kind::Socket => 's',
        Kind::File => '-',
    });
    for (shift, special, set, unset) in [(6, 0o4000, 's', 'S'), (3, 0o2000, 's', 'S'), (0, 0o1000, 't', 'T')] {
        let bits = (m >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(match (bits & 1 != 0, m & special != 0) {
            (true, true) => set,
            (false, true) => unset,
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    s
}

fn columns(names: &[String], width: usize) -> String {
    let mut text = String::new();
    if names.is_empty() {
        return text;
    }
    let lens: Vec<usize> = names.iter().map(|n| n.chars().count()).collect();
    let mut cols = names.len().min(width / 3).max(1);
    let mut widths = Vec::new();
    while cols > 1 {
        let rows = names.len().div_ceil(cols);
        let used_cols = names.len().div_ceil(rows);
        widths = (0..used_cols).map(|c| (c * rows..((c + 1) * rows).min(names.len())).map(|i| lens[i]).max().unwrap_or(0) + 2).collect();
        if widths.iter().sum::<usize>() - 2 <= width {
            break;
        }
        cols -= 1;
    }
    if cols <= 1 {
        for n in names {
            let _ = writeln!(text, "{n}");
        }
        return text;
    }
    let rows = names.len().div_ceil(cols);
    for r in 0..rows {
        let mut line = String::new();
        let mut c = 0;
        while r + c * rows < names.len() {
            let i = r + c * rows;
            line.push_str(&names[i]);
            if r + (c + 1) * rows < names.len() {
                for _ in lens[i]..widths[c] {
                    line.push(' ');
                }
            }
            c += 1;
        }
        let _ = writeln!(text, "{line}");
    }
    text
}

fn ls(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("ls", a, "aAdFhlrRSt1C", "") else { return 2 };
    let all = o.has('a');
    let almost = o.has('A');
    let long = o.has('l');
    let one = o.has('1') || ((matches!(out, Out::Buffer(_)) || super::app::stdout_piped(ctx.pid)) && !o.has('C'));
    let (uid, gid) = ctx.ids();
    let ops = if o.ops.is_empty() { vec![".".to_string()] } else { o.ops.clone() };
    let mut status = 0;
    let mut files: Vec<Entry> = Vec::new();
    let mut dirs: Vec<(String, usize)> = Vec::new();
    let cwd = ctx.cwd.clone();
    let mut missing = Vec::new();
    crate::netfs::patient(|| {
        vfs::with(|fs| {
            files.clear();
            dirs.clear();
            missing.clear();
            for op in &ops {
                let found = if long || o.has('d') || o.has('F') { locate_link(fs, &cwd, op) } else { locate(fs, &cwd, op) };
                match found {
                    Ok(id) if fs.node(id).is_some_and(|n| n.is_dir()) && !o.has('d') => dirs.push((op.clone(), id)),
                    Ok(id) => files.extend(entry(fs, id, op)),
                    Err(e) => missing.push((op.clone(), e)),
                }
            }
        })
    });
    for (op, e) in missing {
        println!("ls: cannot access '{op}': {}", e.text());
        status = 2;
    }
    let sorter = |list: &mut Vec<Entry>| {
        if o.has('t') {
            list.sort_by(|x, y| y.mtime.cmp(&x.mtime).then_with(|| x.name.cmp(&y.name)));
        } else if o.has('S') {
            list.sort_by(|x, y| y.size.cmp(&x.size).then_with(|| x.name.cmp(&y.name)));
        } else {
            list.sort_by(|x, y| x.name.cmp(&y.name));
        }
        if o.has('r') {
            list.reverse();
        }
    };
    let width = console::screen_size().map_or(80, |(c, _)| c);
    let render = |list: &[Entry], total: bool| -> String {
        let decorate = |e: &Entry| {
            let mark = if !o.has('F') {
                ""
            } else if e.dir {
                "/"
            } else if e.target.is_some() {
                if long { "" } else { "@" }
            } else if e.mode & 0o111 != 0 {
                "*"
            } else {
                ""
            };
            format!("{}{mark}", e.name)
        };
        if !long {
            let names: Vec<String> = list.iter().map(decorate).collect();
            if one {
                return names.iter().map(|n| format!("{n}\n")).collect();
            }
            return columns(&names, width);
        }
        let size_text = |e: &Entry| if o.has('h') { human(e.size as u64) } else { e.size.to_string() };
        let owners: Vec<(String, String)> = list.iter().map(|e| (user_name(e.uid), group_name(e.gid))).collect();
        let lw = list.iter().map(|e| e.links.to_string().len()).max().unwrap_or(1);
        let ow = owners.iter().map(|o| o.0.len()).max().unwrap_or(1);
        let gw = owners.iter().map(|o| o.1.len()).max().unwrap_or(1);
        let sw = list.iter().map(|e| size_text(e).len()).max().unwrap_or(1);
        let mut text = String::new();
        if total {
            let blocks: usize = list.iter().map(|e| e.size.div_ceil(1024)).sum();
            let _ = writeln!(text, "total {}", if o.has('h') { human(blocks as u64 * 1024) } else { blocks.to_string() });
        }
        for (e, (owner, group)) in list.iter().zip(&owners) {
            let _ = writeln!(
                text,
                "{} {:>lw$} {:<ow$} {:<gw$} {:>sw$} {} {}",
                mode_string(e),
                e.links,
                owner,
                group,
                size_text(e),
                clock::Short(e.mtime),
                match &e.target {
                    Some(t) => format!("{} -> {t}", decorate(e)),
                    None => decorate(e),
                }
            );
        }
        text
    };
    let mut text = String::new();
    sorter(&mut files);
    text.push_str(&render(&files, false));
    let headers = dirs.len() + files.len() > 1 || o.has('R');
    dirs.sort_by(|x, y| x.0.cmp(&y.0));
    if o.has('r') {
        dirs.reverse();
    }
    let mut first = files.is_empty();
    let mut queue: Vec<(String, usize)> = dirs.into_iter().rev().collect();
    while let Some((path, id)) = queue.pop() {
        if ctx.poll() {
            break;
        }
        let listing = crate::netfs::patient(|| vfs::with(|fs| {
            let n = node(fs, id)?;
            if !n.allows(uid, gid, 4) {
                return Err(Error::Permission);
            }
            let mut list = Vec::new();
            if all {
                list.extend(entry(fs, id, "."));
                list.extend(entry(fs, n.parent, ".."));
            }
            for c in fs.children(id)? {
                if let Some(k) = fs.node(c)
                    && (all || almost || !k.name.starts_with('.'))
                {
                    list.extend(entry(fs, c, &k.name));
                }
            }
            let subdirs: Vec<(String, usize)> = fs
                .children(id)?
                .iter()
                .filter_map(|&c| fs.node(c).filter(|k| k.is_dir() && (all || almost || !k.name.starts_with('.'))).map(|k| (join(&path, &k.name), c)))
                .collect();
            Ok((list, subdirs))
        })
        .unwrap_or(Err(Error::NotFound)));
        if headers {
            let _ = writeln!(text, "{}{path}:", if first { "" } else { "\n" });
        }
        first = false;
        match listing {
            Ok((mut list, mut subdirs)) => {
                sorter(&mut list);
                text.push_str(&render(&list, true));
                if o.has('R') {
                    subdirs.sort_by(|x, y| x.0.cmp(&y.0));
                    if !o.has('r') {
                        subdirs.reverse();
                    }
                    queue.extend(subdirs);
                }
            }
            Err(e) => {
                println!("ls: cannot open directory '{path}': {}", e.text());
                status = 2;
            }
        }
        if text.len() > 64 << 10 {
            if !ctx.emit(out, text.as_bytes()) {
                return ctx.end(status);
            }
            text.clear();
        }
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}

fn mkdir(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("mkdir", a, "pv", "") else { return 1 };
    if o.ops.is_empty() {
        usage_error("mkdir", "missing operand");
        return 1;
    }
    let (uid, gid) = ctx.ids();
    let mut status = 0;
    for op in &o.ops {
        let result = vfs::with(|fs| {
            let cwd = here(fs, ctx.cwd);
            if o.has('p') {
                let mut at = if op.starts_with('/') { ROOT } else { cwd };
                for part in op.split('/').filter(|p| !p.is_empty()) {
                    at = match fs.lookup(at, part) {
                        Ok(id) if fs.node(id).is_some_and(|n| n.is_dir()) => id,
                        Ok(id) if fs.is_link(id) && fs.resolve(at, part).is_ok_and(|t| fs.node(t).is_some_and(|n| n.is_dir())) => fs.resolve(at, part)?,
                        Ok(_) => return Err(Error::Exists),
                        Err(Error::NotFound) => {
                            may_add(fs, at, uid, gid)?;
                            fs.create(at, part, true, uid, gid)?
                        }
                        Err(e) => return Err(e),
                    };
                }
                return Ok(());
            }
            let (parent, name) = fs.split(cwd, op)?;
            if fs.lookup(parent, name).is_ok() {
                return Err(Error::Exists);
            }
            may_add(fs, parent, uid, gid)?;
            fs.create(parent, name, true, uid, gid).map(|_| ())
        })
        .unwrap_or(Err(Error::NotFound));
        if let Err(e) = result {
            println!("mkdir: cannot create directory '{op}': {}", e.text());
            status = 1;
        }
    }
    status
}

fn rmdir(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    if a.is_empty() {
        usage_error("rmdir", "missing operand");
        return 1;
    }
    let (uid, gid) = ctx.ids();
    let mut status = 0;
    for op in a {
        let result = vfs::with(|fs| {
            if op.trim_end_matches('/').rsplit('/').next().is_some_and(|b| b == "." || b == "..") {
                return Err(Error::InvalidName);
            }
            let id = locate(fs, ctx.cwd, op)?;
            if !node(fs, id)?.is_dir() {
                return Err(Error::NotDirectory);
            }
            may_unlink(fs, id, uid, gid)?;
            fs.remove(id, false)
        })
        .unwrap_or(Err(Error::NotFound));
        if let Err(e) = result {
            println!("rmdir: failed to remove '{op}': {}", e.text());
            status = 1;
        }
    }
    status
}

fn rm(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("rm", a, "rRfvdi", "") else { return 1 };
    let recursive = o.has('r') || o.has('R');
    let force = o.has('f');
    if o.ops.is_empty() && !force {
        usage_error("rm", "missing operand");
        return 1;
    }
    let (uid, gid) = ctx.ids();
    let mut status = 0;
    for op in &o.ops {
        if op.trim_end_matches('/').rsplit('/').next().is_some_and(|b| b == "." || b == "..") {
            println!("rm: refusing to remove '.' or '..' directory: skipping '{op}'");
            status = 1;
            continue;
        }
        let result = vfs::with(|fs| {
            let id = locate_link(fs, ctx.cwd, op)?;
            if id == ROOT {
                return Err(Error::Busy);
            }
            let n = node(fs, id)?;
            if n.is_dir() && !recursive && !(o.has('d') && fs.children(id).is_ok_and(|c| c.is_empty())) {
                return Err(Error::IsDirectory);
            }
            may_unlink(fs, id, uid, gid)?;
            if uid != 0 && n.is_dir() {
                let mut stack = vec![id];
                while let Some(d) = stack.pop() {
                    if let Some(k) = fs.node(d).filter(|k| k.is_dir()) {
                        if !k.allows(uid, gid, 2) || !k.allows(uid, gid, 1) {
                            return Err(Error::Permission);
                        }
                        stack.extend(fs.children(d)?);
                    }
                }
            }
            fs.remove(id, true)
        })
        .unwrap_or(Err(Error::NotFound));
        match result {
            Ok(()) => {}
            Err(Error::NotFound) if force => {}
            Err(Error::Busy) => {
                println!("rm: it is dangerous to operate recursively on '/'");
                status = 1;
            }
            Err(e) => {
                println!("rm: cannot remove '{op}': {}", e.text());
                status = 1;
            }
        }
    }
    status
}

fn remote(fs: &Vfs, id: usize) -> bool {
    fs.volume_of(id).is_some() && !vfs::cacheable(id)
}

/// The bytes of one file, piece by piece: a big file is seconds of work, and the desktop has its
/// turn after every piece. `Ok(false)`: stopped by Ctrl-C.
fn copy_bytes(ctx: &mut Ctx, src: usize, dst: usize, buf: &mut Vec<u8>) -> Result<bool, Error> {
    let (local, far) = vfs::with(|fs| (fs.volume_of(dst).is_none(), remote(fs, src) || remote(fs, dst))).ok_or(Error::Busy)?;
    let piece = if far { COPY_STEP } else { card::CHUNK };
    if buf.len() < piece {
        buf.try_reserve_exact(piece - buf.len()).map_err(|_| Error::NoSpace)?;
        buf.resize(piece, 0);
    }
    crate::netfs::patient(|| vfs::with(|fs| fs.truncate(dst, 0)).unwrap_or(Err(Error::Busy)))?;
    let mut off = 0u64;
    loop {
        if ctx.poll() {
            return Ok(false);
        }
        let n = crate::netfs::patient(|| vfs::with(|fs| fs.read_at(src, off, &mut buf[..piece])).unwrap_or(Err(Error::Busy)))?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        if far {
            crate::netfs::patient(|| vfs::with(|fs| if local { fs.write(dst, chunk, true) } else { fs.write_at(dst, off, chunk) }).unwrap_or(Err(Error::Busy)))?;
        } else if local {
            card::add(dst, chunk, true)?;
        } else {
            card::save(dst, off, chunk)?;
        }
        off += n as u64;
        crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
    }
    if far {
        crate::netfs::patient(|| vfs::with(|fs| fs.flush(dst)).unwrap_or(Err(Error::Busy)))?;
    }
    if !local {
        vfs::with(|fs| fs.written(dst));
    }
    Ok(true)
}

/// One thing to copy, and what it was called on the command line.
struct Tree {
    from: usize,
    /// What is still to be made: the original, the folder it goes to, its name there.
    stack: Vec<(usize, usize, String)>,
    op: String,
    dest: String,
}

impl Tree {
    fn new(from: usize, parent: usize, name: &str, op: &str, dest: &str) -> Self {
        Self { from, stack: vec![(from, parent, name.to_string())], op: op.to_string(), dest: dest.to_string() }
    }
}

/// How many names one hold of the volume makes before the desktop has its turn.
const NAMES_STEP: usize = 8;

/// Copies whole trees, a few names and then their bytes at a time. With `take` the original of
/// each goes away (`mv` to another volume), but only when every byte of its copy is on the disk.
fn copy_trees(ctx: &mut Ctx, cmd: &str, trees: Vec<Tree>, take: bool) -> i32 {
    let (uid, gid) = ctx.ids();
    let mut status = 0;
    let mut buf = Vec::new();
    let (mut saved, mut done) = (0, Vec::new());
    let mut last = None;
    for mut t in trees {
        let (mut good, mut files) = (true, Vec::new());
        while good && !t.stack.is_empty() {
            let made = crate::netfs::patient(|| vfs::with(|fs| copy_names(fs, &mut t.stack, &mut files, uid, gid)).unwrap_or(Err(Error::Busy)));
            for (src, dst) in files.drain(..) {
                match copy_bytes(ctx, src, dst, &mut buf) {
                    Ok(true) => (saved, last) = (saved + 1, Some(dst)),
                    Ok(false) => return ctx.end(status),
                    Err(e) => {
                        let shown = vfs::with(|fs| fs.path(dst)).unwrap_or_default();
                        println!("{cmd}: cannot copy to '{shown}': {}", e.text());
                        good = false;
                    }
                }
            }
            if let Err(e) = made {
                println!("{cmd}: cannot {} '{}' to '{}': {}", if take { "move" } else { "copy" }, t.op, t.dest, e.text());
                good = false;
            }
            fiber::share();
            if ctx.poll() {
                return ctx.end(status);
            }
        }
        if good { done.push(t.from) } else { status = 1 }
    }
    // One wait for the disk after the last file, not one after each.
    let settled = match last {
        None => Ok(()),
        Some(one) if saved == 1 => match vfs::with(|fs| fs.volume_of(one).is_none() || remote(fs, one)) {
            Some(true) => Ok(()),
            _ => card::on_disk(one),
        },
        Some(_) => vfs::sync(),
    };
    if let Err(e) = settled {
        println!("{cmd}: cannot save: {}", e.text());
        return 1;
    }
    for from in done.into_iter().filter(|_| take) {
        if let Err(e) = vfs::with(|fs| fs.remove(from, true)).unwrap_or(Err(Error::Busy)) {
            println!("{cmd}: copied, but the original stays: {}", e.text());
            status = 1;
        }
    }
    ctx.end(status)
}

/// The next few names of a tree; the files among them are left in `files`, still without bytes.
fn copy_names(fs: &mut Vfs, stack: &mut Vec<(usize, usize, String)>, files: &mut Vec<(usize, usize)>, uid: u32, gid: u32) -> Result<(), Error> {
    for _ in 0..NAMES_STEP {
        let Some((s, p, n)) = stack.last().cloned() else { break };
        copy_name(fs, stack, files, (s, p, &n), (uid, gid))?;
    }
    Ok(())
}

/// Makes one name. It leaves the stack when that has worked, so a network volume may ask again.
fn copy_name(fs: &mut Vfs, stack: &mut Vec<(usize, usize, String)>, files: &mut Vec<(usize, usize)>, (s, p, n): (usize, usize, &str), (uid, gid): (u32, u32)) -> Result<(), Error> {
    let node = node(fs, s)?;
    if !node.allows(uid, gid, 4) {
        return Err(Error::Permission);
    }
    let mode = node.mode & 0o777;
    if node.kind == Kind::Link {
        let to = fs.readlink(s)?;
        if let Ok(old) = fs.lookup(p, n) {
            if old == s {
                stack.pop();
                return Ok(());
            }
            if fs.node(old).is_some_and(|o| o.is_dir()) {
                return Err(Error::IsDirectory);
            }
            may_unlink(fs, old, uid, gid)?;
            fs.remove(old, false)?;
        }
        may_add(fs, p, uid, gid)?;
        fs.symlink(p, n, &to, uid, gid)?;
        stack.pop();
        return Ok(());
    }
    if node.is_dir() {
        let target = match fs.lookup(p, n) {
            Ok(t) if fs.node(t).is_some_and(|n| n.is_dir()) => t,
            Ok(_) => return Err(Error::NotDirectory),
            Err(_) => {
                may_add(fs, p, uid, gid)?;
                let t = fs.create(p, n, true, uid, gid)?;
                fs.set_mode(t, mode)?;
                t
            }
        };
        let inside = sorted_children(fs, s);
        stack.pop();
        stack.extend(inside.into_iter().rev().map(|(c, name)| (c, target, name)));
        return Ok(());
    }
    let target = match fs.lookup(p, n) {
        Ok(t) if fs.node(t).is_some_and(|n| n.is_dir()) => return Err(Error::IsDirectory),
        Ok(t) => {
            if !node_allows(fs, t, uid, gid, 2) {
                return Err(Error::Permission);
            }
            t
        }
        Err(_) => {
            may_add(fs, p, uid, gid)?;
            let t = fs.create(p, n, false, uid, gid)?;
            fs.set_mode(t, mode)?;
            t
        }
    };
    if target != s {
        files.push((s, target));
    }
    stack.pop();
    Ok(())
}

fn node_allows(fs: &Vfs, id: usize, uid: u32, gid: u32, bit: u16) -> bool {
    fs.node(id).is_some_and(|n| n.allows(uid, gid, bit))
}

fn last_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

fn cp(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("cp", a, "rRafpvi", "") else { return 1 };
    let recursive = o.has('r') || o.has('R') || o.has('a');
    let trees = RefCell::new(Vec::new());
    let status = move_or_copy(ctx, "cp", &o.ops, !recursive, |fs, src, parent, name, _, _, op, dest| {
        let n = node(fs, src)?;
        if n.is_dir() && !recursive {
            println!("cp: -r not specified; omitting directory '{op}'");
            return Err(None);
        }
        if n.is_dir() && fs.is_ancestor(src, parent) {
            println!("cp: cannot copy a directory, '{op}', into itself, '{dest}'");
            return Err(None);
        }
        trees.borrow_mut().push(Tree::new(src, parent, name, op, dest));
        Ok(())
    });
    copy_trees(ctx, "cp", trees.into_inner(), false).max(status)
}

fn mv(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("mv", a, "fvin", "") else { return 1 };
    let trees = RefCell::new(Vec::new());
    let status = move_or_copy(ctx, "mv", &o.ops, false, |fs, src, parent, name, uid, gid, op, dest| {
        if src == ROOT {
            return Err(Some(Error::Busy));
        }
        if fs.is_ancestor(src, parent) {
            println!("mv: cannot move '{op}' to a subdirectory of itself, '{dest}'");
            return Err(None);
        }
        may_unlink(fs, src, uid, gid)?;
        may_add(fs, parent, uid, gid)?;
        if let Ok(existing) = fs.lookup(parent, name)
            && existing != src
        {
            may_unlink(fs, existing, uid, gid)?;
        }
        match fs.rename(src, parent, name) {
            Err(Error::CrossDevice) => {
                trees.borrow_mut().push(Tree::new(src, parent, name, op, dest));
                Ok(())
            }
            r => Ok(r?),
        }
    });
    copy_trees(ctx, "mv", trees.into_inner(), true).max(status)
}

fn move_or_copy(
    ctx: &mut Ctx,
    cmd: &str,
    ops: &[String],
    follow: bool,
    f: impl Fn(&mut Vfs, usize, usize, &str, u32, u32, &str, &str) -> Result<(), Option<Error>>,
) -> i32 {
    if ops.len() < 2 {
        usage_error(cmd, if ops.is_empty() { "missing file operand" } else { "missing destination file operand" });
        return 1;
    }
    let (sources, dest) = ops.split_at(ops.len() - 1);
    let dest = &dest[0];
    let (uid, gid) = ctx.ids();
    let cwd = ctx.cwd.clone();
    let mut status = 0;
    vfs::with(|fs| {
        let here_id = here(fs, &cwd);
        let dest_dir = locate(fs, &cwd, dest).ok().filter(|&d| fs.node(d).is_some_and(|n| n.is_dir()));
        if sources.len() > 1 && dest_dir.is_none() {
            println!("{cmd}: target '{dest}': Not a directory");
            status = 1;
            return;
        }
        for op in sources {
            let src = match if follow { locate(fs, &cwd, op) } else { locate_link(fs, &cwd, op) } {
                Ok(s) => s,
                Err(e) => {
                    println!("{cmd}: cannot stat '{op}': {}", e.text());
                    status = 1;
                    continue;
                }
            };
            let target = match dest_dir {
                Some(d) => Ok((d, last_name(op).to_string(), join(dest, last_name(op)))),
                None => fs.split(here_id, dest).map(|(p, n)| (p, n.to_string(), dest.clone())),
            };
            let result = target.map_err(Some).and_then(|(parent, name, shown)| f(fs, src, parent, &name, uid, gid, op, &shown));
            match result {
                Ok(()) => {}
                Err(None) => status = 1,
                Err(Some(e)) => {
                    println!("{cmd}: cannot {} '{op}' to '{dest}': {}", if cmd == "cp" { "copy" } else { "move" }, e.text());
                    status = 1;
                }
            }
        }
    });
    status
}

fn touch(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("touch", a, "cam", "") else { return 1 };
    if o.ops.is_empty() {
        usage_error("touch", "missing file operand");
        return 1;
    }
    let (uid, gid) = ctx.ids();
    let mut status = 0;
    for op in &o.ops {
        let result = vfs::with(|fs| {
            let cwd = here(fs, ctx.cwd);
            match fs.resolve(cwd, op) {
                Ok(id) => {
                    let n = node(fs, id)?;
                    if uid != 0 && n.uid != uid && !n.allows(uid, gid, 2) {
                        return Err(Error::Permission);
                    }
                    fs.touch(id);
                    Ok(())
                }
                Err(Error::NotFound) if o.has('c') => Ok(()),
                Err(Error::NotFound) => {
                    let (parent, name) = fs.split(cwd, op)?;
                    may_add(fs, parent, uid, gid)?;
                    fs.create(parent, name, false, uid, gid).map(|_| ())
                }
                Err(e) => Err(e),
            }
        })
        .unwrap_or(Err(Error::NotFound));
        if let Err(e) = result {
            println!("touch: cannot touch '{op}': {}", e.text());
            status = 1;
        }
    }
    status
}

fn parse_mode(spec: &str, old: u16, dir: bool) -> Option<u16> {
    if spec.bytes().all(|b| (b'0'..=b'7').contains(&b)) && !spec.is_empty() {
        return u16::from_str_radix(spec, 8).ok().filter(|&m| m <= 0o7777);
    }
    let mut mode = old;
    for clause in spec.split(',') {
        let b = clause.as_bytes();
        let mut i = 0;
        let mut who = 0u16;
        while i < b.len() && b"ugoa".contains(&b[i]) {
            who |= match b[i] {
                b'u' => 0o4700,
                b'g' => 0o2070,
                b'o' => 0o1007,
                _ => 0o7777,
            };
            i += 1;
        }
        if who == 0 {
            who = 0o7777;
        }
        if i == b.len() {
            return None;
        }
        while i < b.len() {
            let op = b[i];
            if !b"+-=".contains(&op) {
                return None;
            }
            i += 1;
            let mut bits = 0u16;
            while i < b.len() && !b"+-=".contains(&b[i]) {
                bits |= match b[i] {
                    b'r' => 0o444,
                    b'w' => 0o222,
                    b'x' => 0o111,
                    b'X' if dir || mode & 0o111 != 0 => 0o111,
                    b'X' => 0,
                    b's' => 0o6000,
                    b't' => 0o1000,
                    _ => return None,
                };
                i += 1;
            }
            let bits = bits & who;
            match op {
                b'+' => mode |= bits,
                b'-' => mode &= !bits,
                _ => mode = (mode & !(who & 0o7777)) | bits,
            }
        }
    }
    Some(mode)
}

fn chmod(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let recursive = a.iter().any(|w| w == "-R");
    let rest: Vec<&String> = a.iter().filter(|w| *w != "-R").collect();
    let Some((spec, files)) = rest.split_first() else {
        usage_error("chmod", "missing operand");
        return 1;
    };
    if files.is_empty() {
        usage_error("chmod", &format!("missing operand after '{spec}'"));
        return 1;
    }
    let (uid, _) = ctx.ids();
    let mut status = 0;
    for op in files {
        let result = vfs::with(|fs| {
            let id = locate(fs, ctx.cwd, op)?;
            let mut stack = vec![id];
            while let Some(at) = stack.pop() {
                let n = node(fs, at)?;
                if uid != 0 && n.uid != uid {
                    return Err(Error::Permission);
                }
                let mode = parse_mode(spec, n.mode, n.is_dir()).ok_or(Error::InvalidName)?;
                if recursive && let Ok(c) = fs.children(at) {
                    stack.extend(c);
                }
                fs.set_mode(at, mode)?;
            }
            Ok(())
        })
        .unwrap_or(Err(Error::NotFound));
        match result {
            Ok(()) => {}
            Err(Error::InvalidName) => {
                println!("chmod: invalid mode: '{spec}'");
                return 1;
            }
            Err(Error::Permission) => {
                println!("chmod: changing permissions of '{op}': Operation not permitted");
                status = 1;
            }
            Err(e) => {
                println!("chmod: cannot access '{op}': {}", e.text());
                status = 1;
            }
        }
    }
    status
}

/// The block `stat FILE` prints, when no format was asked for.
pub(super) fn plain_stat(ctx: &Ctx, op: &str, follow: bool, text: &mut String) -> i32 {
    let found = vfs::with(|fs| if follow { locate(fs, ctx.cwd, op) } else { locate_link(fs, ctx.cwd, op) }.and_then(|id| entry(fs, id, op).map(|e| (id, e)).ok_or(Error::NotFound)))
        .unwrap_or(Err(Error::NotFound));
    let (id, e) = match found {
        Ok(x) => x,
        Err(err) => {
            println!("stat: cannot statx '{op}': {}", err.text());
            return 1;
        }
    };
    let kind = if e.dir {
        "directory"
    } else if e.target.is_some() {
        "symbolic link"
    } else if e.null {
        "character special file"
    } else if e.size == 0 {
        "regular empty file"
    } else {
        "regular file"
    };
    let off = crate::tz::offset(e.mtime);
    let c = clock::civil((e.mtime as i64 + off as i64).max(0) as u64);
    match &e.target {
        Some(t) => {
            let _ = writeln!(text, "  File: {} -> {t}", e.name);
        }
        None => {
            let _ = writeln!(text, "  File: {}", e.name);
        }
    }
    let _ = writeln!(text, "  Size: {:<15} Blocks: {:<10} IO Block: 4096   {kind}", e.size, e.size.div_ceil(512));
    let _ = writeln!(text, "Device: 0,1\tInode: {:<11} Links: {}", vfs::inode(id), e.links);
    let _ = writeln!(
        text,
        "Access: ({:04o}/{})  Uid: ({:>5}/{:>8})   Gid: ({:>5}/{:>8})",
        e.mode,
        mode_string(&e),
        e.uid,
        user_name(e.uid),
        e.gid,
        group_name(e.gid)
    );
    let _ = writeln!(
        text,
        "Modify: {}-{:02}-{:02} {:02}:{:02}:{:02}.000000000 {}",
        c.year,
        c.month,
        c.day,
        c.hour,
        c.minute,
        c.second,
        crate::tz::numeric(off)
    );
    0
}

fn du(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("du", a, "ahsc", "") else { return 1 };
    let ops = if o.ops.is_empty() { vec![".".to_string()] } else { o.ops.clone() };
    let show = |kib: u64| if o.has('h') { human(kib * 1024) } else { kib.to_string() };
    let mut text = String::new();
    let mut status = 0;
    let mut grand = 0;
    let cwd = ctx.cwd.clone();
    vfs::with(|fs| {
        for op in &ops {
            let Ok(start) = locate_link(fs, &cwd, op) else {
                println!("du: cannot access '{op}': No such file or directory");
                status = 1;
                continue;
            };
            let mut order = Vec::new();
            let mut stack = vec![(start, op.clone(), 0usize)];
            while let Some((id, path, depth)) = stack.pop() {
                order.push((id, path.clone(), depth));
                for (c, name) in sorted_children(fs, id) {
                    stack.push((c, join(&path, &name), depth + 1));
                }
            }
            let mut sums: BTreeMap<usize, u64> = BTreeMap::new();
            for (id, path, depth) in order.into_iter().rev() {
                let Some(n) = fs.node(id) else { continue };
                let own = if n.is_dir() { 0 } else { n.size().div_ceil(1024) as u64 };
                let total = own + sums.get(&id).copied().unwrap_or(0);
                *sums.entry(n.parent).or_insert(0) += if id == start { 0 } else { total };
                if id == start {
                    grand += total;
                }
                let print = if o.has('s') { depth == 0 } else { n.is_dir() || o.has('a') || depth == 0 };
                if print {
                    let _ = writeln!(text, "{}\t{path}", show(total));
                }
            }
        }
    });
    if o.has('c') {
        let _ = writeln!(text, "{}\ttotal", show(grand));
    }
    ctx.emit(out, text.as_bytes());
    status
}

fn df(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("df", a, "hkT", "") else { return 1 };
    let Some(((used, quota, _, _), volumes)) = vfs::with(|fs| (fs.usage(), fs.volumes())) else { return 1 };
    let mut rows = vec![(String::from("ramfs"), quota as u64, used as u64, String::from("/"))];
    for v in volumes {
        rows.push((v.device.clone(), v.total, v.total.saturating_sub(v.free), v.path.clone()));
    }
    let (layers, _, bytes) = vfs::layers();
    if layers > 0 {
        rows.insert(1, (String::from("packages"), bytes, bytes, String::from("/usr")));
    }
    let width = rows.iter().map(|r| r.0.len()).max().unwrap_or(5).max(10);
    let mut text = if o.has('h') {
        format!("{:<width$} {:>6} {:>6} {:>6} Use% Mounted on\n", "Filesystem", "Size", "Used", "Avail")
    } else {
        format!("{:<width$} {:>10} {:>10} {:>10} Use% Mounted on\n", "Filesystem", "1K-blocks", "Used", "Available")
    };
    for (name, size, used, at) in rows {
        let avail = size.saturating_sub(used);
        let pct = (used * 100).div_ceil(size.max(1));
        if o.has('h') {
            text.push_str(&format!("{name:<width$} {:>6} {:>6} {:>6} {pct:>3}% {at}\n", human(size), human(used), human(avail)));
        } else {
            text.push_str(&format!("{name:<width$} {:>10} {:>10} {:>10} {pct:>3}% {at}\n", size / 1024, used.div_ceil(1024), avail / 1024));
        }
    }
    ctx.emit(out, text.as_bytes());
    0
}

fn find(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let split = a.iter().position(|w| w.starts_with('-') || w == "!" || w == "(").unwrap_or(a.len());
    let mut paths: Vec<String> = a[..split].to_vec();
    if paths.is_empty() {
        paths.push(".".to_string());
    }
    let mut names: Vec<(String, bool, bool)> = Vec::new();
    let mut kind: Option<char> = None;
    let mut max_depth = usize::MAX;
    let mut min_depth = 0;
    let mut negate = false;
    let mut i = split;
    while i < a.len() {
        let w = a[i].as_str();
        i += 1;
        match w {
            "!" | "-not" => {
                negate = !negate;
                continue;
            }
            "-print" => {}
            "-name" | "-iname" | "-type" | "-maxdepth" | "-mindepth" => {
                let Some(v) = a.get(i) else {
                    println!("find: missing argument to '{w}'");
                    return 1;
                };
                i += 1;
                match w {
                    "-name" | "-iname" => names.push((v.clone(), w == "-iname", negate)),
                    "-type" => {
                        kind = match v.as_str() {
                            "f" => Some('f'),
                            "d" => Some('d'),
                            "l" => Some('l'),
                            other => {
                                println!("find: unknown argument to -type: {other}");
                                return 1;
                            }
                        }
                    }
                    _ => {
                        let Ok(n) = v.parse::<usize>() else {
                            println!("find: expected a positive whole number after '{w}'");
                            return 1;
                        };
                        if w == "-maxdepth" {
                            max_depth = n;
                        } else {
                            min_depth = n;
                        }
                    }
                }
            }
            _ => {
                println!("find: unknown predicate '{w}'");
                return 1;
            }
        }
        negate = false;
    }
    let (uid, gid) = ctx.ids();
    let cwd = ctx.cwd.clone();
    let mut status = 0;
    let mut text = String::new();
    vfs::with(|fs| {
        for p in &paths {
            let Ok(start) = locate_link(fs, &cwd, p) else {
                println!("find: '{p}': No such file or directory");
                status = 1;
                continue;
            };
            let mut stack = vec![(start, p.clone(), 0usize)];
            while let Some((id, path, depth)) = stack.pop() {
                let Some(n) = fs.node(id) else { continue };
                let name = if id == start { last_name(p) } else { n.name.as_str() };
                let type_ok = match kind {
                    Some('f') => n.kind == Kind::File,
                    Some('d') => n.is_dir(),
                    Some('l') => n.kind == Kind::Link,
                    _ => true,
                };
                let names_ok = names.iter().all(|(pat, fold, neg)| pattern::matches(pat.as_bytes(), name.as_bytes(), *fold) != *neg);
                if depth >= min_depth && type_ok && names_ok {
                    let _ = writeln!(text, "{path}");
                }
                if n.is_dir() && depth < max_depth {
                    if !n.allows(uid, gid, 4) {
                        println!("find: '{path}': Permission denied");
                        status = 1;
                        continue;
                    }
                    for (c, cname) in sorted_children(fs, id).into_iter().rev() {
                        stack.push((c, join(&path, &cname), depth + 1));
                    }
                }
            }
        }
    });
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}

pub(super) fn strftime(format: &str, t: u64) -> String {
    strftime_in(format, t, &crate::tz::current())
}

fn strftime_in(format: &str, utc: u64, tz: &bramble_tz::Tz) -> String {
    let info = tz.info(utc as i64);
    let zone = info.abbr;
    let t = (utc as i64 + info.offset as i64).max(0) as u64;
    let c = clock::civil(t);
    let mut s = String::new();
    let mut it = format.chars();
    while let Some(ch) = it.next() {
        if ch != '%' {
            s.push(ch);
            continue;
        }
        let _ = match it.next() {
            Some('Y') => write!(s, "{}", c.year),
            Some('y') => write!(s, "{:02}", c.year % 100),
            Some('C') => write!(s, "{:02}", c.year / 100),
            Some('m') => write!(s, "{:02}", c.month),
            Some('d') => write!(s, "{:02}", c.day),
            Some('e') => write!(s, "{:>2}", c.day),
            Some('H') => write!(s, "{:02}", c.hour),
            Some('I') => write!(s, "{:02}", (c.hour + 11) % 12 + 1),
            Some('p') => write!(s, "{}", if c.hour < 12 { "AM" } else { "PM" }),
            Some('M') => write!(s, "{:02}", c.minute),
            Some('S') => write!(s, "{:02}", c.second),
            Some('s') => write!(s, "{utc}"),
            Some('F') => write!(s, "{}-{:02}-{:02}", c.year, c.month, c.day),
            Some('T') => write!(s, "{:02}:{:02}:{:02}", c.hour, c.minute, c.second),
            Some('R') => write!(s, "{:02}:{:02}", c.hour, c.minute),
            Some('D') => write!(s, "{:02}/{:02}/{:02}", c.month, c.day, c.year % 100),
            Some('a') => write!(s, "{}", clock::DAYS[c.weekday]),
            Some('A') => write!(s, "{}", clock::DAY_NAMES[c.weekday]),
            Some('b') | Some('h') => write!(s, "{}", clock::MONTHS[(c.month - 1) as usize]),
            Some('B') => write!(s, "{}", clock::MONTH_NAMES[(c.month - 1) as usize]),
            Some('j') => write!(s, "{:03}", clock::day_of_year(t)),
            Some('u') => write!(s, "{}", (c.weekday + 3) % 7 + 1),
            Some('w') => write!(s, "{}", (c.weekday + 4) % 7),
            Some('Z') => write!(s, "{zone}"),
            Some('z') => write!(s, "{}", crate::tz::numeric(info.offset)),
            Some('c') => write!(s, "{}", long_in(utc, tz)),
            Some('n') => writeln!(s),
            Some('t') => write!(s, "\t"),
            Some('%') => write!(s, "%"),
            Some(other) => write!(s, "%{other}"),
            None => write!(s, "%"),
        };
    }
    s
}

fn long_in(utc: u64, tz: &bramble_tz::Tz) -> String {
    let info = tz.info(utc as i64);
    let c = clock::civil((utc as i64 + info.offset as i64).max(0) as u64);
    format!("{} {} {:>2} {:02}:{:02}:{:02} {} {}", clock::DAYS[c.weekday], clock::MONTHS[(c.month - 1) as usize], c.day, c.hour, c.minute, c.second, info.abbr, c.year)
}

fn date(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut format = None;
    let mut universal = false;
    let mut set = None;
    let mut show = None;
    let mut i = 0;
    while i < a.len() {
        let w = a[i].as_str();
        i += 1;
        match w {
            "-u" | "--utc" | "--universal" => universal = true,
            "-s" | "-d" => {
                let Some(v) = a.get(i) else {
                    usage_error("date", &format!("option requires an argument -- '{}'", &w[1..]));
                    return 1;
                };
                i += 1;
                if w == "-s" {
                    set = Some(v.clone());
                } else {
                    show = Some(v.clone());
                }
            }
            _ if w.starts_with("--set=") => set = Some(w[6..].to_string()),
            _ if w.starts_with("--date=") => show = Some(w[7..].to_string()),
            _ if w.starts_with('+') => format = Some(w[1..].to_string()),
            _ => {
                println!("date: invalid date '{w}'");
                return 1;
            }
        }
    }
    let tz = match ctx.var("TZ") {
        _ if universal => bramble_tz::Tz::utc(),
        Some(v) => crate::tz::for_env(v),
        None => crate::tz::current(),
    };
    let mut t = clock::now();
    for (value, setting) in [(show, false), (set, true)] {
        let Some(value) = value else { continue };
        let Some(mut parsed) = clock::parse(&value) else {
            println!("date: invalid date '{value}'; use YYYY-MM-DD HH:MM[:SS] or @SECONDS");
            return 1;
        };
        if !value.trim().starts_with('@') {
            parsed = match tz.to_utc(parsed as i64) {
                crate::tz::Local::One(u) | crate::tz::Local::Two(u, _) => u.max(0) as u64,
                crate::tz::Local::Gap(_) => {
                    println!("date: invalid date '{value}': the clocks skip that time");
                    return 1;
                }
            };
        }
        if setting {
            if ctx.user.uid != 0 {
                println!("date: cannot set date: Operation not permitted");
                return 1;
            }
            clock::set(parsed);
        }
        t = parsed;
    }
    let text = match format {
        Some(f) => strftime_in(&f, t, &tz),
        None if universal => format!("{}", clock::Long(t)),
        None => long_in(t, &tz),
    };
    out!(ctx, out, "{text}\n");
    0
}

pub(super) fn up_text(secs: u64, pretty: bool) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    if pretty {
        let mut parts = Vec::new();
        for (n, unit) in [(days, "day"), (hours, "hour"), (minutes, "minute")] {
            if n > 0 {
                parts.push(format!("{n} {unit}{}", if n == 1 { "" } else { "s" }));
            }
        }
        if parts.is_empty() {
            parts.push("0 minutes".to_string());
        }
        return format!("up {}", parts.join(", "));
    }
    let mut s = String::new();
    if days > 0 {
        let _ = write!(s, "{days} day{}, ", if days == 1 { "" } else { "s" });
    }
    if hours > 0 {
        let _ = write!(s, "{hours:>2}:{minutes:02}");
    } else {
        let _ = write!(s, "{minutes} min");
    }
    s
}

fn uptime(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("uptime", a, "ps", "") else { return 1 };
    let secs = timer::ticks_to_us(timer::now().saturating_sub(ctx.info.boot)) / 1_000_000;
    let text = if o.has('p') {
        up_text(secs, true)
    } else if o.has('s') {
        strftime("%F %T", clock::now().saturating_sub(secs))
    } else {
        super::top::uptime_line(ctx)
    };
    out!(ctx, out, "{text}\n");
    0
}

/// The USB device list and the interrupt path's counters, re-runnable
/// after login. The boot report in `crate::usb` prints the same things
/// once at bring-up: the input devices, the device list, and each
/// controller's interrupts, events and answering cores. This is that
/// data through the command interface, because a controller whose
/// interrupt count stays at zero is one still being polled, and one
/// whose event count is zero has a message that never arrived. Wyse
/// only: the interrupt path does not exist on the Pi.
#[cfg(feature = "wyse")]
fn usb_cmd(ctx: &mut Ctx, _a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    use crate::usb;
    let (keyboards, mice) = usb::input_devices();
    let mut text = Vec::new();
    {
        let mut w = Bytes(&mut text);
        let _ = writeln!(&mut w, "input: {keyboards} keyboard(s), {mice} mouse/mice, {} pointer events", crate::input::mouse_events());
        usb::list(&mut w);
        // At most two controllers (usb::MAX_BUSES); an empty slot
        // answers None and is skipped, as the boot report does.
        for bus in 0..2 {
            if let Some((interrupts, events, skipped, cores)) = usb::interrupt_report(bus) {
                let mut mask = String::new();
                for core in 0..32 {
                    if cores >> core & 1 != 0 {
                        if !mask.is_empty() {
                            mask.push(' ');
                        }
                        mask.push_str(&format!("{core}"));
                    }
                }
                let _ = writeln!(
                    &mut w,
                    "usb{bus}: {interrupts} interrupt(s), {events} event(s) drained by them, {skipped} found the controller elsewhere, cores {}",
                    if mask.is_empty() { "-" } else { &mask }
                );
                if let Some(debug) = usb::interrupt_debug(bus) {
                    for line in debug.lines() {
                        let _ = writeln!(&mut w, "usb{bus}: {line}");
                    }
                }
            }
        }
    }
    ctx.emit(out, &text);
    0
}

fn uname(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let host = crate::syscall::hostname();
    let fields = [
        ('s', "Bramble"),
        ('n', host.as_str()),
        ('r', env!("CARGO_PKG_VERSION")),
        ('v', "#1"),
        ('m', if cfg!(feature = "wyse") { "x86_64" } else { "aarch64" }),
        ('p', if cfg!(feature = "wyse") { "x86_64" } else { "aarch64" }),
        ('i', ctx.info.board),
        ('o', "Bramble"),
    ];
    let mut want = [false; 8];
    for arg in a {
        let Some(flags) = arg.strip_prefix('-').filter(|f| !f.is_empty()) else {
            usage_error("uname", &format!("extra operand '{arg}'"));
            return 1;
        };
        for f in flags.chars() {
            match fields.iter().position(|&(c, _)| c == f) {
                Some(i) => want[i] = true,
                None if f == 'a' => want = [true, true, true, true, true, false, false, true],
                None => {
                    usage_error("uname", &format!("invalid option -- '{f}'"));
                    return 1;
                }
            }
        }
    }
    if !want.contains(&true) {
        want[0] = true;
    }
    let shown: Vec<&str> = fields.iter().zip(want).filter(|(_, w)| *w).map(|(f, _)| f.1).collect();
    out!(ctx, out, "{}\n", shown.join(" "));
    0
}

fn hostname(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    if let Some(name) = a.first().filter(|w| !w.starts_with('-')) {
        if ctx.user.uid != 0 {
            println!("hostname: you must be root to change the host name");
            return 1;
        }
        if name.is_empty() || name.len() > crate::syscall::NAME_MAX {
            println!("hostname: name too long");
            return 1;
        }
        super::admin::set_names(Some(name.as_bytes()), None);
        return 0;
    }
    out!(ctx, out, "{}\n", crate::syscall::hostname());
    0
}

fn whoami(ctx: &mut Ctx, _: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let name = ctx.user.name;
    out!(ctx, out, "{name}\n");
    0
}

/// The user a command was asked about, by name or number, or the one asking.
fn whose(cmd: &str, ctx: &Ctx, ops: &[String]) -> Option<accounts::Account> {
    let Some(w) = ops.first() else { return Some(ctx.user) };
    let found = accounts::find(w).or_else(|| accounts::by_uid(w.parse().ok()?));
    if found.is_none() {
        println!("{cmd}: {w}: no such user");
    }
    found
}

fn id(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("id", a, "ugnrG", "") else { return 1 };
    let Some(u) = whose("id", ctx, &o.ops) else { return 1 };
    let text = match (o.has('u'), o.has('g') || o.has('G'), o.has('n')) {
        (true, _, true) => u.name.to_string(),
        (true, _, false) => u.uid.to_string(),
        (false, true, true) => group_name(u.gid),
        (false, true, false) => u.gid.to_string(),
        _ => {
            let g = group_name(u.gid);
            format!("uid={}({}) gid={}({g}) groups={}({g})", u.uid, u.name, u.gid, u.gid)
        }
    };
    out!(ctx, out, "{text}\n");
    0
}

fn groups(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(u) = whose("groups", ctx, a) else { return 1 };
    let g = group_name(u.gid);
    let extra = if u.uid != 0 && accounts::listed_sudoer(u.name) { " admin" } else { "" };
    out!(ctx, out, "{g}{extra}\n");
    0
}

pub(super) fn memory(ctx: &Ctx) -> (u64, u64, u64, u64) {
    let total = ctx.info.ram_bytes;
    let (heap_used, heap_size) = heap::usage();
    let files = vfs::with(|fs| fs.usage().0).unwrap_or(0) as u64 + crate::task::cache_bytes();
    let used = (total.saturating_sub(heap_size as u64) + heap_used as u64).saturating_sub(files).min(total);
    let free = total.saturating_sub(used + files);
    (total, used, free, files)
}

fn free(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("free", a, "bkmgh", "") else { return 1 };
    let (total, used, free, files) = memory(ctx);
    let cache = crate::task::cache_bytes().min(files);
    let unit = o.last_of("bkmgh").unwrap_or('k');
    let show = |v: u64| match unit {
        'b' => v.to_string(),
        'm' => (v >> 20).to_string(),
        'g' => (v >> 30).to_string(),
        'h' if v < 1024 => format!("{v}B"),
        'h' => human(v),
        _ => (v >> 10).to_string(),
    };
    let mut text = String::new();
    let _ = writeln!(text, "{:<7}{:>12}{:>12}{:>12}{:>12}{:>12}{:>12}", "", "total", "used", "free", "shared", "buff/cache", "available");
    let _ = writeln!(
        text,
        "{:<7}{:>12}{:>12}{:>12}{:>12}{:>12}{:>12}",
        "Mem:",
        show(total),
        show(used),
        show(free),
        show(files - cache),
        show(files),
        show(free + cache)
    );
    let (swap_total, swap_free) = crate::swap::totals();
    let _ = writeln!(text, "{:<7}{:>12}{:>12}{:>12}", "Swap:", show(swap_total), show(swap_total - swap_free), show(swap_free));
    ctx.emit(out, text.as_bytes());
    0
}

fn history(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    if a.first().is_some_and(|w| w == "-c") {
        ctx.history.clear();
        return 0;
    }
    let count = match a.first().map(|w| w.parse::<usize>()) {
        None => ctx.history.len(),
        Some(Ok(n)) => n,
        Some(Err(_)) => {
            println!("history: {}: numeric argument required", a[0]);
            return 1;
        }
    };
    let skip = ctx.history.len().saturating_sub(count);
    let mut text = String::new();
    for (i, line) in ctx.history.iter().enumerate().skip(skip) {
        let _ = writeln!(text, "{:>5}  {line}", i + 1);
    }
    ctx.emit(out, text.as_bytes());
    0
}

fn clear(ctx: &mut Ctx, _: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    match out {
        Out::Console => console::clear(),
        Out::Buffer(_) => {
            ctx.emit(out, b"\x1b[H\x1b[2J");
        }
    }
    0
}

fn help(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    if let Some(name) = a.first() {
        let Some(&(n, usage, what, _)) = COMMANDS.iter().find(|c| c.0 == name.as_str()) else {
            println!("help: no help for '{name}'");
            return 1;
        };
        out!(ctx, out, "Usage: {n} {usage}\n{what}\n");
        return 0;
    }
    let names: Vec<String> = names().map(str::to_string).collect();
    let width = console::screen_size().map_or(80, |(c, _)| c);
    let mut text = String::from("Commands (help NAME shows how to use one):\n");
    text.push_str(&columns(&names, width));
    text.push_str("Pipes |, redirection > >> <, ; && ||, $VAR, quotes, * ? [] and ~ work.\n");
    // Where the files live, in this machine's words. Whole sentences per board,
    // so the Pi's bytes stay the bytes the Pi prints today.
    text.push_str(if crate::vfs::with(|v| v.persistent()).unwrap_or(false) {
        if cfg!(feature = "wyse") {
            "Every folder except /tmp, /dev and the system folders is kept on the disk, in bramble/system.bfs.\n"
        } else {
            "Every folder except /tmp, /dev and the system folders is kept on the SD card, in bramble/system.bfs.\n"
        }
    } else if cfg!(feature = "wyse") {
        "There is no disk store, so folders live in memory until the next restart.\n"
    } else {
        "There is no SD card store, so folders live in memory until the next restart.\n"
    });
    ctx.emit(out, text.as_bytes());
    0
}

fn exit(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    ctx.logout = true;
    match a.first() {
        None => ctx.status,
        Some(n) => match n.parse::<i64>() {
            Ok(v) => (v & 0xff) as i32,
            Err(_) => {
                println!("exit: {n}: numeric argument required");
                2
            }
        },
    }
}

fn needs_root(ctx: &Ctx, cmd: &str) -> bool {
    if ctx.user.uid != 0 {
        println!("{cmd}: must be root");
        return false;
    }
    true
}

fn reboot(ctx: &mut Ctx, _: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    if !needs_root(ctx, "reboot") {
        return 1;
    }
    println!("Restarting.");
    ctx.action = Some(Action::Reboot);
    0
}

fn poweroff(ctx: &mut Ctx, _: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    if !needs_root(ctx, "poweroff") {
        return 1;
    }
    println!("Shutting down.");
    ctx.action = Some(Action::PowerOff);
    0
}

fn lsusb(ctx: &mut Ctx, _: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    // Every board has a controller by now: the Pi's DWC2 or xHCI, the Wyse's
    // xHCI attached in `xhci_pci::attach_all`, so one body answers both.
    let mut text = String::new();
    usb::list(&mut text);
    ctx.emit(out, text.as_bytes());
    0
}

// The body of a command whose subsystem has not landed on this machine yet:
// it says which piece is missing and does nothing else. These wrappers exist
// only in the wyse build, because that build leaves the module the command
// lives in out (src/shell/mod.rs: no Wi-Fi chip, no Bluetooth controller) and
// the command line stays the same on both boards. The reasons come from
// `unavail`, which is also what the settings panes are answered from.
#[cfg(feature = "wyse")]
fn unavail_cmd(ctx: &mut Ctx, name: &str, why: &str, out: &mut Out) -> i32 {
    ctx.emit(out, format!("{name}: {why}\n").as_bytes());
    1
}

/// `install`: the whole thing is in the kernel, so this is the argument line
/// handed over and the answer printed. The rules are the engine's, not here.
#[cfg(feature = "wyse")]
fn install(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let (text, code) = crate::install::command(a, ctx.user.is_admin());
    ctx.emit(out, text.as_bytes());
    code
}

#[cfg(feature = "wyse")]
fn bluetooth(_ctx: &mut Ctx, _a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    unavail_cmd(_ctx, "bluetooth", super::unavail::NO_BLUETOOTH, out)
}

#[cfg(feature = "wyse")]
fn wifi(_ctx: &mut Ctx, _a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    unavail_cmd(_ctx, "wifi", super::unavail::NO_WIFI, out)
}

/// `ctl` on the Wyse: the request line goes to the same engine the settings
/// panes drive (see `super::ctl::command`). The one thing the pane path has
/// and the shell does not is the descriptor table, so the wallpaper picture
/// check is made here, from the node: the same rule `cat` uses to decide it
/// may read the file, without reading it.
#[cfg(feature = "wyse")]
fn ctl(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let (uid, gid) = ctx.ids();
    let cwd = ctx.cwd.clone();
    let may_read = |path: &str| {
        vfs::with(|fs| {
            locate(fs, &cwd, path).ok().and_then(|id| fs.node(id)).is_some_and(|n| !n.is_dir() && n.allows(uid, gid, 4))
        })
        .unwrap_or(false)
    };
    let (text, code) = super::ctl::command(a, ctx.user, ctx.info, &may_read);
    ctx.emit(out, text.as_bytes());
    ctx.end(code)
}

fn desktop(ctx: &mut Ctx, args: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    // The Wyse boots to the text console and hands the screen to the
    // window server on request; its window server feeds the same stats
    // the Pi's does (H_FRAME, the presents and pictures rings, the poll
    // laps), so stats answers from the same report on both boards.
    // After `desktop present` the keyboard belongs to the desktop, but
    // the serial line keeps feeding this console session, and the report
    // still prints on it (the screen sink is detached, the 16550 is not).
    // The scrutinee's temporary lives for the whole match (the no_std rule
    // that made the two-branch version work); a `let` would drop it early.
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        #[cfg(feature = "wyse")]
        ["present"] => {
            if crate::winserver::present() {
                0
            } else {
                ctx.emit(out, b"desktop: the desktop could not take the screen\n");
                1
            }
        }
        ["stats"] => {
            let text = crate::winserver::stats::report(ctx.info.ram_bytes);
            ctx.emit(out, text.as_bytes());
            0
        }
        ["stats", "reset"] => {
            crate::winserver::stats::reset();
            ctx.emit(out, b"desktop: stats reset\n");
            0
        }
        _ => {
            #[cfg(not(feature = "wyse"))]
            ctx.emit(out, b"usage: desktop stats [reset]\n");
            #[cfg(feature = "wyse")]
            ctx.emit(out, b"usage: desktop present | stats [reset]\n");
            2
        }
    }
}

fn gpu(ctx: &mut Ctx, args: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    // No display engine on this machine yet.
    #[cfg(feature = "wyse")]
    {
        let _ = args;
        unavail_cmd(ctx, "gpu", super::unavail::NO_GPU3D, out)
    }
    #[cfg(not(feature = "wyse"))]
    {
    let mut text = String::new();
    let ok = match args.first().map(String::as_str) {
        None | Some("status") => crate::gpu::status(&mut text),
        Some(cmd @ ("test" | "on" | "off")) => {
            if ctx.user.uid != 0 {
                ctx.emit(out, b"gpu: only root can change the display\n");
                return 1;
            }
            match cmd {
                "on" => match crate::gpu::start() {
                    Ok(()) => {
                        text.push_str("gpu: the desktop is composited by the display engine\n");
                        true
                    }
                    Err(why) => {
                        text.push_str(&format!("gpu: {why}\n"));
                        false
                    }
                },
                "off" => {
                    crate::gpu::fail("switched off with gpu off");
                    text.push_str("gpu: the desktop is composited on the CPU\n");
                    true
                }
                _ => {
                    let seconds = args.get(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(5).clamp(1, 60);
                    crate::gpu::test(&mut text, seconds)
                }
            }
        }
        Some(_) => {
            ctx.emit(out, b"usage: gpu [on | off | test [SECONDS]]\n");
            return 2;
        }
    };
    ctx.emit(out, text.as_bytes());
    if ok { 0 } else { 1 }
    }
}

fn tty(ctx: &mut Ctx, _: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    ctx.emit(out, b"/dev/tty1\n");
    0
}

pub fn complete_path(cwd: &str, home: &str, word: &str) -> Vec<String> {
    let (dir_part, prefix) = match word.rfind('/') {
        Some(i) => (&word[..=i], &word[i + 1..]),
        None => ("", word),
    };
    let lookup_dir = match dir_part.strip_prefix("~/") {
        Some(rest) => format!("{home}/{rest}"),
        None if dir_part.is_empty() => ".".to_string(),
        None => dir_part.to_string(),
    };
    vfs::with(|fs| {
        let Ok(dir) = locate(fs, cwd, &lookup_dir) else { return Vec::new() };
        let mut found: Vec<String> = sorted_children(fs, dir)
            .into_iter()
            .filter(|(_, n)| n.starts_with(prefix) && (prefix.starts_with('.') || !n.starts_with('.')))
            .map(|(c, n)| {
                let tail = if fs.node(c).is_some_and(|n| n.is_dir()) { "/" } else { " " };
                format!("{dir_part}{n}{tail}")
            })
            .collect();
        found.truncate(500);
        found
    })
    .unwrap_or_default()
}

fn dmesg(ctx: &mut Ctx, args: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let log = console::kernel_text();
    match args.first().map(String::as_str) {
        None => {
            ctx.emit(out, &log);
            0
        }
        // Beside boot.log, in the system folder of the disk this machine
        // started from, so another computer can read it off the stick.
        Some("save") => match vfs::with(|v| v.save("kernel.log", &log)).unwrap_or(Err(Error::NotFound)) {
            Ok(()) => {
                #[cfg(feature = "wyse")]
                let label = vfs::boot_label();
                #[cfg(not(feature = "wyse"))]
                let label = String::new();
                let disk = if label.is_empty() { "the disk Bramble started from" } else { label.as_str() };
                ctx.emit(out, format!("dmesg: saved as {}/kernel.log on {disk}\n", vfs::SYSTEM_DIR).as_bytes());
                0
            }
            Err(e) => {
                ctx.emit(out, format!("dmesg: kernel.log was not saved: {}\n", e.text()).as_bytes());
                1
            }
        },
        Some(other) => {
            ctx.emit(out, format!("dmesg: unknown option {other}; usage: dmesg [save]\n").as_bytes());
            2
        }
    }
}
