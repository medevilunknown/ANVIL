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
pub mod ownership;
pub mod parser;
pub mod ranges;
pub mod source;

use source::Source;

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

/// Run the files of a program up to a stage and describe the result, or its errors,
/// as JSON. The flag reports whether the program was accepted.
///
/// The first file has the main function. The files are its name and its bytes.
pub fn describe(files: &[(&str, Vec<u8>)], stage: Stage) -> (bool, String) {
    let mut source = Source::default();
    for (name, data) in files {
        if let Err(error) = source.add(name, data) {
            return (false, json::diagnostics(&source, &[*error]));
        }
    }
    let file = source.name();
    let result = parser::parse(&source).map_err(|error| vec![*error]).and_then(|program| match stage {
        Stage::Parse => Ok(json::program(&program, &source)),
        Stage::Check => checker::check(&program).map(|facts| json::facts(&facts)),
        Stage::Ir => module(file, &program).map(|module| json::module(&module, &source)),
        Stage::Effects => module(file, &program).map(|module| json::effects(&module, &source)),
        Stage::Graph => unchecked(file, &program).map(|module| json::graph(&source, &program, &module)),
        Stage::C => module(file, &program).map(|module| json::c(&emit_c::emit(&module, &source, false, false))),
    });
    match result {
        Ok(line) => (true, line),
        Err(errors) => (false, json::diagnostics(&source, &errors)),
    }
}

/// Check and lower a program, and check its contracts.
///
/// # Panics
///
/// If lowering produces invalid IR, which is a bug in this crate.
pub fn module(file: &str, program: &ast::Program) -> Result<ir::Module, Vec<source::Diagnostic>> {
    let module = unchecked(file, program)?;
    effects::enforce(program, &module)?;
    Ok(module)
}

/// Check and lower a program whose contracts can be broken.
///
/// # Panics
///
/// If lowering produces invalid IR, which is a bug in this crate.
pub fn unchecked(file: &str, program: &ast::Program) -> Result<ir::Module, Vec<source::Diagnostic>> {
    let module = lowering::lower(program, &checker::check(program)?);
    if let Err(bug) = ir::validate(&module) {
        panic!("invalid IR for {file}, please report this: {bug}");
    }
    Ok(module)
}
