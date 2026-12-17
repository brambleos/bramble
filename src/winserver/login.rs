use alloc::format;
use alloc::string::String;

use super::check::Throttle;
use crate::accounts::{self, Account};
use crate::shell::{self, Seat};
use crate::syscall::{EACCES, EAGAIN};
use crate::{timer, vfs};

#[derive(Default)]
pub struct Login {
    throttle: Throttle,
}

pub fn list() -> String {
    let mut out = format!("{}\n", accounts::generation());
    accounts::each(|a| out.push_str(&format!("{}\t{}\t{}\t{}\t{}\n", a.name, a.uid, a.gid, a.home, u8::from(a.is_admin()))));
    out
}

fn now_us() -> u64 {
    timer::ticks_to_us(timer::now())
}

impl Login {
    pub fn check(&mut self, name: &str, password: &[u8]) -> Result<Account, i64> {
        let wait = self.throttle.wait(now_us());
        if wait > 0 || !accounts::settled() {
            return Err(EAGAIN);
        }
        match accounts::login(name, password) {
            Some(a) => {
                self.throttle.passed();
                Ok(a)
            }
            None => {
                self.throttle.failed(now_us());
                Err(EACCES)
            }
        }
    }

    pub fn wait_us(&self) -> u64 {
        self.throttle.wait(now_us())
    }
}

pub fn begin(user: Account) {
    shell::login(user.uid, Seat::Desktop);
    let desktop = format!("{}/Desktop", user.home.trim_end_matches('/'));
    vfs::with(|fs| {
        if fs.resolve(vfs::ROOT, &desktop).is_err() {
            let _ = fs.mkdir_all(&desktop, user.uid, user.gid);
        }
    });
}

pub fn end(user: Account) {
    shell::logout(user.uid, Seat::Desktop);
}
