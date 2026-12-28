//! `xur stub launch`: starts a game with the stub in it.
//!
//! Meant for a game launcher's options, where a mistake must not keep the
//! game from starting: whatever goes wrong before the game is run is
//! reported, and the game starts without the stub.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

use xur_std::stub_config::{CONFIG_PATH_VARIABLE, StubConfig, central_config_path, log_enabled};
use xur_std::stub_install::{ELF_LIBRARY_FILE_NAME, LOG_FILE_PATH, SCRIPT_PATH_VARIABLE};

use super::{examples, proton, resolve_library};

/// What `xur stub launch` was asked for, besides the game's command.
#[derive(Default)]
pub(super) struct LaunchOptions {
    /// The script to run, whatever the configs say.
    pub(super) script: Option<PathBuf>,
    /// The example to run, likewise.
    pub(super) example: Option<String>,
    /// The config to read in place of the central one.
    pub(super) config: Option<PathBuf>,
    /// The stub library to load.
    pub(super) stub: Option<PathBuf>,
}

impl LaunchOptions {
    /// The script the options themselves name, as an absolute path.
    pub(super) fn script(&self) -> Result<Option<PathBuf>> {
        match (&self.script, &self.example) {
            (Some(script), _) => script_path(script).map(Some),
            (None, Some(example)) => examples::script(example).map(Some),
            (None, None) => Ok(None),
        }
    }
}

/// Runs `command`, a program and its arguments, with the stub in it. Returns
/// only if it can't be started.
pub(super) fn launch(options: LaunchOptions, command: &[OsString]) -> Result<()> {
    let (program, arguments) = command
        .split_first()
        .ok_or_else(|| anyhow!("no command to launch"))?;
    let mut game = Command::new(program);
    game.args(arguments);
    let windows_game = proton::windows_game(command);
    let log_file = log_enabled(
        windows_game.unwrap_or(Path::new(program)),
        options.config.as_deref(),
    );
    let variables = match windows_game {
        Some(windows_game) => proton::variables(&options, windows_game, command, log_file),
        None => native_variables(&options),
    };
    match variables {
        Ok(variables) => {
            game.envs(variables);
        }
        Err(error) => report(
            &format!("{error:#}; starting the game without the stub"),
            log_file,
        ),
    }
    Err(run(game)).with_context(|| format!("starting {}", program.display()))
}

/// Becomes `game`, so that what started `xur` has the game as its own
/// process. Returns the error if there is one.
#[cfg(unix)]
fn run(mut game: Command) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    game.exec()
}

#[cfg(not(unix))]
fn run(_game: Command) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "`xur stub launch` works on Linux only; use a proxy DLL (`xur stub generate-proxy`)",
    )
}

/// Says `message` on standard error and, unless it is turned off, in the
/// stub's `log_file`: a launcher shows neither, but the log is where one looks
/// when nothing ran.
pub(super) fn report(message: &str, log_file: bool) {
    eprintln!("xur stub launch: {message}");
    if !log_file {
        return;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(LOG_FILE_PATH);
    if let Ok(mut log) = log {
        let _ = writeln!(log, "[xur stub launch] {message}");
    }
}

/// The environment variables that load the stub into a native game and tell
/// it what to run.
fn native_variables(options: &LaunchOptions) -> Result<Vec<(&'static str, OsString)>> {
    let config = read_config(options.config.as_deref())?;
    let given = options.stub.clone();
    let configured = config.as_ref().and_then(|config| config.stub.linux.clone());
    let stub = stub_library(given.or(configured), ELF_LIBRARY_FILE_NAME)?;
    let mut variables = vec![(
        "LD_PRELOAD",
        with_preloaded(std::env::var_os("LD_PRELOAD"), &stub)?,
    )];
    if let Some(script) = options.script()? {
        variables.push((SCRIPT_PATH_VARIABLE, script.into()));
    }
    if let (Some(_), Some(config)) = (&options.config, &config) {
        variables.push((CONFIG_PATH_VARIABLE, config.path.clone().into()));
    }
    Ok(variables)
}

/// The config at `given`, or the user's central one if there is one.
pub(super) fn read_config(given: Option<&Path>) -> Result<Option<StubConfig>> {
    let path = match given {
        // Absolute, as the game may be started from another directory.
        Some(path) => Some(std::path::absolute(path)?),
        None => central_config_path().filter(|path| path.is_file()),
    };
    path.map(|path| StubConfig::read(&path).map_err(|error| anyhow!(error)))
        .transpose()
}

/// `script` as an absolute path to something that is there.
pub(super) fn script_path(script: &Path) -> Result<PathBuf> {
    script
        .canonicalize()
        .with_context(|| format!("script {}", script.display()))
}

/// The stub library at `given`, or the installed one of the name `file_name`.
pub(super) fn stub_library(given: Option<PathBuf>, file_name: &str) -> Result<PathBuf> {
    match given {
        Some(library) => library
            .canonicalize()
            .with_context(|| format!("stub {}", library.display())),
        None => resolve_library(file_name),
    }
}

/// The value of `LD_PRELOAD` with `library` after what is `already` in it,
/// such as the overlay a launcher adds.
fn with_preloaded(already: Option<OsString>, library: &Path) -> Result<OsString> {
    // The loader splits the list at both, and has no way to quote them.
    if library.to_string_lossy().contains([' ', ':']) {
        bail!(
            "{} has a space or a colon in its path, which LD_PRELOAD can't hold",
            library.display()
        );
    }
    let mut list = already.unwrap_or_default();
    if !list.is_empty() {
        list.push(OsStr::new(":"));
    }
    list.push(library);
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_is_added_to_what_is_preloaded_already() {
        let stub = Path::new("/lib/libxur_stub.so");
        let list = |already: Option<&str>| with_preloaded(already.map(Into::into), stub).unwrap();
        assert_eq!(list(None), "/lib/libxur_stub.so");
        assert_eq!(list(Some("")), "/lib/libxur_stub.so");
        assert_eq!(
            list(Some("/a/32.so:/a/64.so")),
            "/a/32.so:/a/64.so:/lib/libxur_stub.so"
        );
        assert!(with_preloaded(None, Path::new("/my mods/libxur_stub.so")).is_err());
    }
}
