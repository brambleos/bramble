// The one resolution both execve engines use. The terminal engine (group.rs) has always
// done it: join the working directory into a relative path, confine a jailed table,
// consult the shell's table for a /bin or /usr/bin name, walk the `#!` line, and check
// the table's access at every step. The windowed engine (proc.rs) did none of that - a
// program that forked from an app opened by the desktop was refused or silently lost -
// so both now call this. What it hands back is the program that gets loaded (the
// interpreter, if there was a `#!` line), the file it read, and the argv the walk
// left; what it does not decide stays with the engine: the built-in shell's special
// case, through the hook, the permission the loaded program gets, and whether a
// program that asks for a window is refused or run through the shell.

use alloc::string::String;
use alloc::vec::Vec;

use super::commands::{self, Ctx};
use super::files::{self, Table};
use crate::app::Program;
use crate::vfs;

/// The program the walk ended at.
pub(super) struct Resolved {
    /// The full path of the program that gets loaded: the interpreter, if there was a `#!` line.
    pub program: String,
    /// The program with its symlinks followed, the path both engines have always checked.
    pub real: String,
    /// The last path the walk took, for the loader's `path` slot: the script itself, or the
    /// interpreter it named, and not the name the caller gave.
    pub path: String,
    pub file: Program,
    /// The argv the walk left: the interpreter, the arguments its `#!` line named, the path
    /// that was asked for, and the arguments the caller gave it.
    pub argv: Vec<String>,
}

/// Why the walk stopped without a program. The engine says it in its own voice; this only
/// carries what it needs for that.
pub(super) enum Rejection {
    /// The table's `may` refused a path. `from` names the path it resolved from, if it was
    /// the resolved one that the table would not see.
    NoAccess { path: String, from: Option<String> },
    /// The table's `may_exec` refused the path; the errno to answer with.
    NoExec(i64),
    /// The file would not be read; the errno to answer with, and how to say it. The terminal
    /// logs every one of these but the not-found, which it stays quiet about.
    Unreadable { errno: i64, path: String, detail: Option<String> },
    /// The package check refused the program the walk ended at.
    Pkg { real: String, why: String },
    /// The `#!` line named no interpreter, or the walk came back to where it started.
    NoInterpreter,
}

pub(super) enum Outcome {
    /// A program to load.
    Resolved(Resolved),
    /// A hop the caller's hook took over: the built-in shell, with its `once` line.
    Shell { once: Option<String> },
    Rejected(Rejection),
}

/// Turn the path a program asked for into the program that gets loaded. `ctx` carries the
/// working directory and the ids the read is done with; `table` the jail root and the
/// access checks; `shell` is called at every hop, after the path has been put the way the
/// caller's table sees it, and is the built-in shell's special case where it has one -
/// the windowed engine hands back a hook that never fires.
pub(super) fn resolve(
    ctx: &Ctx,
    table: &Table,
    path: &str,
    argv: &[String],
    shell: &dyn Fn(&str, &[String]) -> Option<Option<String>>,
) -> Outcome {
    let jailed = table.root != "/";
    let mut path = String::from(path);
    let mut argv = argv.to_vec();
    let mut hops = 0;
    loop {
        // The path the caller's table sees: a jailed table confines it to its root, a
        // relative one joins the working directory, and a /bin or /usr/bin name is
        // looked up the way the shell looks it up - `sh` and `zsh` are zsh from /usr/bin
        // when it is there and the built-in shell when it is not.
        let mut full = if jailed {
            files::real_path(table, &path)
        } else if path.starts_with('/') {
            path.clone()
        } else {
            commands::join(&table.cwd, &path)
        };
        if !jailed && (path.starts_with("/bin/") || path.starts_with("/usr/bin/")) {
            let base = path.rsplit('/').next().unwrap_or("");
            if base == "sh" || base == "zsh" {
                full = String::from(if super::app::zsh() { super::app::ZSH } else { "/bin/sh" });
            } else if let Some(found) = super::app::find(base) {
                full = found;
            }
        }
        if let Some(once) = shell(&full, &argv) {
            return Outcome::Shell { once };
        }
        if !table.may(&full, false) {
            return Outcome::Rejected(Rejection::NoAccess { path: full, from: None });
        }
        if let Err(e) = table.may_exec(if jailed { &path } else { &full }) {
            return Outcome::Rejected(Rejection::NoExec(files::code(e)));
        }
        let file = match commands::read_program(ctx, &full) {
            Ok(f) => f,
            Err(e) => {
                let detail = if matches!(e, vfs::Error::NotFound) {
                    None
                } else {
                    Some(alloc::format!("{e:?}"))
                };
                return Outcome::Rejected(Rejection::Unreadable { errno: files::code(e), path: full, detail });
            }
        };
        let real = vfs::with(|fs| fs.resolve(vfs::ROOT, &full).ok().map(|id| fs.path(id)))
            .flatten()
            .unwrap_or_else(|| full.clone());
        if !table.may(&real, false) {
            return Outcome::Rejected(Rejection::NoAccess { path: real, from: Some(full) });
        }
        // The `#!` line. Up to four walks, the way the terminal has done it; more than that
        // is a loop, and a loop is not a program.
        let Some((interp, next)) = super::shebang::split(file.head(), &path, &argv) else {
            if file.head().starts_with(b"#!") {
                // The line is there and names nothing.
                return Outcome::Rejected(Rejection::NoInterpreter);
            }
            if let Err(why) = super::pkg::check(&real, &file) {
                return Outcome::Rejected(Rejection::Pkg { real, why });
            }
            return Outcome::Resolved(Resolved { program: full, real, path, file, argv });
        };
        if hops == 4 {
            return Outcome::Rejected(Rejection::NoInterpreter);
        }
        path = interp;
        argv = next;
        hops += 1;
    }
}
