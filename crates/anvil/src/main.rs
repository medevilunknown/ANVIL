//! Command line: check, inspect, build and run Mend programs.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use anvil::ir::{self, Module};
use anvil::source::{self, Diagnostic, Source};
use anvil::{effects, emit_c, json, parser};

const HELP: &str = "\
usage: anvil ACTION FILE.mend [--json] [--cc CC] [--with FILE.c] [--lib NAME] [--library FOLDER]
             [--test-claims] [--keep-checks] [--tests] [--public] [-- ARGUMENTS OF THE PROGRAM]

actions:
  check     validate without running anything
  run       compile and run
  build     write a native executable to build/
  effects   show what each function can do, and through which calls
  graph     print functions, calls, effects and contracts as JSON, even if a contract is broken
  emit-ast  print the syntax tree as JSON
  emit-ir   print the typed intermediate representation
  emit-c    print the generated C11

options:
  --json    machine-readable diagnostics, and JSON for effects and emit-ir
  --cc CC   C11 compiler executable, defaults to the CC variable or cc
  --with FILE.c  compile this C file into the program. Can be repeated
  --lib NAME     link this library, such as m. Can be repeated
  --library FOLDER  where imports without quotes are looked for first, defaults to lib next to the folder of this program
  --tests        for emit-c: the program that runs the tests instead of main
  --public       for effects: one line for each public function of the file, which needs no main
  --test-claims  stop if a C function writes output or allocates although it is assumed not to, and report what was tested
  --keep-checks  keep the checks that are proven unnecessary. The program must behave the same
";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Check,
    Run,
    Build,
    Effects,
    Graph,
    EmitAst,
    EmitIr,
    EmitC,
}

struct Args {
    action: Action,
    file: PathBuf,
    json: bool,
    cc: OsString,
    /// C files to compile into the program.
    sources: Vec<PathBuf>,
    libs: Vec<OsString>,
    library: Option<PathBuf>,
    test_claims: bool,
    keep_checks: bool,
    public: bool,
    tests: bool,
    /// What the program gets, with run.
    arguments: Vec<OsString>,
}

enum Failure {
    /// The program was rejected. Holds the text to show.
    Rejected(String),
    /// Anything else that went wrong while doing what was asked.
    Other(String),
}

fn main() -> ExitCode {
    let args = match parse(std::env::args_os().skip(1)) {
        Ok(Some(args)) => args,
        Ok(None) => return print(HELP).map_or(ExitCode::from(1), |()| ExitCode::SUCCESS),
        Err(message) => {
            complain(&format!("{}\nanvil: {message}", HELP.lines().next().unwrap_or_default()));
            return ExitCode::from(2);
        }
    };
    match execute(&args) {
        Ok(status) => ExitCode::from(status),
        Err(Failure::Rejected(text)) => {
            complain(&text);
            ExitCode::from(1)
        }
        Err(Failure::Other(message)) => {
            complain(&format!("anvil: {message}"));
            ExitCode::from(1)
        }
    }
}

/// Nothing useful is left to do if stderr is closed too.
fn complain(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

fn print(text: &str) -> Result<(), Failure> {
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes()).and_then(|()| out.flush()).map_err(|error| Failure::Other(error.to_string()))
}

