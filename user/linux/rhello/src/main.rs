use std::collections::HashMap;
use std::io::{self, BufRead};
use std::time::{Duration, Instant};

fn main() {
    println!("Hello from Rust std on Bramble");
    let args: Vec<String> = std::env::args().collect();
    for (i, arg) in args.iter().enumerate() {
        println!("argv[{i}] {arg}");
    }
    println!("HOME {}", std::env::var("HOME").unwrap_or_else(|_| String::from("unset")));
    let mut map = HashMap::new();
    for i in 0..1000u64 {
        map.insert(i, i * 2);
    }
    let good = (0..1000u64).all(|i| map.get(&i) == Some(&(i * 2)));
    println!("hash map of {} entries {}", map.len(), if good { "ok" } else { "wrong" });
    let start = Instant::now();
    std::thread::sleep(Duration::from_millis(50));
    let took = start.elapsed();
    println!("slept {} ms", took.as_millis());
    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);
    let len = line.trim_end_matches('\n').trim_end_matches('\r').len();
    println!("read {len} bytes");
    println!("exiting with 3");
    std::process::exit(3);
}
