//! `cargo xtask <task>`. Tasks are added by the milestone that needs them.

mod parity;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("parity") => parity::run(&args[1..]),
        Some(other) => {
            eprintln!(
                "unknown task: {other}\n\ntasks:\n  parity <corpus-dir>   compare the Rust build with the Node oracle"
            );
            2
        }
        None => {
            println!("tasks:\n  parity <corpus-dir>   compare the Rust build with the Node oracle");
            0
        }
    };
    std::process::exit(code);
}