/// None means that help was asked for.
fn parse(mut words: impl Iterator<Item = OsString>) -> Result<Option<Args>, String> {
    let (mut json, mut cc, mut rest) = (false, None, Vec::new());
    let (mut sources, mut libs, mut test_claims, mut keep_checks) = (Vec::new(), Vec::new(), false, false);
    let (mut library, mut public, mut tests, mut arguments) = (None, false, false, Vec::new());
    while let Some(word) = words.next() {
        match word.to_str() {
            Some("-h" | "--help") => return Ok(None),
            Some("--") => {
                arguments = words.collect();
                break;
            }
            Some("--json") => json = true,
            Some("--test-claims") => test_claims = true,
            Some("--keep-checks") => keep_checks = true,
            Some("--public") => public = true,
            Some("--tests") => tests = true,
            Some("--cc") => cc = Some(words.next().ok_or("--cc needs a compiler")?),
            Some(option) if option.starts_with("--cc=") => cc = Some(option["--cc=".len()..].into()),
            Some("--with") => sources.push(words.next().ok_or("--with needs a C file")?.into()),
            Some(option) if option.starts_with("--with=") => sources.push(option["--with=".len()..].into()),
            Some("--lib") => libs.push(words.next().ok_or("--lib needs a library")?),
            Some(option) if option.starts_with("--lib=") => libs.push(option["--lib=".len()..].into()),
            Some("--library") => library = Some(words.next().ok_or("--library needs a folder")?.into()),
            Some(option) if option.starts_with("--library=") => library = Some(option["--library=".len()..].into()),
            Some(option) if option.starts_with('-') => return Err(format!("unknown option {option}")),
            _ => rest.push(word),
        }
    }
    let mut rest = rest.into_iter();
    let (Some(action), Some(file), None) = (rest.next(), rest.next(), rest.next()) else {
        return Err("expected one action and one file".into());
    };
    let action = match action.to_str() {
        Some("check") => Action::Check,
        Some("run") => Action::Run,
        Some("build") => Action::Build,
        Some("effects") => Action::Effects,
        Some("graph") => Action::Graph,
        Some("emit-ast") => Action::EmitAst,
        Some("emit-ir") => Action::EmitIr,
        Some("emit-c") => Action::EmitC,
        Some("interpret") => {
            return Err("the reference interpreter is in Python, use python3 compiler/anvil.py interpret".into());
        }
        Some("test") => return Err("tests are run by the version in Python, use python3 compiler/anvil.py test".into()),
        _ => return Err(format!("unknown action {}", action.to_string_lossy())),
    };
    let cc = cc.or_else(|| std::env::var_os("CC")).unwrap_or_else(|| "cc".into());
    let library = library.or_else(own_library);
    Ok(Some(Args { action, file: file.into(), json, cc, sources, libs, library, test_claims, keep_checks, public, tests, arguments }))
}

/// In lib, next to the folder of this program.
fn own_library() -> Option<PathBuf> {
    let program = std::env::current_exe().and_then(fs::canonicalize).ok()?;
    Some(program.parent()?.parent()?.join("lib"))
}

fn check_options(args: &Args) -> Result<(), String> {
    if let Some(path) = args.sources.iter().find(|path| path.extension().map_or(true, |extension| extension != "c")) {
        return Err(format!("--with takes a .c file, found {}", path.display()));
    }
    let is_name = |lib: &str| {
        lib.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && lib.chars().all(|c| c.is_ascii_alphanumeric() || "_.+-".contains(c))
    };
    if let Some(lib) = args.libs.iter().find(|lib| !lib.to_str().is_some_and(is_name)) {
        return Err(format!("--lib takes a name such as m, found {}", lib.to_string_lossy()));
    }
    if !(args.sources.is_empty() && args.libs.is_empty() || matches!(args.action, Action::Run | Action::Build)) {
        return Err("--with and --lib are only for run, build and test".into());
    }
    if args.keep_checks && !matches!(args.action, Action::Run | Action::Build | Action::EmitC) {
        return Err("--keep-checks is only for run, build, test and emit-c".into());
    }
    if args.test_claims && !matches!(args.action, Action::Run | Action::Build | Action::EmitC) {
        return Err("--test-claims is only for run, build and emit-c".into());
    }
    if args.public && (args.action != Action::Effects || args.json) {
        return Err("--public is only for effects, without --json".into());
    }
    if args.tests && args.action != Action::EmitC {
        return Err("--tests is only for emit-c".into());
    }
    if args.tests && args.test_claims {
        return Err("--tests and --test-claims do not work together".into());
    }
    if !args.arguments.is_empty() && args.action != Action::Run {
        return Err("arguments after -- are only for run and interpret".into());
    }
    Ok(())
}

