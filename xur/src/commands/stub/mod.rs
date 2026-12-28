//! `xur stub`: gets the stub, and with it a script, into another process.

mod add_game;
mod examples;
mod inject;
mod launch;
mod launch_options;
mod proton;
mod proxy;

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use xur::cli::StubCommand;
use xur_std::stub_install::{ELF_LIBRARY_FILE_NAME as STUB_SONAME, SYSTEM_LIBRARY_DIRECTORIES};

pub fn run(command: StubCommand) -> Result<()> {
    match command {
        StubCommand::Path => {
            println!("{}", resolve_stub()?.display());
            Ok(())
        }
        StubCommand::Launch {
            script,
            example,
            config,
            stub,
            command,
        } => {
            let options = launch::LaunchOptions {
                script,
                example,
                config,
                stub,
            };
            launch::launch(options, &command)
        }
        StubCommand::AddGame {
            game,
            script,
            example,
            in_game_folder,
            config,
        } => {
            let options = launch::LaunchOptions {
                script,
                example,
                config,
                stub: None,
            };
            add_game::add_game(&game, &options, in_game_folder)
        }
        StubCommand::Examples => examples::print(),
        StubCommand::LaunchOptions {
            game,
            config,
            variables,
        } => launch_options::print(game.as_deref(), config.as_deref(), variables),
        StubCommand::Inject {
            script,
            pid,
            name,
            stub,
            manual,
        } => inject::inject(&script, pid, name.as_deref(), stub, manual),
        StubCommand::GenerateProxy {
            real,
            out,
            forward_to,
            stub,
        } => proxy::generate_proxy(&real, &out, forward_to.as_deref(), stub.as_deref()),
        StubCommand::AddNeeded { real, out, stub } => {
            proxy::add_needed(&real, &out, stub.as_deref())
        }
    }
}

/// [`resolve_library`] for the stub of this platform.
fn resolve_stub() -> Result<PathBuf> {
    resolve_library(STUB_SONAME)
}

/// Locate the stub library `file_name`: next to the `xur` executable (covers a dev build,
/// where the stub sits beside `xur` in `target/<profile>/`), then common system
/// library directories, then `LD_LIBRARY_PATH`.
fn resolve_library(file_name: &str) -> Result<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(file_name));
    }
    for base in SYSTEM_LIBRARY_DIRECTORIES {
        candidates.push(Path::new(base).join(file_name));
    }
    if let Some(paths) = std::env::var_os("LD_LIBRARY_PATH") {
        for dir in std::env::split_paths(&paths) {
            candidates.push(dir.join(file_name));
        }
    }

    if let Some(found) = candidates.iter().find(|p| p.is_file()) {
        return Ok(found.clone());
    }
    bail!(
        "could not find {file_name}; build it with `cargo build -p xur-stub` \
         or pass --stub <path>\nlooked in:\n{}",
        candidates
            .iter()
            .map(|p| format!("  {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n")
    )
}
