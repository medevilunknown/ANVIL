//! Print one JSON line per source file: its syntax tree or its first diagnostic.

use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        eprintln!("usage: anvil-syntax FILE.mend...");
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
        let (valid, line) = anvil_syntax::describe(file, &data);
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
