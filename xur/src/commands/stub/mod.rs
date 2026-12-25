//! `xur stub`: gets the stub, and with it a script, into another process.

mod inject;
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

/// Locate `libxur_stub.so`: next to the `xur` executable (covers a dev build,
/// where the stub sits beside `xur` in `target/<profile>/`), then common system
/// library directories, then `LD_LIBRARY_PATH`.
fn resolve_stub() -> Result<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(STUB_SONAME));
    }
    for base in SYSTEM_LIBRARY_DIRECTORIES {
        candidates.push(Path::new(base).join(STUB_SONAME));
    }
    if let Some(paths) = std::env::var_os("LD_LIBRARY_PATH") {
        for dir in std::env::split_paths(&paths) {
            candidates.push(dir.join(STUB_SONAME));
        }
    }

    if let Some(found) = candidates.iter().find(|p| p.is_file()) {
        return Ok(found.clone());
    }
    bail!(
        "could not find {STUB_SONAME}; build it with `cargo build -p xur-stub` \
         or pass --stub <path>\nlooked in:\n{}",
        candidates
            .iter()
            .map(|p| format!("  {}", p.display()))
            .collect::<Vec<_>>()
            .join("\n")
    )
}
