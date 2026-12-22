mod api;
mod check;
mod debug;
mod debug_jit;
mod run;
mod stub;

use anyhow::Result;

use crate::source::ProgramSource;
use xur::cli::Command;

pub fn run(command: Command) -> Result<()> {
    match command {
        Command::Run {
            file,
            no_trace,
            jit_events,
            checked,
            strict,
            entry,
            args,
        } => {
            let options = run::RunOptions {
                tracing: !no_trace,
                jit_events,
                checked,
                strict,
                entry,
            };
            let source = ProgramSource::from_argument(file)?;
            xur_std::set_argv(source.script(), args);
            run::run(&source, options)
        }
        Command::Check { file, strict } => {
            check::check(&ProgramSource::from_argument(file)?, strict)
        }
        Command::Repl => crate::repl::run(),
        Command::Lsp { stdio: _ } => xur_lsp::run(),
        Command::Debug(command) => debug::run(command),
        Command::Stub(command) => stub::run(command),
    }
}
