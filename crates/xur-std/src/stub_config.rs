//! `xur-stub.toml`: which script the stub runs in which program.
//!
//! The stub reads it when it is loaded, and `xur stub launch` before it
//! starts a game, so both find it here.
//!
//! ```
//! use std::path::Path;
//! use xur_std::stub_config::StubConfig;
//!
//! let text = r#"
//!     [game.Megabonk]
//!     script = "megabonk/main.xur"
//!
//!     [game."Risk of Rain 2"]
//!     script = "ror2/main.xur"
//!     proxy_dll = "winhttp"
//!     enabled = false
//! "#;
//! let config = StubConfig::parse(Path::new("/mods/xur-stub.toml"), text).unwrap();
//!
//! let game = config.game_of(Path::new("/games/Megabonk.x86_64")).unwrap();
//! assert_eq!(game.script, Path::new("/mods/megabonk/main.xur"));
//! assert!(!config.game_of(Path::new("Risk of Rain 2.exe")).unwrap().enabled);
//! ```

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::stub_install::LOG_VARIABLE;

/// The file name of a stub config, in a game's folder and in the user's
/// config directory.
pub const CONFIG_FILE_NAME: &str = "xur-stub.toml";

/// The environment variable naming a config to read in place of the
/// [central one](central_config_path).
pub const CONFIG_PATH_VARIABLE: &str = "XUR_STUB_CONFIG";

/// A stub config, its paths made absolute.
#[derive(Debug, Clone, PartialEq)]
pub struct StubConfig {
    /// The file it was read from.
    pub path: PathBuf,
    /// The games it lists, by name.
    pub games: Vec<Game>,
    /// The stub libraries to use in place of the installed ones.
    pub stub: StubLibraries,
    /// Whether the stub writes its log file, where the config says:
    /// `log` in `[stub]`.
    pub log: Option<bool>,
}

/// What to run in one program.
#[derive(Debug, Clone, PartialEq)]
pub struct Game {
    /// The program's file name, as the config gives it.
    pub name: String,
    /// The script file or directory to run.
    pub script: PathBuf,
    /// The library a proxy DLL stands in for, such as `winhttp`, without
    /// `.dll`: `xur stub launch` installs one in the game's folder.
    pub proxy_dll: Option<String>,
    /// Whether anything is to run at all.
    pub enabled: bool,
}

/// The stub libraries a config names.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StubLibraries {
    /// For native Linux games.
    pub linux: Option<PathBuf>,
    /// For Windows games, run by Proton.
    pub windows: Option<PathBuf>,
}

