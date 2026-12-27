//! Print one JSON line per source file: its syntax tree, or with --check its
//! types and resolved names, or its first diagnostic.

use std::io::Write;
use std::process::ExitCode;

use anvil_syntax::{describe, Stage};

fn main() -> ExitCode {
    let mut files: Vec<String> = std::env::args().skip(1).collect();
    let mut stage = Stage::Parse;
    if files.first().is_some_and(|first| first == "--check") {
        files.remove(0);
        stage = Stage::Check;
    }
    if files.is_empty() {
        eprintln!("usage: anvil-syntax [--check] FILE.mend...");
        return ExitCode::from(2);
    }
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut accepted = true;
    for file in &files {
        let data = match std::fs::read(file) {
            Ok(data) => data,
            Err(error) => {
                eprintln!("anvil-syntax: {file}: {error}");
                return ExitCode::from(2);
            }
        };
        let (valid, line) = describe(file, &data, stage);
        accepted &= valid;
        if let Err(error) = writeln!(out, "{line}") {
            eprintln!("anvil-syntax: {error}");
            return ExitCode::from(2);
        }
    }
    if let Err(error) = out.flush() {
        eprintln!("anvil-syntax: {error}");
        return ExitCode::from(2);
    }
    ExitCode::from(u8::from(!accepted))
}
