fn main() {
    println!("Hello from {{name}} on Bramble");
    let home = std::env::var("HOME").unwrap_or_else(|_| String::from("unset"));
    println!("HOME {home}");
    for arg in std::env::args().skip(1) {
        println!("argument {arg}");
    }
}
