//! Whether each client window can be seen at all, and what its app was last told.
//!
//! EV_FOCUS answers a different question — which window is in front — and an app
//! that stops drawing on the answer to that one stops drawing when it is behind
//! another window, which is on the screen and worth drawing. This answers the other
//! question: minimised, hidden behind Hide, tucked into a closed tab, or concealed by
//! the kiosk, a window is worth nothing, and the app drawing into it is spending CPU
//! on pixels nobody will see.
//!
//! Nothing here reaches the kernel or the window server, so the whole of the "once
//! per change and never twice the same" rule can be run on the host — see
//! `shown_sends_once_per_change` and its neighbours in `tools/winserver-host/src/tests.rs`.

use alloc::vec::Vec;

/// One client window as the desktop sees it: its id, the process that owns it, and
/// whether it can be seen right now.
pub type Row = (u32, u32, bool);

/// Collect into `out` what the apps have not been told yet, as `(window, process, 1
/// or 0)`, and make `sent` say what this leaves sent.
///
/// A window whose answer is the one it already had sends nothing, however many
/// passes go by; a window seen for the first time is answered even when every other
/// window agrees, because its app has never been told; and a window that has gone is
/// dropped from `sent`, so an id that comes back is a new window and is answered
/// again. `rows` is every client window, in the order the desktop keeps them.
pub fn changes(rows: &[Row], sent: &mut Vec<(u32, bool)>, out: &mut Vec<(u32, u32, u32)>) {
    out.clear();
    for (id, pid, on) in rows.iter().copied() {
        match sent.iter().position(|(w, _)| *w == id) {
            Some(i) if sent[i].1 == on => {}
            Some(i) => {
                out.push((id, pid, on as u32));
                sent[i].1 = on;
            }
            None => {
                out.push((id, pid, on as u32));
                sent.push((id, on));
            }
        }
    }
    sent.retain(|(id, _)| rows.iter().any(|(w, _, _)| *w == *id));
}
