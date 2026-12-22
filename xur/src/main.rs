mod commands;
mod diagnostics;
mod interrupt;
mod load;
mod profiling;
mod repl;
mod source;
mod stack;

use std::process::ExitCode;

use clap::Parser;

use xur::cli::Cli;

fn main() -> ExitCode {
    xur_std::set_invoked_by("cli");
    let cli = Cli::parse();
    match commands::run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
