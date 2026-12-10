use super::{bit, word, Ctx, Done, Group, Out, SIGKILL, SIGSTOP};
use crate::syscall::{Call, EFAULT, EINVAL};

impl Group {
    pub(super) fn call_masked(&mut self, ctx: &mut Ctx, out: &mut Out, i: usize, call: Call) -> Done {
        let x = self.members[i].task.as_mut().unwrap().regs().x;
        let (set, size) = match call {
            Call::Ppoll => (x[3], x[4]),
            Call::EpollPwait | Call::EpollPwait2 => (x[4], x[5]),
            Call::Pselect6 if x[5] != 0 => {
                let Some(raw) = self.members[i].task.as_ref().unwrap().read(x[5], 16) else { return Done::Value(EFAULT) };
                (word(&raw, 0), word(&raw, 8))
            }
            _ => (0, 0),
        };
        if set == 0 {
            return self.call(ctx, out, i, call);
        }
        if size != 8 {
            return Done::Value(EINVAL);
        }
        let m = &mut self.members[i];
        let Some(raw) = m.task.as_ref().unwrap().read(set, 8) else { return Done::Value(EFAULT) };
        let mask = u64::from_le_bytes(raw[..8].try_into().unwrap()) & !(bit(SIGKILL) | bit(SIGSTOP));
        if m.suspend.is_none() {
            m.suspend = Some(m.state.sigmask);
        }
        m.state.sigmask = mask.to_le_bytes();
        let pid = m.pid;
        let shared = m.table.clone().unwrap();
        let group = core::mem::replace(&mut shared.borrow_mut().group, true);
        let done = self.call(ctx, out, i, call);
        shared.borrow_mut().group = group;
        if !matches!(done, Done::Block)
            && let Some(k) = self.find(pid)
            && let Some(old) = self.members[k].suspend.take()
        {
            self.members[k].state.sigmask = old;
        }
        done
    }
}
