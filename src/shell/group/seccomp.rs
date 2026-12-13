use alloc::vec::Vec;

use super::super::seccomp::{self, Verdict, SIGSYS};
use super::{bit, push_frame, word, Done, Group, Member, SIGINFO, SIGSEGV, SIG_DFL, SIG_IGN};

impl Group {
    pub(super) fn seccomp_entry(&mut self, i: usize, retry: bool) -> Option<Done> {
        let m = &mut self.members[i];
        if !m.state.seccomp.on() {
            return None;
        }
        let task = m.task.as_mut()?;
        match seccomp::enter(&mut m.state.seccomp, task, &m.name, m.pid, retry) {
            Verdict::Run => None,
            Verdict::Value(v) => Some(Done::Value(v)),
            Verdict::Trap(info) => Some(self.seccomp_trap(i, &info)),
            Verdict::Kill(sig, thread) => {
                self.seccomp_kill(i, sig, thread);
                Some(Done::Keep)
            }
        }
    }

    fn seccomp_trap(&mut self, i: usize, info: &[u8; SIGINFO]) -> Done {
        let m = &mut self.members[i];
        let handler = word(&m.action(SIGSYS), 0);
        if handler == SIG_DFL || handler == SIG_IGN || m.blocked() & bit(SIGSYS) != 0 {
            let pid = m.pid;
            self.terminate(pid, SIGSYS as i32);
            return Done::Keep;
        }
        let saved = m.suspend.take().unwrap_or(m.state.sigmask);
        match push_frame(m.task.as_mut().unwrap(), &mut m.state, SIGSYS, info, saved) {
            None => {
                let pid = m.pid;
                self.terminate(pid, SIGSEGV as i32);
            }
            Some(true) => self.share_state(i),
            Some(false) => {}
        }
        Done::Keep
    }

    fn seccomp_kill(&mut self, i: usize, sig: u32, thread: bool) {
        let (pid, tgid) = (self.members[i].pid, self.members[i].tgid);
        if thread && self.members.iter().any(|o| o.tgid == tgid && o.pid != pid && o.running()) {
            self.exit_thread(i, 0);
        } else {
            self.terminate(pid, sig as i32);
        }
    }

    pub(super) fn seccomp_call(&mut self, i: usize, args: [u64; 3]) -> i64 {
        let (pid, tgid) = (self.members[i].pid, self.members[i].tgid);
        let mut me: Option<&mut Member> = None;
        let mut others = Vec::new();
        for m in self.members.iter_mut() {
            if m.pid == pid {
                me = Some(m);
            } else if m.tgid == tgid && m.alive() && m.task.is_some() {
                others.push((m.pid, &mut m.state.seccomp));
            }
        }
        let Some(Member { task: Some(task), table: Some(table), state, .. }) = me else { return crate::syscall::ESRCH };
        let table = table.borrow();
        seccomp::call(task, (pid, &mut state.seccomp), &state.admin, &table, args, &mut others)
    }
}
