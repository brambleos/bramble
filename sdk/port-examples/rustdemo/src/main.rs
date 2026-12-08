use std::process::Command;

fn main() {
    let out = Command::new("/Applications/portdemo.app").arg("10").output().expect("rustdemo: cannot start portdemo");
    let text = String::from_utf8_lossy(&out.stdout);
    println!("rustdemo: child said {:?} and exited with {}", text.trim(), out.status.code().unwrap_or(-1));
    let status = Command::new("/Applications/none.app").status();
    println!("rustdemo: missing program gives {}", status.map(|_| String::from("success")).unwrap_or_else(|e| e.kind().to_string()));
    let handles: Vec<_> = (0..4u64).map(|k| std::thread::spawn(move || (k * 25_000 + 1..=(k + 1) * 25_000).sum::<u64>())).collect();
    let total: u64 = handles.into_iter().map(|h| h.join().unwrap()).sum();
    println!("rustdemo: 4 threads summed {total}");
    let (tx, rx) = std::sync::mpsc::channel();
    for k in 1..=3u32 {
        let tx = tx.clone();
        std::thread::spawn(move || tx.send(k).unwrap());
    }
    drop(tx);
    println!("rustdemo: channel got {}", rx.iter().sum::<u32>());
}
