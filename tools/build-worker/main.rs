//! Internal entry point for a single authorized stdio session.
//! Compile against the matching WATT crate, outside the public CLI grammar.
//! The operator establishes an isolated working directory and resource
//! limits before starting the process. No arguments or environment grants.
#![forbid(unsafe_code)]
use std::{env, io, process::ExitCode};

fn main() -> ExitCode {
    if env::args_os().len() != 1 {
        eprintln!("the build worker does not accept command arguments");
        return ExitCode::from(2);
    }
    let Ok(base) = env::current_dir() else {
        return ExitCode::from(2);
    };
    match watt::build_jobs::wire::serve(&base, io::stdin().lock(), io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(2)
        }
    }
}
