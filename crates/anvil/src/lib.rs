//! Mend compiler stages from source text to C.
//!
//! This is the start of the production frontend. It must accept, reject and
//! describe exactly the same programs as the Python bootstrap, and
//! tests/test_differential.py compares the two. The interpreter lives only
//! in the bootstrap, as an independent reference.

pub mod ast;
pub mod checker;
pub mod effects;
pub mod emit_c;
pub mod ir;
pub mod json;
pub mod layout;
pub mod lexer;
pub mod lowering;
pub mod modules;
pub mod ownership;
pub mod parser;
pub mod ranges;
pub mod source;

use std::path::PathBuf;

use modules::Reader;
use source::{Diagnostic, Source};

/// What to describe when a program is accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The syntax tree.
    Parse,
    /// The type of every expression and the binding behind every use.
    Check,
    /// The validated IR.
    Ir,
    /// What each function can do.
    Effects,
    /// Functions, calls, effects and contracts, also when a contract is broken.
    Graph,
    /// Portable C11.
    C,
}

/// Run a program up to a stage and describe the result, or its errors, as
/// JSON. The flag reports whether the program was accepted.
///
/// The bytes are those of the first file. Others are read when it imports them.
pub fn describe(file: &str, data: &[u8], library: Option<PathBuf>, stage: Stage) -> (bool, String) {
    let mut source = Source::new(library);
    let read = source.open(file, data).and_then(|()| parser::parse(&mut source));
    let result = read.map_err(|error| vec![*error]).and_then(|mut program| match stage {
        Stage::Parse => Ok(json::program(&program, &source)),
        Stage::Check => check(&source, &mut program).map(|facts| json::facts(&facts)),
        Stage::Ir => module(&source, &mut program).map(|module| json::module(&module, &source)),
        Stage::Effects => module(&source, &mut program).map(|module| json::effects(&module, &source)),
        Stage::Graph => unchecked(&source, &mut program).map(|module| json::graph(&source, &program, &module)),
        Stage::C => module(&source, &mut program).map(|module| json::c(&emit_c::emit(&module, &source, false, false, &[]))),
    });
    match result {
        Ok(line) => (true, line),
        Err(errors) => (false, json::diagnostics(&source, &errors)),
    }
}

/// Find what the names of a program mean, and check it. This makes the names in the tree unique.
pub fn check(source: &Source, program: &mut ast::Program) -> Result<checker::Facts, Vec<Diagnostic>> {
    modules::resolve(program, source);
    checker::check(program).map_err(|errors| Reader::of_program(source, program).errors(errors))
}

/// Check and lower a program, and check its contracts.
///
/// # Panics
///
/// If lowering produces invalid IR, which is a bug in this crate.
pub fn module(source: &Source, program: &mut ast::Program) -> Result<ir::Module, Vec<Diagnostic>> {
    let module = unchecked(source, program)?;
    effects::enforce(program, &module).map_err(|errors| Reader::of_program(source, program).errors(errors))?;
    Ok(module)
}

/// Check and lower a program whose contracts can be broken.
///
/// # Panics
///
/// If lowering produces invalid IR, which is a bug in this crate.
pub fn unchecked(source: &Source, program: &mut ast::Program) -> Result<ir::Module, Vec<Diagnostic>> {
    let facts = check(source, program)?;
    let module = lowering::lower(program, &facts);
    if let Err(bug) = ir::validate(&module) {
        panic!("invalid IR for {}, please report this: {bug}", source.path());
    }
    Ok(module)
}
