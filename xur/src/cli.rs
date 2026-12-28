use std::ffi::OsString;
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
        /// The `.xur` file, a directory with a `main.xur`, or `-` for stdin.
        ///
        /// Defaults to `main.xur` in the current directory.
        file: Option<PathBuf>,
        /// Don't show the `?` locations an error passed through.
        #[arg(long)]
        no_trace: bool,
        /// Show what the JIT compiles and what it leaves alone.
        ///
        /// Prints a line to stderr whenever the JIT compiles a function or leaves
        /// one to the interpreter. Needs the `jit` feature: a build without it only
        /// prints a note.
        #[arg(long)]
        jit_events: bool,
        /// Type-check first, reporting type errors as warnings.
        ///
        /// The check is the one `xur check` does. The program still runs.
        #[arg(long)]
        checked: bool,
        /// With `--checked`, also report what is suspicious.
        ///
        /// The same as `xur check --strict` does.
        #[arg(long, requires = "checked")]
        strict: bool,
        /// The function to run instead of `main`.
        ///
        /// It is one of the root file, and is called without arguments.
        #[arg(long, value_name = "FN")]
        entry: Option<String>,
        /// Arguments passed to the program as `std::argv()`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Check a program's types without running it.
    ///
    /// Reports values of the wrong type where a type is written, unknown methods
    /// and fields, wrong argument counts, and calls of values that aren't
    /// functions.
    Check {
        /// The `.xur` file, a directory with a `main.xur`, or `-` for stdin.
        ///
        /// Defaults to `main.xur` in the current directory.
        file: Option<PathBuf>,
        /// Also report what is suspicious rather than sure to fail.
        ///
        /// That is a variable without a written type given a value of a different
        /// type, and branches or list elements of different types.
        #[arg(long)]
        strict: bool,
    },
    /// Start an interactive session (REPL).
    Repl,
    /// Start the language server (LSP).
    ///
    /// It communicates over stdio.
    Lsp {
        /// Communicate over stdio, as it always does.
        ///
        /// Accepted because editors pass it to every language server.
        #[arg(long)]
        stdio: bool,
    },
    /// Show the output of a single compiler stage.
    #[command(subcommand)]
    Debug(DebugCommand),
    /// Run scripts inside a game or another process.
    ///
    /// The stub is a library that runs `.xur` scripts in the process that loads
    /// it. These commands put it there.
    #[command(subcommand)]
    Stub(StubCommand),
}

