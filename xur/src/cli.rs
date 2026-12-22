use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// The Xur programming language.
#[derive(Debug, Parser)]
#[command(name = "xur", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run a program's `main` function.
    #[command(trailing_var_arg = true)]
    Run {
        /// The root `.xur` file, a directory (runs `main.xur` inside it),
        /// or `-` for stdin. Defaults to `main.xur` in the current directory.
        file: Option<PathBuf>,
        /// Don't show the `?` locations an error passed through when it
        /// reaches `main`.
        #[arg(long)]
        no_trace: bool,
        /// Print a line to stderr whenever the JIT compiles a function or leaves
        /// one to the interpreter — a debugging view of the JIT's decisions.
        /// Needs the `jit` feature; a no-op (with a note) in a build without it.
        #[arg(long)]
        jit_events: bool,
        /// Type-check the program first, as `xur check` does, reporting
        /// type errors as warnings; it still runs.
        #[arg(long)]
        checked: bool,
        /// With `--checked`, also report what `xur check --strict` does.
        #[arg(long, requires = "checked")]
        strict: bool,
        /// The function of the root file to run instead of `main`. It is
        /// called without arguments.
        #[arg(long, value_name = "FN")]
        entry: Option<String>,
        /// Arguments passed to the program as `std::argv()`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Check a program's types without running it: values of the wrong
    /// type where a type is written, unknown methods and fields, wrong
    /// argument counts, and calls of values that aren't functions.
    Check {
        /// The root `.xur` file, a directory (checks `main.xur` inside
        /// it), or `-` for stdin. Defaults to `main.xur` in the current
        /// directory.
        file: Option<PathBuf>,
        /// Also report what is suspicious rather than sure to fail: a
        /// variable without a written type given a value of a different
        /// type, and branches or list elements of different types.
        #[arg(long)]
        strict: bool,
    },
    /// Start an interactive REPL (read-eval-print loop).
    Repl,
    /// Start the language server (LSP), communicating over stdio.
    Lsp {
        /// Communicate over stdio, which is the only way it does: accepted
        /// because editors pass it to every language server.
        #[arg(long)]
        stdio: bool,
    },
    /// Inspect the output of individual compiler stages.
    #[command(subcommand)]
    Debug(DebugCommand),
    /// Inject the xur-stub into a running process (Linux x86-64).
    #[command(subcommand)]
    Stub(StubCommand),
}

#[derive(Debug, Subcommand)]
pub enum StubCommand {
    /// Inject `libxur_stub.so` into a running process and run a `.xur` script
    /// inside it — the attach-time equivalent of `LD_PRELOAD` + `XUR_STUB_PATH`.
    Inject {
        /// The `.xur` file (or a directory of `*.xur`) to run in the target.
        script: PathBuf,
        /// Target process by PID.
        #[arg(long, conflicts_with = "name")]
        pid: Option<u32>,
        /// Target process by executable name.
        #[arg(long, conflicts_with = "pid")]
        name: Option<String>,
        /// Override the `libxur_stub.so` path instead of auto-resolving it.
        #[arg(long)]
        stub: Option<PathBuf>,
        /// Map the stub manually (manual ELF map) instead of the default OS
        /// loader (`dlopen`). `dlopen` resolves IFUNC/versioned symbols and sets
        /// up TLS via the target's own linker; the manual map does not set up
        /// general-dynamic TLS, so it is unsuitable for TLS-using libraries
        /// (e.g. Rust cdylibs). Manual map avoids registering the module with
        /// the linker.
        #[arg(long)]
        manual: bool,
    },
    /// Print the resolved `libxur_stub.so` path.
    Path,
    /// Generate a proxy library that a game loads in place of a real library it
    /// depends on: it forwards the real library's exports to a renamed copy and
    /// imports the stub so the OS loader auto-loads it (DLL/.so proxying). The
    /// stub's ctor then runs a `.xur` script (via `XUR_STUB_PATH`, a `xur-script`
    /// pointer file, or a `xur/` directory beside the game). The real library
    /// may be a PE `.dll` or an ELF `.so`; the output matches its format.
    GenerateProxy {
        /// The real library to proxy. Its exports are forwarded/re-exported and
        /// its format/machine determine the generated proxy.
        real: PathBuf,
        /// Output path for the proxy, named like the library the game loads
        /// (e.g. `dxgi.dll`).
        #[arg(long)]
        out: PathBuf,
        /// Module the forwarders point at — your renamed copy of the real
        /// library (e.g. `dxgi_orig`), so the proxy does not forward to itself.
        /// Defaults to the real library's name with `_orig` before its first
        /// extension: `version.dll` -> `version_orig` (PE forwarders name no
        /// extension), `libz.so.1` -> `libz_orig.so.1` (ELF).
        #[arg(long)]
        forward_to: Option<String>,
        /// Stub module to import / depend on so the loader auto-loads it.
        /// Defaults to `xur_stub.dll` (PE) or `libxur_stub.so` (ELF).
        #[arg(long)]
        stub: Option<String>,
        /// (ELF only) Skip re-exporting the real symbols; emit a minimal
        /// `DT_NEEDED`-only proxy instead.
        #[arg(long)]
        no_reexport: bool,
    },
    /// Edit a game's own ELF library in place to add a `DT_NEEDED` on the stub,
    /// so the OS loader auto-loads it when the game loads that library — no proxy
    /// file needed (ELF only; like `patchelf --add-needed`). The stub's ctor then
    /// runs a `.xur` script (via `XUR_STUB_PATH`, a `xur-script` pointer file, or
    /// a `xur/` directory beside the game).
    AddNeeded {
        /// The game's ELF library (or executable) to edit.
        real: PathBuf,
        /// Output path for the edited library; swap it in for the original.
        #[arg(long)]
        out: PathBuf,
        /// Stub soname to depend on. Defaults to `libxur_stub.so`.
        #[arg(long)]
        stub: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum DebugCommand {
    /// Print the tokens the lexer produces for a source file.
    Tokens {
        /// The `.xur` file to lex, a directory (`main.xur` inside it), or
        /// `-` for stdin.
        file: PathBuf,
    },
    /// Print the syntax tree the parser produces for a source file.
    Ast {
        /// The `.xur` file to parse, a directory (`main.xur` inside it), or
        /// `-` for stdin.
        file: PathBuf,
    },
    /// Print what every name in a program resolves to, following imports.
    Resolve {
        /// The root `.xur` file of the program, a directory (`main.xur`
        /// inside it), or `-` for stdin.
        file: PathBuf,
    },
    /// Print the bytecode of every function in a source file.
    Bytecode {
        /// The root `.xur` file of the program, a directory (`main.xur`
        /// inside it), or `-` for stdin.
        file: PathBuf,
    },
    /// Print every native module this build provides: its functions with
    /// their parameters and return types, its types with their fields,
    /// variants and methods, and the methods of the built-in types.
    Api {
        /// Print it as JSON, for tools.
        #[arg(long)]
        json: bool,
    },
    /// Print what the JIT would do with each function of a source file:
    /// compile it, or leave it to the interpreter and why.
    Jit {
        /// The root `.xur` file of the program, a directory (`main.xur`
        /// inside it), or `-` for stdin.
        file: PathBuf,
        /// Only the function known by this path, such as `main` or `Point::len`.
        #[arg(long = "fn", value_name = "PATH")]
        function: Option<String>,
        /// Also compile each function and print the code generator's IR.
        #[arg(long)]
        ir: bool,
    },
}
