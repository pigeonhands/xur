//! What is written for a game: its entry in a config, and a script to start
//! from.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

use xur_std::stub_config::StubConfig;
use xur_std::stub_install::LOG_FILE_PATH;

/// Which games a new config is for.
#[derive(Clone, Copy)]
pub(super) enum ConfigScope {
    /// Any the user lists: it is their central config.
    EveryGame,
    /// The one whose folder it is in.
    OneGame,
}

/// What an entry says of `proxy_dll`.
pub(super) enum ProxySetting {
    /// Nothing: the game is not a Windows one.
    NotNeeded,
    /// The library to stand in for.
    Library(String),
    /// That it has to be set.
    Unknown,
}

/// A game to list.
pub(super) struct GameEntry {
    pub(super) name: String,
    /// The script, absolute or from the config's folder.
    pub(super) script: PathBuf,
    pub(super) proxy: ProxySetting,
}

/// Text to add to the end of a config, found to be right for it.
pub(super) struct Addition<'a> {
    config: &'a Path,
    text: String,
}

impl GameEntry {
    /// The name of its table, `game.Name`.
    pub(super) fn table(&self) -> String {
        let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        if !self.name.is_empty() && self.name.chars().all(bare) {
            return format!("game.{}", self.name);
        }
        format!("game.{}", quoted(&self.name))
    }

    fn text(&self) -> Result<String> {
        let script = self.script.to_str().ok_or_else(|| {
            anyhow!(
                "a config can't hold the path {}: it isn't UTF-8",
                self.script.display()
            )
        })?;
        let proxy = match &self.proxy {
            ProxySetting::NotNeeded => String::new(),
            ProxySetting::Library(library) => format!(
                "# `xur stub launch` puts a {library}.dll that loads the stub in the game's folder.\n\
                 proxy_dll = {}\n",
                quoted(library)
            ),
            ProxySetting::Unknown => "\
# A DLL the game loads, for `xur stub launch` to load the stub through.
# proxy_dll = \"winhttp\"
"
            .to_owned(),
        };
        Ok(format!(
            "[{}]\nscript = {}\n# false keeps the entry and runs nothing.\nenabled = true\n{proxy}",
            self.table(),
            quoted(script)
        ))
    }

    /// What to add to the config at `config` for this entry, with how a new
    /// one starts if there is none. What is there stays as it is. An error if
    /// the config would not list the game as it should.
    pub(super) fn addition_to<'a>(
        &self,
        config: &'a Path,
        scope: ConfigScope,
    ) -> Result<Addition<'a>> {
        let before = match std::fs::read_to_string(config) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", config.display()));
            }
        };
        let start = match &before {
            None => new_config(scope),
            Some(text) if text.is_empty() => String::new(),
            Some(text) if text.ends_with('\n') => "\n".to_owned(),
            Some(_) => "\n\n".to_owned(),
        };
        let text = start + &self.text()?;

        let whole = before.unwrap_or_default() + &text;
        let read = StubConfig::parse(config, &whole)
            .map_err(|error| anyhow!("can't add {}: {error}", self.table()))?;
        let script = config.with_file_name("").join(&self.script);
        let listed = read
            .game_of(Path::new(&self.name))
            .is_some_and(|game| game.enabled && game.script == script);
        if !listed {
            bail!("can't add {} to {}", self.table(), config.display());
        }
        Ok(Addition { config, text })
    }
}

impl Addition<'_> {
    /// Adds it. The file is written to where it is, so that a link to it
    /// stays one.
    pub(super) fn write(&self) -> Result<()> {
        make_folder_of(self.config)?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.config)
            .and_then(|mut file| file.write_all(self.text.as_bytes()))
            .with_context(|| format!("writing {}", self.config.display()))
    }
}

/// How a new config starts.
fn new_config(scope: ConfigScope) -> String {
    match scope {
        ConfigScope::EveryGame => format!(
            "\
# Which script the stub runs in which game; see `man xur.stub`.

# What applies to every game.
[stub]
# Whether the stub writes what it does, and what goes wrong, to
# {LOG_FILE_PATH}.
log = true
# The stub libraries to use, where they aren't the installed ones.
# linux = \"~/path/to/libxur_stub.so\"
# windows = \"~/path/to/xur_stub.dll\"

"
        ),
        // A `log` here would come before the user's own.
        ConfigScope::OneGame => "\
# Which script the stub runs in this game; see `man xur.stub`. This comes
# before the user's own config.

"
        .to_owned(),
    }
}

/// Writes a script to start from at `path`, where there is no file. It says
/// that it runs: in the stub's log if `log_file`, or else on standard error.
pub(super) fn write_starter_script(path: &Path, game: &str, log_file: bool) -> Result<()> {
    let (place, target) = if log_file {
        (
            "in the stub's log",
            format!(".to_file(\"{LOG_FILE_PATH}\")"),
        )
    } else {
        ("on standard error", String::new())
    };
    let text = format!(
        "\
// What the stub runs in {game}.
use std::log;

fn stub_main() {{
    // `log` writes nothing until it is told where to: here, {place}.
    log::subscriber(){target}.with_max_level(log::Level::Info).init();
    log::info(\"the script runs\");
}}
"
    );
    make_folder_of(path)?;
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .with_context(|| format!("writing {}", path.display()))
}

fn make_folder_of(file: &Path) -> Result<()> {
    let folder = file.parent().unwrap_or(Path::new(""));
    std::fs::create_dir_all(folder).with_context(|| format!("making {}", folder.display()))
}

/// `text` as a TOML string, whose escapes are those of JSON.
fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, script: &str, proxy: ProxySetting) -> GameEntry {
        GameEntry {
            name: name.to_owned(),
            script: script.into(),
            proxy,
        }
    }

    #[test]
    fn a_name_is_quoted_where_toml_needs_it() {
        for (name, table) in [
            ("Megabonk", "game.Megabonk"),
            ("Risk of Rain 2", "game.\"Risk of Rain 2\""),
            ("BOMBANANA!", "game.\"BOMBANANA!\""),
            ("a\"b\\c.d", "game.\"a\\\"b\\\\c.d\""),
        ] {
            assert_eq!(entry(name, "s", ProxySetting::NotNeeded).table(), table);
        }
    }

    #[test]
    fn a_new_config_reads_back_as_what_was_added() {
        let path = Path::new("/no/such/folder/xur-stub.toml");
        for (name, script, proxy) in [
            ("Mega", "Mega/main.xur", ProxySetting::NotNeeded),
            ("A \"B\"", "/mods/a \"b\" \\ é.xur", ProxySetting::Unknown),
            (
                "Rain",
                "Rain/main.xur",
                ProxySetting::Library("winhttp".to_owned()),
            ),
        ] {
            let proxy_dll = match &proxy {
                ProxySetting::Library(library) => Some(library.clone()),
                ProxySetting::NotNeeded | ProxySetting::Unknown => None,
            };
            let entry = entry(name, script, proxy);
            for (scope, log) in [
                (ConfigScope::EveryGame, Some(true)),
                (ConfigScope::OneGame, None),
            ] {
                let addition = entry.addition_to(path, scope).unwrap();
                let config = StubConfig::parse(path, &addition.text).unwrap();
                assert_eq!(config.log, log);
                assert_eq!(config.games.len(), 1);
                assert_eq!(config.games[0].name, name);
                assert_eq!(config.games[0].script, path.with_file_name("").join(script));
                assert_eq!(config.games[0].proxy_dll, proxy_dll);
            }
        }
    }
}
