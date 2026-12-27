//! Mend lexer, parser and type checker.
//!
//! This is the start of the production frontend. It must accept, reject and
//! describe exactly the same programs as the Python bootstrap, and
//! tests/test_differential.py compares the two. IR and code generation
//! still live only in the bootstrap.

pub mod ast;
pub mod checker;
pub mod json;
pub mod lexer;
pub mod parser;
pub mod source;

/// What to describe when a program is accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The syntax tree.
    Parse,
    /// The type of every expression and the binding behind every use.
    Check,
}

/// Run source bytes up to a stage and describe the result, or the first
/// diagnostic, as JSON. The flag reports whether the program was accepted.
pub fn describe(file: &str, data: &[u8], stage: Stage) -> (bool, String) {
    let text = match source::decode(data) {
        Ok(text) => text,
        Err((prefix, error)) => return (false, json::diagnostic(file, prefix, &error)),
    };
    let result = parser::parse(text).and_then(|program| match stage {
        Stage::Parse => Ok(json::program(&program)),
        Stage::Check => checker::check(&program).map(|facts| json::facts(&facts)),
    });
    match result {
        Ok(line) => (true, line),
        Err(error) => (false, json::diagnostic(file, text, &error)),
    }
}
