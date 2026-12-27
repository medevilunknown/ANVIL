//! Mend lexer and parser.
//!
//! This is the start of the production frontend. It must accept, reject and
//! describe exactly the same programs as the Python bootstrap, and
//! tests/test_differential.py compares the two. Checking, IR and code
//! generation still live only in the bootstrap.

pub mod ast;
pub mod json;
pub mod lexer;
pub mod parser;
pub mod source;

/// Parse source bytes and describe the tree or the first diagnostic as JSON.
/// The flag reports whether the syntax was accepted.
pub fn describe(file: &str, data: &[u8]) -> (bool, String) {
    let text = match source::decode(data) {
        Ok(text) => text,
        Err((prefix, error)) => return (false, json::diagnostic(file, prefix, &error)),
    };
    match parser::parse(text) {
        Ok(program) => (true, json::program(&program)),
        Err(error) => (false, json::diagnostic(file, text, &error)),
    }
}