fn execute(args: &Args) -> Result<u8, Failure> {
    let file = args.file.display().to_string();
    if args.file.extension().map_or(true, |extension| extension != "mend") {
        return Err(Failure::Other(format!("{file}: expected a .mend file")));
    }
    check_options(args).map_err(Failure::Other)?;
    let data = fs::read(&args.file).map_err(|error| Failure::Other(format!("{file}: {error}")))?;
    let mut source = Source::new(args.library.clone());
    let read = source.open(&file, &data).and_then(|()| parser::parse(&mut source));
    let reject = |errors: &[Diagnostic]| {
        Failure::Rejected(if args.json {
            json::diagnostics(&source, errors)
        } else {
            source::render(&source, errors)
        })
    };
    let mut program = read.map_err(|error| reject(&[*error]))?;
    program.library = args.public || args.tests;
    if args.action == Action::EmitAst {
        return print(&(json::program(&program, &source) + "\n")).map(|()| 0);
    }
    if args.action == Action::Graph {
        let module = anvil::unchecked(&source, &mut program).map_err(|errors| reject(&errors))?;
        return print(&(json::graph(&source, &program, &module) + "\n")).map(|()| 0);
    }
    let mut module = anvil::module(&source, &mut program).map_err(|errors| reject(&errors))?;
    let tests = if args.tests { ir::tests(&module, &source) } else { Vec::new() };
    if args.tests && tests.is_empty() {
        return Err(Failure::Other(format!("{file} has no tests")));
    }
    if matches!(args.action, Action::Run | Action::Build | Action::EmitC) {
        ir::keep_used(&mut module, &tests);
    }
    match args.action {
        Action::Check => Ok(0),
        Action::Effects if args.public => match &*effects::public_text(&program, &module) {
            "" => Err(Failure::Other(format!("{file} has no public functions"))),
            text => print(&format!("{text}\n")).map(|()| 0),
        },
        Action::Effects if args.json => print(&(json::effects(&module, &source) + "\n")).map(|()| 0),
        Action::Effects => print(&(effects::to_text(&module, &source) + "\n")).map(|()| 0),
        Action::EmitIr if args.json => print(&(json::module(&module, &source) + "\n")).map(|()| 0),
        Action::EmitIr => print(&(ir::to_text(&module, &source) + "\n")).map(|()| 0),
        Action::EmitC => print(&emit_c::emit(&module, &source, args.test_claims, args.keep_checks, &tests)).map(|()| 0),
        _ => native(args, &module, &source),
    }
}

/// Compile the module, then run it or put it in build/.
fn native(args: &Args, module: &Module, source: &Source) -> Result<u8, Failure> {
    let failed = |what: &str, error: io::Error| Failure::Other(format!("{what}: {error}"));
    let folder = Temporary::new().map_err(|error| failed("temporary folder", error))?;
    let program = folder.path.join("program");
    let cc = args.cc.to_string_lossy();
    let code = emit_c::emit(module, source, args.test_claims, args.keep_checks, &[]);
    let status = compile(args, &code, emit_c::needs_math(module), &program).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => Failure::Other(format!(
            "cannot find the C compiler {cc}. Install one (macOS: xcode-select --install, \
             Debian or Ubuntu: sudo apt install gcc) or choose one with --cc"
        )),
        _ => failed(&cc, error),
    })?;
    if !status.success() && !module.externs.is_empty() {
        return Err(Failure::Other(format!(
            "{cc} did not accept the program. Compare its extern declarations with the headers, \
             and check --with and --lib"
        )));
    }
    if !status.success() {
        return Err(Failure::Other(format!("{cc} failed: {status}")));
    }
    if args.action == Action::Run {
        // The file has to stay until the program ends: macOS still reads it after starting.
        let status = Command::new(&program).args(&args.arguments).status();
        return status.map(exit_code).map_err(|error| failed("could not start the program", error));
    }
    let name = args.file.file_stem().expect("a .mend file has a name");
    let built = Path::new("build").join(name);
    install(&program, &built).map_err(|error| failed(&built.display().to_string(), error))?;
    print(&format!("{}\n", built.display())).map(|()| 0)
}

