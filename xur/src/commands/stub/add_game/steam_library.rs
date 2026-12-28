//! Finds a game by the name Steam shows, in the files Steam keeps of what is
//! installed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

/// The folder of the installed game `name`. Case, spaces and symbols don't
/// matter: `overwatch` is `Overwatch®`.
pub(super) fn game_folder(name: &str) -> Result<PathBuf> {
    game_folder_in(&steam_folders(), name)
}

fn game_folder_in(steam_folders: &[PathBuf], name: &str) -> Result<PathBuf> {
    let games = installed_games(steam_folders);
    if games.is_empty() {
        bail!("there is no file or folder {name}, and no Steam library to look it up in");
    }
    let wanted = plain(name);
    let found: Vec<_> = games
        .iter()
        .filter(|(game, _)| !wanted.is_empty() && plain(game) == wanted)
        .collect();
    match found.as_slice() {
        [(_, folder)] => Ok((*folder).clone()),
        [] => {
            let similar: Vec<_> = games
                .keys()
                .filter(|game| !wanted.is_empty() && plain(game).contains(&wanted))
                .map(|game| format!("  {game}"))
                .collect();
            if similar.is_empty() {
                bail!("{name} is neither a file or folder nor a game Steam has installed");
            }
            bail!(
                "Steam has no game {name} installed; it has:\n{}",
                similar.join("\n")
            )
        }
        several => bail!(
            "Steam has more than one game {name}: name the folder\n{}",
            several
                .iter()
                .map(|(_, folder)| format!("  {}", folder.display()))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

/// `name` in lower case, letters and digits only.
fn plain(name: &str) -> String {
    let letters = name.chars().filter(|c| c.is_alphanumeric());
    letters.flat_map(char::to_lowercase).collect()
}

/// Where Steam may be installed.
fn steam_folders() -> Vec<PathBuf> {
    if cfg!(windows) {
        return ["ProgramFiles(x86)", "ProgramFiles"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(|programs| PathBuf::from(programs).join("Steam"))
            .collect();
    }
    let Some(home) = std::env::home_dir() else {
        return Vec::new();
    };
    [
        ".local/share/Steam",
        ".steam/steam",
        ".var/app/com.valvesoftware.Steam/.local/share/Steam",
    ]
    .map(|folder| home.join(folder))
    .into()
}

/// The folder of each installed game, by its name, in every library that the
/// Steam in one of `steam_folders` knows.
fn installed_games(steam_folders: &[PathBuf]) -> BTreeMap<String, PathBuf> {
    let mut games = BTreeMap::new();
    for steam in steam_folders {
        let list = std::fs::read_to_string(steam.join("steamapps/libraryfolders.vdf"));
        let list = list.unwrap_or_default();
        let others = values(&list, "path").into_iter().map(PathBuf::from);
        for library in std::iter::once(steam.clone()).chain(others) {
            games.extend(games_in(&library.join("steamapps")));
        }
    }
    games
}

/// The names and folders of the games in a library's `steamapps` folder.
fn games_in(steamapps: &Path) -> Vec<(String, PathBuf)> {
    let Ok(files) = std::fs::read_dir(steamapps) else {
        return Vec::new();
    };
    files
        .filter_map(|file| {
            let path = file.ok()?.path();
            let file_name = path.file_name()?.to_str()?;
            if !file_name.starts_with("appmanifest_") || !file_name.ends_with(".acf") {
                return None;
            }
            let text = std::fs::read_to_string(&path).ok()?;
            let name = values(&text, "name").into_iter().next()?;
            let folder = values(&text, "installdir").into_iter().next()?;
            let folder = steamapps.join("common").join(folder);
            folder.is_dir().then_some((name, folder))
        })
        .collect()
}

/// The values of `key` in `text`, a file of Steam's: each line has a quoted
/// key and a quoted value, or one of them, or a brace.
fn values(text: &str, key: &str) -> Vec<String> {
    let of_line = |line| {
        let mut strings = quoted_strings(line).into_iter();
        (strings.next()? == key).then(|| strings.next())?
    };
    text.lines().filter_map(of_line).collect()
}

/// The strings in double quotes in `line`, in which a backslash stands before
/// a quote or a backslash.
fn quoted_strings(line: &str) -> Vec<String> {
    let mut strings = Vec::new();
    let mut open: Option<String> = None;
    let mut characters = line.chars();
    while let Some(c) = characters.next() {
        match (&mut open, c) {
            (None, '"') => open = Some(String::new()),
            (None, _) => {}
            (Some(_), '"') => strings.extend(open.take()),
            (Some(string), '\\') => string.extend(characters.next()),
            (Some(string), c) => string.push(c),
        }
    }
    strings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_read_from_steams_files() {
        let text = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Steam\"\n\
                    \t\t\"label\"\t\t\"\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"/games/a \\\"b\\\"\"\n\t}\n}";
        assert_eq!(values(text, "path"), ["C:\\Steam", "/games/a \"b\""]);
        assert_eq!(values(text, "label"), [""]);
        assert!(values(text, "libraryfolders").is_empty());
    }

    #[test]
    fn a_game_is_found_in_any_library_however_its_name_is_typed() {
        let folder = std::env::temp_dir().join(format!("xur-steam-{}", std::process::id()));
        let (steam, other) = (folder.join("Steam"), folder.join("other"));
        let install = |library: &Path, id: u32, name: &str, directory: &str| {
            let steamapps = library.join("steamapps");
            std::fs::create_dir_all(steamapps.join("common").join(directory)).unwrap();
            let text = format!(
                "\"AppState\"\n{{\n\"name\" \"{name}\"\n\"installdir\" \"{directory}\"\n}}"
            );
            std::fs::write(steamapps.join(format!("appmanifest_{id}.acf")), text).unwrap();
        };
        install(&steam, 1, "Overwatch®", "Overwatch");
        install(&other, 2, "Risk of Rain 2", "RoR2");
        install(&other, 3, "Risk of Rain", "RoR");
        let list = format!("\"path\" \"{}\"\n\"path\" \"/gone\"", other.display());
        std::fs::write(steam.join("steamapps/libraryfolders.vdf"), list).unwrap();

        let find = |name: &str| {
            let folder = game_folder_in(std::slice::from_ref(&steam), name);
            folder.map_err(|error| error.to_string())
        };
        assert_eq!(
            find("overwatch").unwrap(),
            steam.join("steamapps/common/Overwatch")
        );
        assert_eq!(
            find("risk-of-rain 2").unwrap(),
            other.join("steamapps/common/RoR2")
        );
        assert_eq!(
            find("Risk of Rain").unwrap(),
            other.join("steamapps/common/RoR")
        );
        let similar = find("rain").unwrap_err();
        assert!(
            similar.contains("  Risk of Rain\n  Risk of Rain 2"),
            "{similar}"
        );
        assert!(find("®").unwrap_err().contains("neither"));
        assert!(
            game_folder_in(&[], "a")
                .unwrap_err()
                .to_string()
                .contains("no Steam library")
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
