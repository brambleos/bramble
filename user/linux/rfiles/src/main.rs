use std::fs::{self, OpenOptions};
use std::io::Write;

fn main() {
    let dir = "rfiles-dir";
    let file = "rfiles-dir/data.txt";
    let renamed = "rfiles-dir/renamed.txt";
    let _ = fs::remove_dir_all(dir);
    if let Err(e) = fs::create_dir(dir) {
        println!("rfiles: create_dir failed: {e}");
        std::process::exit(1);
    }
    println!("created the folder");
    if let Err(e) = fs::write(file, "first line\n") {
        println!("rfiles: write failed: {e}");
        std::process::exit(1);
    }
    println!("wrote the file");
    match OpenOptions::new().append(true).open(file) {
        Ok(mut handle) => {
            if let Err(e) = handle.write_all(b"second line\n") {
                println!("rfiles: append failed: {e}");
                std::process::exit(1);
            }
            println!("appended to the file");
        }
        Err(e) => {
            println!("rfiles: open for append failed: {e}");
            std::process::exit(1);
        }
    }
    match fs::read_to_string(file) {
        Ok(text) => println!("read back {} bytes: {:?}", text.len(), text),
        Err(e) => {
            println!("rfiles: read_to_string failed: {e}");
            std::process::exit(1);
        }
    }
    match fs::read_dir(dir) {
        Ok(entries) => {
            let mut names: Vec<String> = Vec::new();
            for e in entries {
                match e {
                    Ok(e) => names.push(e.file_name().to_string_lossy().into_owned()),
                    Err(e) => println!("entry error {e}"),
                }
            }
            names.sort();
            println!("listed {} entries: {:?}", names.len(), names);
        }
        Err(e) => {
            println!("rfiles: read_dir failed: {e}");
            std::process::exit(1);
        }
    }
    if let Err(e) = fs::rename(file, renamed) {
        println!("rfiles: rename failed: {e}");
        std::process::exit(1);
    }
    println!("renamed the file");
    match fs::metadata(renamed) {
        Ok(meta) => println!("metadata length {}", meta.len()),
        Err(e) => {
            println!("rfiles: metadata failed: {e}");
            std::process::exit(1);
        }
    }
    if let Err(e) = fs::remove_file(renamed) {
        println!("rfiles: remove_file failed: {e}");
        std::process::exit(1);
    }
    if let Err(e) = fs::remove_dir(dir) {
        println!("rfiles: remove_dir failed: {e}");
        std::process::exit(1);
    }
    println!("removed everything");
    match fs::File::open("rfiles-missing.txt") {
        Ok(_) => {
            println!("rfiles: opening a missing file succeeded");
            std::process::exit(1);
        }
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound {
                println!("missing file gives NotFound");
            } else {
                println!("rfiles: missing file gave {:?}: {e}", e.kind());
                std::process::exit(1);
            }
        }
    }
    std::process::exit(7);
}
