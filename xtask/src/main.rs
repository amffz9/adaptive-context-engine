//! `cargo xtask <task>`. Skeleton: tasks are added by the milestone that needs them.

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("parity") => {
            eprintln!("parity: not implemented yet (milestone 0, step 5)");
            std::process::exit(2);
        }
        Some(other) => {
            eprintln!("unknown task: {other}");
            std::process::exit(2);
        }
        None => {
            println!("tasks: parity <corpus>");
        }
    }
}