/// The file as it is written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    game: BTreeMap<String, GameTable>,
    #[serde(default)]
    stub: StubTable,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GameTable {
    script: String,
    proxy_dll: Option<String>,
    #[serde(default = "yes")]
    enabled: bool,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct StubTable {
    log: Option<bool>,
    linux: Option<String>,
    windows: Option<String>,
}

fn yes() -> bool {
    true
}

impl StubConfig {
    /// Reads the config `path`.
    pub fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        Self::parse(path, &text)
    }

    /// The config `text`, read from `path`: relative paths in it start at
    /// that file's directory.
    pub fn parse(path: &Path, text: &str) -> Result<Self, String> {
        let file: ConfigFile = toml::from_str(text)
            .map_err(|error| format!("{}: {}", path.display(), error.to_string().trim_end()))?;
        let directory = path.parent().unwrap_or(Path::new(""));
        let absolute = |written: String| {
            absolute_path(directory, &written)
                .map_err(|error| format!("{}: {error}", path.display()))
        };
        let games = file
            .game
            .into_iter()
            .map(|(name, game)| {
                Ok(Game {
                    script: absolute(game.script)?,
                    proxy_dll: game
                        .proxy_dll
                        .map(|library| library_name(&library))
                        .transpose()
                        .map_err(|error| format!("{}: game.{name}: {error}", path.display()))?,
                    enabled: game.enabled,
                    name,
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self {
            path: path.to_owned(),
            games,
            stub: StubLibraries {
                linux: file.stub.linux.map(absolute).transpose()?,
                windows: file.stub.windows.map(absolute).transpose()?,
            },
            log: file.stub.log,
        })
    }

    /// The entry for `program`, an executable or the name of one.
    pub fn game_of(&self, program: &Path) -> Option<&Game> {
        self.games.iter().find(|game| names(&game.name, program))
    }
}

/// `written` as an absolute path: `~` is the home directory, and a relative
/// path starts at `directory`.
fn absolute_path(directory: &Path, written: &str) -> Result<PathBuf, String> {
    let in_home = match written.strip_prefix('~') {
        Some("") => Some(""),
        Some(rest) => rest.strip_prefix(['/', '\\']),
        None => None,
    };
    match in_home {
        Some(rest) => std::env::home_dir()
            .map(|home| home.join(rest))
            .ok_or_else(|| format!("`{written}`: there is no home directory")),
        None => Ok(directory.join(written)),
    }
}

/// The name of a DLL without `.dll`, which must not lead to another folder.
fn library_name(written: &str) -> Result<String, String> {
    let name = without_extension(written, &[".dll"]);
    if name.is_empty() || name.contains(['/', '\\', ':', ';', ',', '=']) {
        return Err(format!(
            "proxy_dll `{written}` is not a library's name, such as `winhttp`"
        ));
    }
    Ok(name.to_owned())
}

/// Whether `name` is the file name of `program`. Case and an executable's
/// extension don't matter, on either side.
pub fn names(name: &str, program: &Path) -> bool {
    let name = without_extension(name, PROGRAM_EXTENSIONS);
    !name.is_empty() && name.eq_ignore_ascii_case(program_name(program))
}

/// The endings of an executable's file name that its name in a config can do
/// without.
const PROGRAM_EXTENSIONS: &[&str] = &[".exe", ".x86_64", ".x86"];

/// The name to list `program`, an executable, by: its file name without an
/// executable's extension. Empty if it isn't UTF-8.
///
/// ```
/// use std::path::Path;
/// use xur_std::stub_config::program_name;
///
/// assert_eq!(program_name(Path::new("/games/Megabonk.x86_64")), "Megabonk");
/// ```
pub fn program_name(program: &Path) -> &str {
    let file_name = program.file_name().and_then(OsStr::to_str).unwrap_or("");
    without_extension(file_name, PROGRAM_EXTENSIONS)
}

/// `file_name` without the first of `extensions` it ends in, in any case.
fn without_extension<'a>(file_name: &'a str, extensions: &[&str]) -> &'a str {
    extensions
        .iter()
        .find_map(|extension| {
            let end = file_name.len().checked_sub(extension.len())?;
            let ending = file_name.get(end..)?;
            ending
                .eq_ignore_ascii_case(extension)
                .then(|| &file_name[..end])
        })
        .unwrap_or(file_name)
}

/// Where the user's central config is, whether or not there is one:
/// `xur/xur-stub.toml` in `~/.config` (or `XDG_CONFIG_HOME`), and on Windows
/// in `%APPDATA%`.
pub fn central_config_path() -> Option<PathBuf> {
    let variable = if cfg!(windows) {
        "APPDATA"
    } else {
        "XDG_CONFIG_HOME"
    };
    let directory = std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|directory| directory.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(".config")))?;
    Some(directory.join("xur").join(CONFIG_FILE_NAME))
}

/// What the configs say about a program.
#[derive(Debug, Clone, PartialEq)]
pub enum Lookup {
    /// It is listed, in the config `config`.
    Listed {
        /// The program's entry, which may be turned off.
        game: Game,
        /// The config that lists it.
        config: StubConfig,
    },
    /// None of these configs lists it.
    NotListed(Vec<StubConfig>),
}

/// The configs that count for `program`, an executable's path, the first
/// one first: the one in its folder, and then `config`, or the central one
/// where that isn't given. One that isn't there is left out, unless it was
/// given.
fn configs_for(program: &Path, config: Option<&Path>) -> impl Iterator<Item = PathBuf> {
    let in_folder = program
        .parent()
        .map(|folder| folder.join(CONFIG_FILE_NAME))
        .filter(|path| path.is_file());
    let central = match config {
        Some(config) => Some(config.to_owned()),
        None => central_config_path().filter(|path| path.is_file()),
    };
    in_folder.into_iter().chain(central)
}

/// Whether the stub in `program` writes its log file: as [`LOG_VARIABLE`]
/// says, or else the first config with a `log` (`config` is as for
/// [`find_game`]), or else yes. A config that can't be read counts as a yes,
/// so that the log can say what is wrong with it.
pub fn log_enabled(program: &Path, config: Option<&Path>) -> bool {
    match std::env::var_os(LOG_VARIABLE) {
        Some(value) => value != "0",
        None => log_configured(program, config),
    }
}

fn log_configured(program: &Path, config: Option<&Path>) -> bool {
    configs_for(program, config)
        .find_map(|path| StubConfig::read(&path).map_or(Some(true), |config| config.log))
        .unwrap_or(true)
}

