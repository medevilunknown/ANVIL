//! For tests and benchmarks. Print one JSON line per source file: its syntax tree, with --check its
//! types and resolved names, with --ir its IR, with --effects what each function
//! can do, with --graph its functions, calls and contracts, with --c its C11, or its errors.

use std::io::Write;
use std::process::ExitCode;

use anvil::{describe, Stage};

fn main() -> ExitCode {
    let mut files: Vec<String> = std::env::args().skip(1).collect();
    let mut library = None;
    if files.len() > 1 && files[0] == "--library" {
        library = Some(files[1].clone().into());
        files.drain(..2);
    }
    let stage = match files.first().map(String::as_str) {
        Some("--check") => Stage::Check,
        Some("--ir") => Stage::Ir,
        Some("--effects") => Stage::Effects,
        Some("--graph") => Stage::Graph,
        Some("--c") => Stage::C,
        _ => Stage::Parse,
    };
    if stage != Stage::Parse {
        files.remove(0);
    }
    if files.is_empty() {
        eprintln!("usage: anvil-dump [--library FOLDER] [--check | --ir | --effects | --graph | --c] FILE.mend...");
        return ExitCode::from(2);
    }
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut accepted = true;
    for file in &files {
        let data = match std::fs::read(file) {
            Ok(data) => data,
            Err(error) => {
                eprintln!("anvil-dump: {file}: {error}");
                return ExitCode::from(2);
            }
        };
        let (valid, line) = describe(file, &data, library.clone(), stage);
        accepted &= valid;
        if let Err(error) = writeln!(out, "{line}") {
            eprintln!("anvil-dump: {error}");
            return ExitCode::from(2);
        }
    }
    if let Err(error) = out.flush() {
        eprintln!("anvil-dump: {error}");
        return ExitCode::from(2);
    }
    ExitCode::from(u8::from(!accepted))
}
