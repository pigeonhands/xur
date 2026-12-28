//! Which scripts the stub runs in the program it was loaded into.

use std::path::{Path, PathBuf};

use xur_std::stub_config::{
    CONFIG_FILE_NAME, CONFIG_PATH_VARIABLE, Lookup, StubConfig, find_game, log_enabled,
};
use xur_std::stub_install::SCRIPT_PATH_VARIABLE;

/// What the stub is to do in this program.
#[derive(Debug, PartialEq)]
pub(crate) enum ScriptSource {
    /// Run the scripts at this path.
    Run(PathBuf),
    /// Run nothing, for this reason: no source names this program, or one
    /// turns it off.
    Nothing(String),
}

/// The scripts of this program: those `XUR_STUB_PATH` names, those a config
/// lists, or those the program's own directory gives. An error is a source
/// that is there but can't be used.
pub(crate) fn script_source() -> Result<ScriptSource, String> {
    if let Some(path) = std::env::var_os(SCRIPT_PATH_VARIABLE) {
        let path = PathBuf::from(path);
        return existing(path, SCRIPT_PATH_VARIABLE).map(ScriptSource::Run);
    }
    let program = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    source_for(&program, given_config().as_deref())
}

/// Whether this program's configs have the stub write its log file. They
/// count whatever names the script.
pub(crate) fn writes_log() -> bool {
    let program = std::env::current_exe().unwrap_or_default();
    log_enabled(&program, given_config().as_deref())
}

/// The config that takes the central one's place, if one is named.
fn given_config() -> Option<PathBuf> {
    std::env::var_os(CONFIG_PATH_VARIABLE).map(PathBuf::from)
}

/// The scripts of `program`, by the config in its directory, the one at
/// `config` (or the central one) or its directory.
fn source_for(program: &Path, config: Option<&Path>) -> Result<ScriptSource, String> {
    let name = program.file_name().unwrap_or_default().display();
    let read = match find_game(program, config)? {
        Lookup::Listed { game, config } if !game.enabled => {
            return Ok(ScriptSource::Nothing(format!(
                "{name}: turned off in {}",
                config.path.display()
            )));
        }
        Lookup::Listed { game, config } => {
            let named_by = format!("game.{} in {}", game.name, config.path.display());
            return existing(game.script, &named_by).map(ScriptSource::Run);
        }
        Lookup::NotListed(read) => read,
    };
    let directory = program.parent().ok_or("cannot determine exe directory")?;
    if let Some(path) = scripts_in(directory)? {
        return Ok(ScriptSource::Run(path));
    }
    Ok(ScriptSource::Nothing(if read.is_empty() {
        format!(
            "{name}: no scripts: list it in {CONFIG_FILE_NAME}, set {SCRIPT_PATH_VARIABLE}, \
             or add a `xur-script` file or a `xur` directory to {}",
            directory.display()
        )
    } else {
        format!("{name}: no entry in {}", paths(&read))
    }))
}

fn paths(configs: &[StubConfig]) -> String {
    let paths: Vec<_> = configs
        .iter()
        .map(|config| config.path.display().to_string())
        .collect();
    paths.join(" or ")
}

/// `path`, if there is something at it; `named_by` is what gave it.
fn existing(path: PathBuf, named_by: &str) -> Result<PathBuf, String> {
    if path.is_dir() || path.is_file() {
        return Ok(path);
    }
    Err(format!("{named_by}={}: not found", path.display()))
}

/// The scripts the host's directory `dir` gives, if any. In order:
///
/// 1. A `xur-script` pointer file — its (trimmed) contents is a path to the
///    real script or directory, absolute or relative to `dir`. This lets an
///    injected stub run a script elsewhere (e.g. a repo checkout) without
///    setting an environment variable, which is awkward through a launcher.
/// 2. A `xur/` directory in it.
pub(crate) fn scripts_in(dir: &Path) -> Result<Option<PathBuf>, String> {
    let pointer = dir.join("xur-script");
    if pointer.is_file() {
        let contents = std::fs::read_to_string(&pointer)
            .map_err(|e| format!("reading {}: {e}", pointer.display()))?;
        let target = contents.trim();
        if target.is_empty() {
            return Err(format!("{}: empty pointer file", pointer.display()));
        }
        let p = PathBuf::from(target);
        let p = if p.is_absolute() { p } else { dir.join(p) };
        if p.is_dir() || p.is_file() {
            return Ok(Some(p));
        }
        return Err(format!(
            "{} points at {}: not found",
            pointer.display(),
            p.display()
        ));
    }

    Ok(Some(dir.join("xur")).filter(|scripts| scripts.is_dir()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_config_lists_the_example_scripts() {
        let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("example");
        let config = StubConfig::read(&examples.join(CONFIG_FILE_NAME)).unwrap();
        assert_eq!(config.games.len(), 3);
        for game in &config.games {
            assert!(game.script.is_file(), "{}", game.script.display());
        }
    }

    #[test]
    fn the_config_comes_before_the_programs_directory() {
        let folder = std::env::temp_dir().join(format!("xur-source-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("mod")).unwrap();
        let config = folder.join("central.toml");
        std::fs::write(
            &config,
            "[game.on]\nscript = 'mod'\n[game.off]\nscript = 'mod'\nenabled = false\n\
             [game.lost]\nscript = 'gone.xur'",
        )
        .unwrap();
        let source = |program: &str| source_for(&folder.join(program), Some(&config));
        let nothing = |program: &str| match source(program).unwrap() {
            ScriptSource::Nothing(reason) => reason,
            run => panic!("{run:?}"),
        };
        let run = |path: &str| Ok(ScriptSource::Run(folder.join(path)));

        assert_eq!(source("on"), run("mod"));
        assert!(nothing("off").contains("off: turned off in"));
        assert!(nothing("other").contains("other: no entry in"));
        let lost = source("lost").unwrap_err();
        assert!(
            lost.contains("game.lost in") && lost.contains("not found"),
            "{lost}"
        );

        // The directory's own scripts are for a program no config lists.
        std::fs::create_dir_all(folder.join("xur")).unwrap();
        assert_eq!(source("other"), run("xur"));
        assert_eq!(source("on"), run("mod"));
        nothing("off");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
