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

/// Run source bytes up to a stage and describe the result, or its errors,
/// as JSON. The flag reports whether the program was accepted.
pub fn describe(file: &str, data: &[u8], stage: Stage) -> (bool, String) {
    let text = match source::decode(data) {
        Ok(text) => text,
        Err((prefix, error)) => return (false, json::diagnostics(file, prefix, &[*error])),
    };
    let result = parser::parse(text).map_err(|error| vec![*error]).and_then(|program| match stage {
        Stage::Parse => Ok(json::program(&program)),
        Stage::Check => checker::check(&program).map(|facts| json::facts(&facts)),
        Stage::Ir => module(file, &program).map(|module| json::module(&module)),
        Stage::Effects => module(file, &program).map(|module| json::effects(&module)),
        Stage::Graph => unchecked(file, &program).map(|module| json::graph(file, text, &program, &module)),
        Stage::C => module(file, &program).map(|module| json::c(&emit_c::emit(&module, text, false, false))),
    });
    match result {
        Ok(line) => (true, line),
        Err(errors) => (false, json::diagnostics(file, text, &errors)),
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