/// Looks `program`, an executable's path, up in the config in its folder and
/// then in `config`, or the central one where that isn't given. A config
/// that isn't there is passed over, unless it was given.
pub fn find_game(program: &Path, config: Option<&Path>) -> Result<Lookup, String> {
    let mut read = Vec::new();
    for path in configs_for(program, config) {
        let config = StubConfig::read(&path)?;
        if let Some(game) = config.game_of(program) {
            let game = game.clone();
            return Ok(Lookup::Listed { game, config });
        }
        read.push(config);
    }
    Ok(Lookup::NotListed(read))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<StubConfig, String> {
        StubConfig::parse(Path::new("/mods/xur-stub.toml"), text)
    }

    #[test]
    fn paths_start_at_the_config_or_at_home() {
        let config = parse(
            "[game.a]\nscript = '~/a.xur'\n[game.b]\nscript = 'b/main.xur'\n\
             [game.c]\nscript = '/c'\n[stub]\nlinux = 'libxur_stub.so'",
        )
        .unwrap();
        let home = std::env::home_dir().unwrap();
        let scripts: Vec<_> = config.games.iter().map(|game| &game.script).collect();
        assert_eq!(
            scripts,
            [
                &home.join("a.xur"),
                Path::new("/mods/b/main.xur"),
                Path::new("/c")
            ]
        );
        let linux = config.stub.linux.unwrap();
        assert_eq!(linux, Path::new("/mods/libxur_stub.so"));
        assert_eq!(config.stub.windows, None);
    }

    #[test]
    fn a_game_is_on_unless_turned_off_and_an_empty_config_lists_none() {
        let config =
            parse("[game.a]\nscript = 'a'\n[game.b]\nscript = 'b'\nenabled = false").unwrap();
        let enabled: Vec<_> = config.games.iter().map(|game| game.enabled).collect();
        assert_eq!(enabled, [true, false]);
        assert_eq!(parse("").unwrap().games, []);
    }

    #[test]
    fn a_mistake_is_shown_where_it_is() {
        for (text, said) in [
            ("[game.a]\nscrpt = 'a'", "unknown field `scrpt`"),
            ("[game.a]", "missing field `script`"),
            (
                "[game.a]\nscript = 'a'\nenabled = 'no'",
                "line 3, column 11",
            ),
            (
                "[game.a]\nscript = 'a'\nproxy_dll = '../x.dll'",
                "game.a: proxy_dll `../x.dll`",
            ),
        ] {
            let error = parse(text).unwrap_err();
            assert!(error.starts_with("/mods/xur-stub.toml: "), "{error}");
            assert!(error.contains(said), "{error}");
        }
    }

    #[test]
    fn a_program_is_named_by_its_file_name() {
        for (name, program) in [
            ("Megabonk", "/games/Megabonk.x86_64"),
            ("risk of rain 2", "/games/Risk of Rain 2.exe"),
            ("Game.EXE", "game"),
        ] {
            assert!(names(name, Path::new(program)), "{name} {program}");
        }
        for (name, program) in [
            ("Mega", "/games/Megabonk"),
            ("", "/games/.exe"),
            ("games", "/games/x"),
            ("x", "/"),
        ] {
            assert!(!names(name, Path::new(program)), "{name} {program}");
        }
        let config = parse("[game.a]\nscript = 'a'\nproxy_dll = 'WinHttp.DLL'").unwrap();
        assert_eq!(config.games[0].proxy_dll.as_deref(), Some("WinHttp"));
    }

    #[test]
    fn the_log_is_on_unless_the_first_config_that_says_turns_it_off() {
        let folder = std::env::temp_dir().join(format!("xur-log-config-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let given = folder.join("given.toml");
        let enabled = |own: &str, config: &str| {
            std::fs::write(folder.join(CONFIG_FILE_NAME), own).unwrap();
            std::fs::write(&given, config).unwrap();
            log_configured(&folder.join("game"), Some(&given))
        };
        assert!(enabled("", ""));
        assert!(!enabled("", "[stub]\nlog = false"));
        assert!(!enabled("[game.game]\nscript = 'a'", "[stub]\nlog = false"));
        assert!(enabled("[stub]\nlog = true", "[stub]\nlog = false"));
        assert!(!enabled("[stub]\nlog = false", ""));
        assert!(enabled("", "[stub]\nlog = 'no'"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_games_folder_comes_before_the_config_given() {
        let folder = std::env::temp_dir().join(format!("xur-find-game-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let given = folder.join("given.toml");
        std::fs::write(
            &given,
            "[game.a]\nscript = 'given'\n[game.b]\nscript = 'given'",
        )
        .unwrap();
        std::fs::write(
            folder.join(CONFIG_FILE_NAME),
            "[game.a]\nscript = 'own'\nenabled = false",
        )
        .unwrap();
        let script = |program: &str| match find_game(&folder.join(program), Some(&given)).unwrap() {
            Lookup::Listed { game, .. } => {
                let name = game.script.file_name().unwrap().to_str().unwrap();
                format!("{name} {}", game.enabled)
            }
            Lookup::NotListed(read) => format!("{} read", read.len()),
        };
        assert_eq!(script("a"), "own false");
        assert_eq!(script("b"), "given true");
        assert_eq!(script("c"), "2 read");
        let missing = find_game(&folder.join("b"), Some(&folder.join("none.toml")));
        assert!(missing.unwrap_err().contains("none.toml"));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
