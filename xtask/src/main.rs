//! The Geese repo's own chores, run as `cargo xtask <chore>`.
//!
//! - `cargo xtask brand` reports which logo files in `brand/` are out of
//!   date, and `cargo xtask brand --write` writes them.

mod brand;

use std::process::ExitCode;

fn main() -> ExitCode {
    // lossily, so an argument that is not UTF-8 gets the usage line and not
    // a panic
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        ["brand"] => brand::run(&brand::folder(), false),
        ["brand", "--write"] => brand::run(&brand::folder(), true),
        _ => {
            eprintln!("usage: cargo xtask brand [--write]");
            return ExitCode::from(2);
        }
    };
    match done {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::FAILURE
        }
    }
}
