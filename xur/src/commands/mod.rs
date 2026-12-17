mod check;
mod debug;
mod run;
mod stub;

use std::io::Read;
use std::path::PathBuf;

use anyhow::Result;

use xur::cli::Command;

pub fn run(command: Command) -> Result<()> {
    match command {
        Command::Run {
            file,
            no_trace,
            jit_events,
            checked,
            args,
        } => {
            let options = run::RunOptions {
                tracing: !no_trace,
                jit_events,
                checked,
            };
            match file.as_deref().and_then(|p| p.to_str()) {
                Some("-") => {
                    let mut src = String::new();
                    std::io::stdin().read_to_string(&mut src)?;
                    xur_std::set_argv(None, args);
                    run::run_source("<stdin>".into(), src, options)
                }
                _ => {
                    let path = root_file(file);
                    let script = path.display().to_string();
                    xur_std::set_argv(Some(script), args);
                    run::run(&path, options)
                }
            }
        }
        Command::Check { file, strict } => check::check(&root_file(file), strict),
        Command::Repl => crate::repl::run(),
        Command::Lsp => xur_lsp::run(),
        Command::Debug(command) => debug::run(command),
        Command::Stub(command) => stub::run(command),
    }
}

/// The root file a command was given: `file`, `main.xur` in it if it's a
/// directory, or `main.xur` here if none.
fn root_file(file: Option<PathBuf>) -> PathBuf {
    match file {
        Some(p) if p.is_dir() => p.join("main.xur"),
        Some(p) => p,
        None => PathBuf::from("main.xur"),
    }
}
