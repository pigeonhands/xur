//! `xur stub add-game`: lists a game in a stub config, so that nothing has to
//! be looked up by hand: the name of its executable, the keys, and for a
//! Windows game a DLL to load the stub through.

mod config_entry;
mod game_program;
mod steam_library;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use xur_std::stub_config::{
    CONFIG_FILE_NAME, StubConfig, central_config_path, log_enabled, program_name,
};
use xur_std::stub_install::{ELF_LIBRARY_FILE_NAME, PE_LIBRARY_FILE_NAME};

use super::launch::{LaunchOptions, read_config, stub_library};
use super::launch_options::launch_line;
use config_entry::{ConfigScope, GameEntry, ProxySetting};
use game_program::{GameProgram, Platform};

/// Lists `game`, a path or the name Steam shows, in the config `options` name, or in one in the game's own
/// folder, and prints the launch options to start it with.
pub(super) fn add_game(game: &Path, options: &LaunchOptions, in_game_folder: bool) -> Result<()> {
    // A path that leads nowhere is not a name.
    let is_name = !game.exists() && game.components().count() == 1;
    let program = match game.to_str() {
        Some(name) if is_name => GameProgram::find(&steam_library::game_folder(name)?)?,
        Some(_) | None => GameProgram::find(game)?,
    };
    let folder = program.folder()?;
    let own_config = folder.join(CONFIG_FILE_NAME);
    let config = match &options.config {
        _ if in_game_folder => own_config.clone(),
        Some(config) => std::path::absolute(config)?,
        None => central_config_path().context("there is no home directory for a config")?,
    };
    // The one in the game's folder comes first, so an entry elsewhere would
    // not count.
    for config in [&own_config, &config] {
        refuse_if_listed(config, &program.path)?;
    }

    let (script, starter) = script_for(&program, options, &config, in_game_folder)?;
    let proxy = match &program.platform {
        Platform::Linux => ProxySetting::NotNeeded,
        Platform::Windows { proxy_dll } => match proxy_dll {
            Some(library) => ProxySetting::Library(library.clone()),
            None => ProxySetting::Unknown,
        },
    };
    let entry = GameEntry {
        name: entry_name(&program),
        script,
        proxy,
    };
    let scope = if in_game_folder {
        ConfigScope::OneGame
    } else {
        ConfigScope::EveryGame
    };
    let addition = entry.addition_to(&config, scope)?;
    if let Some(starter) = &starter {
        let log_file = log_enabled(
            &program.path,
            options.config.as_deref().filter(|path| path.is_file()),
        );
        config_entry::write_starter_script(starter, &entry.name, log_file)?;
    }
    addition.write()?;

    eprintln!("added {} to {}", entry.table(), config.display());
    if let Some(starter) = &starter {
        eprintln!("wrote {}, a script to start from", starter.display());
    }
    print_notes(&program, &entry, options, &config, in_game_folder)?;
    eprintln!("\nlaunch options for Steam:");
    println!("{}", launch_line(options.config.as_deref())?);
    Ok(())
}

/// The name to list `program` by. It keeps `.exe` where nothing else in the
/// entry shows that the game is a Windows one.
fn entry_name(program: &GameProgram) -> String {
    let name = match program.platform {
        Platform::Windows { proxy_dll: None } => program.path.file_name().and_then(|n| n.to_str()),
        Platform::Windows { .. } | Platform::Linux => Some(program_name(&program.path)),
    };
    name.unwrap_or_default().to_owned()
}

/// An error if the config at `config` lists `program` already, or can't be
/// read. There may be no such file.
fn refuse_if_listed(config: &Path, program: &Path) -> Result<()> {
    if !config.is_file() {
        return Ok(());
    }
    let read = StubConfig::read(config).map_err(|error| anyhow!(error))?;
    if let Some(game) = read.game_of(program) {
        bail!(
            "{} lists it already, as `{}` with the script {}: change it there",
            config.display(),
            game.name,
            game.script.display()
        );
    }
    Ok(())
}

/// The `script` to write in `config` for `program`, and the file to make for
/// it if there is none yet. A script of the user's own is named by its full
/// path, one made here by its path from the config.
fn script_for(
    program: &GameProgram,
    options: &LaunchOptions,
    config: &Path,
    in_game_folder: bool,
) -> Result<(PathBuf, Option<PathBuf>)> {
    if let Some(script) = options.script()? {
        return Ok((script, None));
    }
    let directory = config.parent().context("the config has no folder")?;
    let scripts = if in_game_folder {
        PathBuf::from("xur")
    } else {
        PathBuf::from(program_name(&program.path))
    };
    // A folder of scripts the stub runs already.
    if in_game_folder && directory.join(&scripts).is_dir() {
        return Ok((scripts, None));
    }
    let script = scripts.join("main.xur");
    let file = directory.join(&script);
    let starter = (!file.exists()).then_some(file);
    Ok((script, starter))
}

/// Says what else there is to know or to do.
fn print_notes(
    program: &GameProgram,
    entry: &GameEntry,
    options: &LaunchOptions,
    config: &Path,
    in_game_folder: bool,
) -> Result<()> {
    let folder = program.folder()?;
    // The stub looks at these last.
    for unused in ["xur-script", "xur"].map(|name| folder.join(name)) {
        let is_used = in_game_folder && config.with_file_name(&entry.script).starts_with(&unused);
        if unused.exists() && !is_used {
            eprintln!("note: the entry is used in place of {}", unused.display());
        }
    }
    if matches!(entry.proxy, ProxySetting::Unknown) {
        eprintln!(
            "note: found no DLL to load the stub through: set `proxy_dll` to one the game loads"
        );
    }
    let listing = StubConfig::read(config).map_err(|error| anyhow!(error))?;
    let (configured, library, key) = match program.platform {
        // For a native game `launch` reads the user's config only.
        Platform::Linux => {
            let config = read_config(options.config.as_deref())?;
            let configured = config.and_then(|config| config.stub.linux);
            (configured, ELF_LIBRARY_FILE_NAME, "linux")
        }
        Platform::Windows { .. } => (listing.stub.windows, PE_LIBRARY_FILE_NAME, "windows"),
    };
    if stub_library(configured, library).is_err() {
        eprintln!("note: there is no {library} yet: say where it is with `{key}` in `[stub]`");
    }
    Ok(())
}
