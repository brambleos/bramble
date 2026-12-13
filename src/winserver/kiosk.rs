use super::{NAME_MAX, PASSWORD_MAX, State, login, put, read_text};
use crate::syscall::{EBUSY, EFAULT, EINVAL, EPERM};
use crate::task::Task;
use crate::{accounts, gpu, kiosk, println};

pub const L_KIOSK: u64 = 5;
pub const L_AUTO: u64 = 6;
pub const L_ESCAPE: u64 = 7;

pub(super) fn op(st: &mut State, task: &mut Task, a: [u64; 6]) -> i64 {
    match a[0] {
        L_KIOSK => put(task, a[1], a[2], &kiosk::boot_text()),
        L_AUTO => auto(st),
        L_ESCAPE => escape(st, task, a),
        _ => EINVAL,
    }
}

fn auto(st: &mut State) -> i64 {
    if st.relay.user.is_some() {
        return EBUSY;
    }
    let Some(user) = kiosk::kiosk_user() else { return EPERM };
    st.relay.user = Some(user);
    login::begin(user);
    if let (Some(info), Some(fb)) = (st.relay.info, gpu::framebuffer()) {
        let sys = super::sysinfo::SysInfo { board: info.board, ram: info.ram_bytes, boot: info.boot, width: fb.width, height: fb.height };
        super::sysinfo::set_context(&sys, user.name);
    }
    println!("kiosk: {} logged in automatically", user.name);
    user.uid as i64
}

fn escape(st: &mut State, task: &mut Task, a: [u64; 6]) -> i64 {
    if !kiosk::active() {
        return EINVAL;
    }
    let Some(name) = read_text(task, a[1], a[2], NAME_MAX) else { return EFAULT };
    if a[4] > PASSWORD_MAX {
        return EINVAL;
    }
    let Some(mut password) = task.read(a[3], a[4]) else { return EFAULT };
    let result = st.login.check(&name, &password);
    password.iter_mut().for_each(|b| *b = 0);
    match result {
        Ok(user) if accounts::may_sudo(&user) => {
            kiosk::escape(user.name);
            0
        }
        Ok(user) => {
            println!("kiosk: {} may not leave kiosk mode; only an administrator may", user.name);
            EPERM
        }
        Err(e) => {
            println!("kiosk: the password to leave kiosk mode was refused");
            e
        }
    }
}
