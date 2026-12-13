use alloc::vec::Vec;

use super::super::seccomp::{self, Seccomp, Verdict, SIGSYS};
use super::{bit, Proc, SIGSEGV, SIG_DFL, SIG_IGN};

impl Proc {
    fn seccomp_id(&self) -> u32 {
        if !self.forked && self.tid == 1 { self.pid } else { self.tid }
    }

    pub(super) fn seccomp_entry(&mut self) -> Option<Option<i64>> {
        if !self.state.seccomp.on() {
            return None;
        }
        let id = self.seccomp_id();
        match seccomp::enter(&mut self.state.seccomp, &mut self.task, &self.name, id, false) {
            Verdict::Run => None,
            Verdict::Value(v) => Some(Some(v)),
            Verdict::Trap(info) => {
                let handler = u64::from_le_bytes(self.action(SIGSYS)[..8].try_into().unwrap());
                if handler == SIG_DFL || handler == SIG_IGN || u64::from_le_bytes(self.state.sigmask) & bit(SIGSYS) != 0 {
                    self.seccomp_kill(SIGSYS, false);
                    return Some(None);
                }
                let saved = self.suspend.take().unwrap_or(self.state.sigmask);
                if super::super::group::push_frame(&mut self.task, &mut self.state, SIGSYS, &info, saved).is_none() {
                    self.end_slot(SIGSEGV as i32, 128 + SIGSEGV as i32);
                }
                Some(None)
            }
            Verdict::Kill(sig, thread) => {
                self.seccomp_kill(sig, thread);
                Some(None)
            }
        }
    }

    fn seccomp_kill(&mut self, sig: u32, thread: bool) {
        if thread && !self.forked && self.others.iter().any(|t| !t.gone && !t.forked) {
            self.end_thread(128 + sig as i32);
        } else {
            self.end_slot(sig as i32, 128 + sig as i32);
        }
    }

    pub(super) fn seccomp_call(&mut self, args: [u64; 3]) -> i64 {
        let id = self.seccomp_id();
        let mut others: Vec<(u32, &mut Seccomp)> = if self.forked { Vec::new() } else { self.others.iter_mut().filter(|t| !t.gone && !t.forked).map(|t| (t.tid, &mut t.seccomp)).collect() };
        seccomp::call(&mut self.task, (id, &mut self.state.seccomp), &self.state.admin, &self.table, args, &mut others)
    }

    pub(super) fn seccomp_prctl(&mut self, args: [u64; 5]) -> i64 {
        let id = self.seccomp_id();
        seccomp::prctl(&self.task, (id, &mut self.state.seccomp), &self.state.admin, &self.table, args)
    }
}
