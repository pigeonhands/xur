//! `xur stub launch-options`: the line to give a game launcher.

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};

use xur_std::stub_config::{CONFIG_FILE_NAME, Game, StubConfig, central_config_path, names};
use xur_std::stub_install::{ELF_LIBRARY_FILE_NAME, LOG_VARIABLE, SCRIPT_PATH_VARIABLE};

use super::launch::{read_config, stub_library};

/// What Steam puts the game's own command in place of.
const STEAM_COMMAND: &str = "%command%";

/// Prints the launch options of `game`, or of every game listed: the line
/// with `xur stub launch`, or with `as_variables` the environment variables
/// that do without it.
pub(super) fn print(game: Option<&str>, config: Option<&Path>, as_variables: bool) -> Result<()> {
    let read = read_config(config)?;
    let line = launch_line(config)?;
    if game.is_none() && !as_variables {
        // The same for each of them, listed or not.
        println!("{line}");
        return Ok(());
    }
    let read = read.ok_or_else(|| {
        let path = central_config_path().unwrap_or_else(|| PathBuf::from(CONFIG_FILE_NAME));
        anyhow!("no games are listed: there is no {}", path.display())
    })?;
    let listed = match game {
        Some(name) => vec![entry(&read, name)?],
        None => read.games.iter().collect(),
    };
    for entry in listed {
        if !entry.enabled {
            eprintln!("note: {} is turned off (`enabled = false`)", entry.name);
        }
        if !entry.script.exists() {
            eprintln!(
                "note: {}: its script {} is not there",
                entry.name,
                entry.script.display()
            );
        }
        if game.is_none() {
            println!("# {}", entry.name);
        }
        if as_variables {
            println!("{}", variables_line(entry, &read)?);
        } else {
            println!("{line}");
        }
    }
    Ok(())
}

/// The entry `config` has for `name`.
fn entry<'a>(config: &'a StubConfig, name: &str) -> Result<&'a Game> {
    let found = config
        .games
        .iter()
        .find(|game| names(&game.name, Path::new(name)));
    found.ok_or_else(|| {
        let listed: Vec<_> = config.games.iter().map(|game| game.name.as_str()).collect();
        anyhow!(
            "{name} is not in {}, which lists: {}",
            config.path.display(),
            listed.join(", ")
        )
    })
}

/// The line that has `xur` do it. It names this `xur` by its path unless a
/// launcher finds it as `xur`.
pub(super) fn launch_line(config: Option<&Path>) -> Result<String> {
    let this = std::env::current_exe()?;
    let on_path = std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .map(|directory| directory.join("xur"))
            .find(|xur| xur.is_file())
            .and_then(|xur| xur.canonicalize().ok())
            .is_some_and(|xur| Some(xur) == this.canonicalize().ok())
    });
    let xur = if on_path {
        "xur".to_owned()
    } else {
        quoted(&this.to_string_lossy())
    };
    let config = match config {
        Some(config) => {
            let config = std::path::absolute(config)?;
            format!(" --config {}", quoted(&config.to_string_lossy()))
        }
        None => String::new(),
    };
    Ok(format!("{xur} stub launch{config} -- {STEAM_COMMAND}"))
}

/// The variables that load the stub into `game` and name its script.
fn variables_line(game: &Game, config: &StubConfig) -> Result<String> {
    let script = game.script.to_string_lossy();
    let windows = game.proxy_dll.is_some() || game.name.to_lowercase().ends_with(".exe");
    if !windows {
        let stub = stub_library(config.stub.linux.clone(), ELF_LIBRARY_FILE_NAME)?;
        // Added to what the launcher preloads, as `xur stub launch` does.
        return Ok(format!(
            "{SCRIPT_PATH_VARIABLE}={} LD_PRELOAD=\"$LD_PRELOAD\":{} {STEAM_COMMAND}",
            quoted(&script),
            quoted(&stub.to_string_lossy())
        ));
    }
    let Some(library) = &game.proxy_dll else {
        bail!(
            "{}: a Windows game needs a `proxy_dll` to load the stub",
            game.name
        );
    };
    // The stub finds a config of the game's own, but in Wine not the user's.
    let log = match config.log {
        Some(false) => format!("{LOG_VARIABLE}=0 "),
        Some(true) | None => String::new(),
    };
    Ok(format!(
        "{log}WINEDLLOVERRIDES={} {SCRIPT_PATH_VARIABLE}={} {STEAM_COMMAND}",
        quoted(&format!("{library}=n,b")),
        quoted(&format!("Z:{script}"))
    ))
}

/// `text` as one word of a shell's command line.
fn quoted(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+,:=~".contains(c);
    if !text.is_empty() && !text.starts_with('~') && text.chars().all(plain) {
        return text.to_owned();
    }
    let mut word = String::from("\"");
    for c in text.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            word.push('\\');
        }
        word.push(c);
    }
    word.push('"');
    word
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_is_quoted_where_a_shell_would_split_or_expand_it() {
        assert_eq!(quoted("/lib/libxur_stub.so"), "/lib/libxur_stub.so");
        assert_eq!(quoted("/my mods/$a.xur"), r#""/my mods/\$a.xur""#);
        assert_eq!(quoted(""), r#""""#);
    }

    #[test]
    fn a_game_has_the_variables_of_its_platform() {
        let stub = std::env::current_exe().unwrap();
        let text = format!(
            "[game.Native]\nscript = '/mods/a b.xur'\n\
             [game.Windows]\nscript = '/mods/w.xur'\nproxy_dll = 'winhttp'\n\
             [game.\"Bare.exe\"]\nscript = '/mods/w.xur'\n[stub]\nlinux = '{}'",
            stub.display()
        );
        let config = StubConfig::parse(Path::new("/c.toml"), &text).unwrap();
        let line = |name: &str| variables_line(entry(&config, name).unwrap(), &config);
        let stub = stub.canonicalize().unwrap();
        assert_eq!(
            line("native.x86_64").unwrap(),
            format!(
                "XUR_STUB_PATH=\"/mods/a b.xur\" LD_PRELOAD=\"$LD_PRELOAD\":{} %command%",
                quoted(&stub.to_string_lossy())
            )
        );
        assert_eq!(
            line("Windows").unwrap(),
            "WINEDLLOVERRIDES=winhttp=n,b XUR_STUB_PATH=Z:/mods/w.xur %command%"
        );
        let quiet = StubConfig {
            log: Some(false),
            ..config.clone()
        };
        let line_when_quiet = variables_line(entry(&quiet, "Windows").unwrap(), &quiet).unwrap();
        assert!(line_when_quiet.starts_with("XUR_STUB_LOG=0 WINEDLLOVERRIDES="));
        assert!(line("Bare").is_err());
        let unknown = entry(&config, "other").unwrap_err().to_string();
        assert!(
            unknown.contains("which lists: Bare.exe, Native, Windows"),
            "{unknown}"
        );
    }
}