fn compile(args: &Args, code: &str, needs_math: bool, output: &Path) -> io::Result<ExitStatus> {
    // No path can look like an option.
    let here = Path::new(".");
    let mut command = Command::new(&args.cc);
    command.args(["-std=c11", "-O2"]);
    // Headers can be next to the program or to a C file that comes with it.
    for path in [&args.file].into_iter().chain(&args.sources) {
        command.arg("-iquote").arg(here.join(path.parent().unwrap_or(here)));
    }
    command.args(["-x", "c", "-"]).args(args.sources.iter().map(|path| here.join(path))).arg("-o").arg(output);
    for lib in &args.libs {
        let mut option = OsString::from("-l");
        option.push(lib);
        command.arg(option);
    }
    if needs_math && !args.libs.iter().any(|lib| lib == "m") {
        command.arg("-lm");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .spawn()?;
    let sent = child.stdin.take().expect("stdin is piped").write_all(code.as_bytes());
    let status = child.wait()?;
    // A compiler that fails may stop reading early. Its status says more.
    if status.success() {
        sent?;
    }
    Ok(status)
}

/// Replace instead of overwriting: the old program may still be running.
fn install(program: &Path, built: &Path) -> io::Result<()> {
    let folder = built.parent().expect("the path is inside build");
    fs::create_dir_all(folder)?;
    let mut name = OsString::from(".");
    name.push(built.file_name().expect("the path names a file"));
    name.push(format!(".{}", std::process::id()));
    let partial = folder.join(name);
    let done = fs::copy(program, &partial).and_then(|_| fs::rename(&partial, built));
    if done.is_err() {
        let _ = fs::remove_file(&partial);
    }
    done
}

/// The status a shell would report.
fn exit_code(status: ExitStatus) -> u8 {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    let code = status.code().or(signal.map(|signal| 128 + signal)).unwrap_or(1);
    u8::try_from(code).unwrap_or(1)
}

/// A private folder, removed when dropped, or by the cleaner if this process is ended first.
struct Temporary {
    path: PathBuf,
    _cleaner: Option<Child>,
}

impl Temporary {
    fn new() -> io::Result<Self> {
        let time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_nanos());
        let path = std::env::temp_dir().join(format!("anvil-{}-{time}", std::process::id()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        // Fails if the name is taken, so nobody else can have prepared it.
        builder.create(&path)?;
        // Without a cleaner, the folder only stays behind after an interruption.
        let cleaner = cleaner(&path).ok();
        Ok(Temporary { path, _cleaner: cleaner })
    }
}

/// Start a process that removes the folder once this one has ended, however that happens.
///
/// It waits for the end of its input, which nobody writes to. The system closes
/// it with this process. Catching signals would need unsafe code, and SIGKILL
/// cannot be caught.
#[cfg(unix)]
fn cleaner(folder: &Path) -> io::Result<Child> {
    let mut shell = Command::new("/bin/sh");
    shell.args(["-c", r#"trap "" HUP INT TERM; read -r _; rm -rf -- "$1""#, "anvil-cleaner"]).arg(folder);
    // Ctrl-C goes to the process group of the terminal, so the cleaner gets its own.
    std::os::unix::process::CommandExt::process_group(&mut shell, 0);
    // Holding on to the output would keep readers of ours waiting.
    shell.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

#[cfg(not(unix))]
fn cleaner(_: &Path) -> io::Result<Child> {
    Err(io::ErrorKind::Unsupported.into())
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
