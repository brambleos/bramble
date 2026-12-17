use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{Ctx, INDEX_MAX, Index, Package, net, parse_index, read, remove, write};
use crate::{ed25519, println};

const FILE: &str = "pool/index-large";
// The line that starts the second list: like the list it carries, it is signed
// and serialled, and it names the machine it belongs to, so a list signed for
// the other machine can never pass for it.
const FORMAT: &str = if cfg!(target_arch = "x86_64") { "bramble-repo-large-x86_64 1" } else { "bramble-repo-large 1" };
const KEPT: &str = ".index-large";
const SIG_MAX: usize = 1024;

fn parse(text: &str, serial: u64) -> Result<Vec<Package>, String> {
    let (head, rest) = text.split_once('\n').unwrap_or((text, ""));
    if head.trim_end_matches('\r') != FORMAT {
        return Err(String::from("it is not in a format this Bramble understands"));
    }
    let list = parse_index(&format!("{}\n{rest}", super::FORMAT))?;
    if list.serial != serial {
        return Err(format!("its serial {} is not the index's {serial}", list.serial));
    }
    Ok(list.packages)
}

fn join(index: &mut Index, large: Vec<Package>) -> Result<(), String> {
    if let Some(p) = large.iter().find(|p| index.packages.iter().any(|q| q.name == p.name)) {
        return Err(format!("{} is listed twice", p.name));
    }
    index.packages.extend(large);
    Ok(())
}

pub(super) fn with_kept(mut index: Index) -> Index {
    if let Some(large) = read(KEPT).and_then(|d| parse(&String::from_utf8_lossy(&d), index.serial).ok()) {
        let _ = join(&mut index, large);
    }
    index
}

pub(super) fn update(ctx: &mut Ctx, root: &str, key: &[u8; 32], index: &mut Index) -> Result<(), String> {
    let url = format!("{root}{FILE}");
    let text = match net::fetch(ctx, &url, INDEX_MAX) {
        Ok(text) => text,
        Err(e) if e == "interrupted" => return Err(e),
        Err(e) => {
            let _ = remove(KEPT);
            if !e.contains(" answered 404 ") {
                println!("pkg: packages over 64 MiB are not listed this time: {e}");
            }
            return Ok(());
        }
    };
    let sig = match net::fetch(ctx, &format!("{url}.sig"), SIG_MAX) {
        Err(e) if e == "interrupted" => return Err(e),
        got => got.ok().and_then(|s| core::str::from_utf8(&s).ok().and_then(ed25519::from_hex::<64>)),
    };
    let checked = if sig.is_some_and(|s| ed25519::verify(key, &text, &s)) {
        core::str::from_utf8(&text).map_err(|_| String::from("it is not text")).and_then(|t| parse(t, index.serial)).and_then(|large| join(index, large))
    } else {
        Err(String::from("its signature does not match the repository key"))
    };
    match checked {
        Ok(()) => {
            if let Err(e) = write(KEPT, &text, false) {
                println!("pkg: cannot save the list of large packages: {}", e.text());
            }
        }
        Err(why) => {
            let _ = remove(KEPT);
            println!("pkg: the list of large packages in {url} was ignored: {why}");
        }
    }
    Ok(())
}