#[derive(Debug, Subcommand)]
pub enum StubCommand {
    /// Add a game to `xur-stub.toml`, with a script to run in it.
    ///
    /// Finds the name of the game's executable, and for a Windows game a DLL to
    /// load the stub through, and adds an entry to the end of the config, which
    /// is made if there is none. Without `--script` or `--example` it also writes
    /// a script to start from. Nothing that is there already is changed. Then
    /// prints the launch options to give Steam.
    AddGame {
        /// The game: its name in Steam, its folder or its executable.
        game: PathBuf,
        /// Run this `.xur` file or directory in it.
        #[arg(long, value_name = "PATH")]
        script: Option<PathBuf>,
        /// Run an example that comes with xur, such as `sts2`.
        ///
        /// `xur stub examples` lists them.
        #[arg(long, value_name = "NAME", conflicts_with = "script")]
        example: Option<String>,
        /// Write a config in the game's own folder, beside its executable.
        ///
        /// It comes before the user's own. The script to start from is then
        /// `xur/main.xur` in that folder.
        #[arg(long, conflicts_with = "config")]
        in_game_folder: bool,
        /// Add to this config in place of `~/.config/xur/xur-stub.toml`.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
    /// Start a game with the stub in it.
    ///
    /// For a game launcher's options, such as Steam's:
    /// `xur stub launch -- %command%`. The script is the one `xur-stub.toml` lists
    /// for the game (see `man xur.stub`), so the line is the same for each. The
    /// stub is added to `LD_PRELOAD`, which keeps the launcher's own overlay. If
    /// something is wrong, the game starts without the stub and the stub's log
    /// says why. Linux only.
    Launch {
        /// Run this `.xur` file or directory, whatever the config says.
        #[arg(long, value_name = "PATH")]
        script: Option<PathBuf>,
        /// Run an example that comes with xur, such as `sts2`.
        ///
        /// `xur stub examples` lists them.
        #[arg(long, value_name = "NAME", conflicts_with = "script")]
        example: Option<String>,
        /// Read this config in place of `~/.config/xur/xur-stub.toml`.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// The stub library to use instead of the one found.
        #[arg(long, value_name = "PATH")]
        stub: Option<PathBuf>,
        /// The game's command, after `--`.
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    /// List the example scripts `xur stub launch --example` runs.
    Examples,
    /// Print the launch options to give Steam for a game.
    LaunchOptions {
        /// A game `xur-stub.toml` lists; all of them if not given.
        game: Option<String>,
        /// Read this config in place of `~/.config/xur/xur-stub.toml`.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
        /// Print environment variables, which need no `xur` to launch.
        ///
        /// They name the game's script and stub as the config does now, so they have
        /// to be printed again when it changes.
        #[arg(long = "env")]
        variables: bool,
    },
    /// Run a script inside a running process.
    ///
    /// Injects `libxur_stub.so`, which does for a process that is already running
    /// what `LD_PRELOAD` and `XUR_STUB_PATH` do for one being started. Linux
    /// x86-64 only.
    Inject {
        /// The `.xur` file, or directory of them, to run in the process.
        script: PathBuf,
        /// The process, by its ID.
        #[arg(long, conflicts_with = "name")]
        pid: Option<u32>,
        /// The process, by the name of its executable.
        #[arg(long, conflicts_with = "pid")]
        name: Option<String>,
        /// The `libxur_stub.so` to use instead of the one found.
        #[arg(long)]
        stub: Option<PathBuf>,
        /// Map the stub without the system's loader (`dlopen`).
        ///
        /// The process's loader then doesn't know the library. `dlopen` resolves
        /// IFUNC and versioned symbols and sets up thread-local storage; a manual map
        /// does not set up general-dynamic TLS, so it doesn't suit a library that
        /// uses it, such as a Rust cdylib.
        #[arg(long)]
        manual: bool,
    },
    /// Print the path of the `libxur_stub.so` in use.
    Path,
    /// Make a library that loads the stub in place of a game's own.
    ///
    /// The game loads this proxy instead of a real library it depends on. The
    /// proxy forwards the real library's exports to a renamed copy, and imports
    /// the stub so that the system loads it too. The real library may be a PE
    /// `.dll` or an ELF `.so`; the proxy has the same format.
    ///
    /// The stub then runs the `.xur` script that `XUR_STUB_PATH` names, or
    /// that a `xur-script` file or a `xur/` directory beside the game gives.
    GenerateProxy {
        /// The real library to stand in for.
        ///
        /// Its exports are forwarded, and the proxy gets its format and machine.
        real: PathBuf,
        /// Where to write the proxy, such as `dxgi.dll`.
        ///
        /// Name it like the library the game loads.
        #[arg(long)]
        out: PathBuf,
        /// The renamed real library to forward to, such as `dxgi_orig`.
        ///
        /// It has another name than the proxy, which would otherwise forward to
        /// itself. Defaults to the real library's name with `_orig` before its first
        /// extension: `version_orig` for `version.dll` (PE forwarders name no
        /// extension), `libz_orig.so.1` for `libz.so.1`.
        #[arg(long)]
        forward_to: Option<String>,
        /// The name of the stub to load.
        ///
        /// Defaults to `xur_stub.dll` (PE) or `libxur_stub.so` (ELF).
        #[arg(long)]
        stub: Option<String>,
    },
    /// Make a game's own ELF library load the stub.
    ///
    /// Writes a copy of the library with a `DT_NEEDED` entry for the stub, as
    /// `patchelf --add-needed` does, so the system loads the stub along with it.
    /// No proxy is needed. ELF only.
    ///
    /// The stub then runs the `.xur` script that `XUR_STUB_PATH` names, or
    /// that a `xur-script` file or a `xur/` directory beside the game gives.
    AddNeeded {
        /// The game's ELF library or executable to edit.
        real: PathBuf,
        /// Where to write the edited copy, to swap in for the original.
        #[arg(long)]
        out: PathBuf,
        /// The name of the stub to load.
        ///
        /// Defaults to `libxur_stub.so`.
        #[arg(long)]
        stub: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum DebugCommand {
    /// Print the tokens the lexer produces for a source file.
    Tokens {
        /// The `.xur` file, a directory with a `main.xur`, or `-` for stdin.
        file: PathBuf,
    },
    /// Print the syntax tree the parser produces for a source file.
    Ast {
        /// The `.xur` file, a directory with a `main.xur`, or `-` for stdin.
        file: PathBuf,
    },
    /// Print what every name in a program resolves to, following imports.
    Resolve {
        /// The `.xur` file, a directory with a `main.xur`, or `-` for stdin.
        file: PathBuf,
    },
    /// Print the bytecode of every function in a source file.
    Bytecode {
        /// The `.xur` file, a directory with a `main.xur`, or `-` for stdin.
        file: PathBuf,
    },
    /// Print every native module of this build.
    ///
    /// Gives its functions with their parameters and return types, its types
    /// with their fields, variants and methods, and the methods of the built-in
    /// types.
    Api {
        /// Print it as JSON, for tools.
        #[arg(long)]
        json: bool,
    },
    /// Print what the JIT would do with each function.
    ///
    /// It either compiles a function, or leaves it to the interpreter and says
    /// why.
    Jit {
        /// The `.xur` file, a directory with a `main.xur`, or `-` for stdin.
        file: PathBuf,
        /// Only this function, such as `main` or `Point::len`.
        #[arg(long = "fn", value_name = "PATH")]
        function: Option<String>,
        /// Also compile each function and print the code generator's IR.
        #[arg(long)]
        ir: bool,
    },
}

#[cfg(test)]
mod tests {
    use clap::{Command, CommandFactory};

    use super::Cli;

    /// The summaries of `command`, its arguments and its subcommands that don't
    /// fit on a line of `-h`, which shows a doc comment's first paragraph.
    fn long_summaries(command: &Command, name: &str) -> Vec<String> {
        const LONGEST: usize = 65;
        let own = command.get_about().map(|about| (name.to_owned(), about));
        let arguments = command.get_arguments().filter_map(|argument| {
            Some((
                format!("{name} {}", argument.get_id()),
                argument.get_help()?,
            ))
        });
        own.into_iter()
            .chain(arguments)
            .map(|(of, summary)| (of, summary.to_string()))
            .filter(|(_, summary)| summary.chars().count() > LONGEST)
            .map(|(of, summary)| format!("{of}: {summary}"))
            .chain(command.get_subcommands().flat_map(|subcommand| {
                long_summaries(subcommand, &format!("{name} {}", subcommand.get_name()))
            }))
            .collect()
    }

    #[test]
    fn every_summary_fits_on_a_line() {
        let long = long_summaries(&Cli::command(), "xur");
        assert!(long.is_empty(), "{}", long.join("\n"));
    }
}
