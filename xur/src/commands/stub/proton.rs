//! `xur stub launch` of a Windows game, which Proton runs.
//!
//! `LD_PRELOAD` doesn't reach such a game: it loads the Windows stub through
//! a proxy of a system DLL in its folder. Where the game's entry names one
//! (`proxy_dll`), the proxy, the real DLL under another name and the stub are
//! put there and kept up to date.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use pewter::PEFile;

use xur_std::stub_config::{Lookup, find_game};
use xur_std::stub_install::{LOG_VARIABLE, PE_LIBRARY_FILE_NAME, SCRIPT_PATH_VARIABLE};

use super::launch::{LaunchOptions, report, script_path, stub_library};
use super::proxy::{build_proxy, default_renamed};

const OVERRIDES_VARIABLE: &str = "WINEDLLOVERRIDES";

/// The Windows executable `command` runs, if it does: its first argument
/// that is the path of an `.exe`.
pub(super) fn windows_game(command: &[OsString]) -> Option<&Path> {
    command.iter().map(Path::new).find(|argument| {
        let extension = argument.extension().and_then(OsStr::to_str);
        extension.is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
            && argument.is_file()
    })
}

/// The environment variables for the stub in `game`, which `command` runs,
/// once the game's folder has what its entry asks for. None if nothing is to
/// run in it. The stub writes its log file if `log_file`.
pub(super) fn variables(
    options: &LaunchOptions,
    game: &Path,
    command: &[OsString],
    log_file: bool,
) -> Result<Vec<(&'static str, OsString)>> {
    let game = std::path::absolute(game)?;
    let config = options.config.as_deref().map(std::path::absolute);
    let found = find_game(&game, config.transpose()?.as_deref()).map_err(|error| anyhow!(error))?;
    let name = game.file_name().unwrap_or_default().display();
    let (entry, config) = match found {
        Lookup::Listed { game, config } => (Some(game), Some(config)),
        Lookup::NotListed(_) => (None, None),
    };
    let script = match (options.script()?, &entry) {
        (Some(script), _) => script,
        (None, Some(entry)) if entry.enabled => script_path(&entry.script)?,
        (None, Some(_)) => {
            report(&format!("{name} is turned off in the config"), log_file);
            return Ok(Vec::new());
        }
        (None, None) => {
            report(&format!("{name}: no entry in the config"), log_file);
            return Ok(Vec::new());
        }
    };
    let mut variables = vec![(SCRIPT_PATH_VARIABLE, as_wine_path(&script))];
    if !log_file {
        // The user's config isn't where the stub looks for it in Wine.
        variables.push((LOG_VARIABLE, "0".into()));
    }
    let proxy_dll = entry.and_then(|entry| entry.proxy_dll);
    let Some(library) = proxy_dll else {
        // The game's folder may have been set up by hand.
        return Ok(variables);
    };

    let configured = config.and_then(|config| config.stub.windows);
    let stub = stub_library(options.stub.clone().or(configured), PE_LIBRARY_FILE_NAME)?;
    let real = real_library(
        &library,
        std::env::var_os("STEAM_COMPAT_DATA_PATH").map(PathBuf::from),
        command,
    )?;
    install_proxy(&game, &library, &real, &stub)
        .with_context(|| format!("setting up {library}.dll for {name}"))?;
    variables.push((
        OVERRIDES_VARIABLE,
        with_override(std::env::var_os(OVERRIDES_VARIABLE), &library),
    ));
    Ok(variables)
}

/// The absolute Unix path `path` as a program in Wine sees it.
fn as_wine_path(path: &Path) -> OsString {
    let mut wine = OsString::from("Z:");
    wine.push(path);
    wine
}

/// `WINEDLLOVERRIDES` with the game's own `library` preferred to Wine's,
/// unless what is `already` in it speaks of that library.
fn with_override(already: Option<OsString>, library: &str) -> OsString {
    let already = already.unwrap_or_default();
    let named = already.to_string_lossy().split(';').any(|setting| {
        let libraries = setting.split('=').next().unwrap_or_default();
        libraries
            .split(',')
            .any(|name| name.trim().eq_ignore_ascii_case(library))
    });
    if named {
        return already;
    }
    let mut overrides = already;
    if !overrides.is_empty() {
        overrides.push(";");
    }
    overrides.push(format!("{library}=n,b"));
    overrides
}

/// The 64-bit system DLL `library` of the Proton that `command` runs: in the
/// game's prefix, under `compat_data`, or before there is one where Proton
/// keeps its own.
fn real_library(
    library: &str,
    compat_data: Option<PathBuf>,
    command: &[OsString],
) -> Result<PathBuf> {
    let file_name = format!("{}.dll", library.to_lowercase());
    let prefix = compat_data.map(|data| data.join("pfx/drive_c/windows/system32"));
    let proton = command
        .iter()
        .map(Path::new)
        .find(|argument| argument.file_name() == Some(OsStr::new("proton")))
        .and_then(Path::parent);
    let own = proton.into_iter().flat_map(|proton| {
        [
            "files/lib/wine/x86_64-windows",
            "files/lib64/wine/x86_64-windows",
        ]
        .map(|directory| proton.join(directory))
    });
    prefix
        .into_iter()
        .chain(own)
        .map(|directory| directory.join(&file_name))
        .find(|path| path.is_file())
        .ok_or_else(|| anyhow!("no {file_name} in the game's Proton prefix or in its Proton"))
}

/// Puts the proxy of `library`, the `real` one and the `stub` in the folder
/// of `game`, where they aren't there yet or are out of date. Changes nothing
/// if a file that isn't the stub's is in the way.
fn install_proxy(game: &Path, library: &str, real: &Path, stub: &Path) -> Result<()> {
    if !is_x86_64(game)? {
        bail!("the game is not a 64-bit program, and the stub is");
    }
    let folder = game.parent().context("the game has no folder")?;
    let proxy_name = format!("{library}.dll");
    let real_name = format!("{}.dll", default_renamed(&proxy_name, true));

    let real_bytes = std::fs::read(real).with_context(|| format!("reading {}", real.display()))?;
    let proxy = build_proxy(&real_bytes, &proxy_name, &proxy_name, None, None)?;

    // Windows, and so Wine, takes a file whatever its case.
    let installed = file_named(folder, &proxy_name)?;
    let has_proxy = match &installed {
        Some(file) => loads_the_stub(&std::fs::read(file)?),
        None => false,
    };
    if let Some(file) = &installed
        && !has_proxy
    {
        bail!(
            "{} is there already and isn't the stub's (another mod loader?): \
             left as it is; choose another `proxy_dll`",
            file.display()
        );
    }
    let renamed = file_named(folder, &real_name)?;
    if let Some(file) = &renamed
        && !has_proxy
        && std::fs::read(file)? != real_bytes
    {
        bail!(
            "{} is there already, without the proxy it belongs to: \
             left as it is; delete it if it is an old copy",
            file.display()
        );
    }

    let at = |found: Option<PathBuf>, name: &str| found.unwrap_or_else(|| folder.join(name));
    // The proxy last: it needs the other two.
    write_if_changed(&at(renamed, &real_name), &real_bytes)?;
    let stub_there = file_named(folder, PE_LIBRARY_FILE_NAME)?;
    copy_if_changed(stub, &at(stub_there, PE_LIBRARY_FILE_NAME))?;
    write_if_changed(&at(installed, &proxy_name), &proxy.bytes)
}

/// Whether the PE file `path` is for x86-64. Reads its header only, as a
/// game's executable can be large.
fn is_x86_64(path: &Path) -> Result<bool> {
    const MACHINE_AMD64: u16 = 0x8664;
    let mut header = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(4096).read_to_end(&mut header))
        .with_context(|| format!("reading {}", path.display()))?;
    let word = |at: usize| Some(u16::from_le_bytes(header.get(at..at + 2)?.try_into().ok()?));
    let machine = word(0x3c).and_then(|signature| {
        let signature = usize::from(signature);
        (header.get(signature..signature + 4)? == b"PE\0\0").then(|| word(signature + 4))?
    });
    machine
        .map(|machine| machine == MACHINE_AMD64)
        .ok_or_else(|| anyhow!("{} is not a Windows program", path.display()))
}

/// Whether the DLL `bytes` is a proxy made for the stub: it imports it.
pub(super) fn loads_the_stub(bytes: &[u8]) -> bool {
    let imports = PEFile::parse(bytes)
        .ok()
        .and_then(|library| library.read_import_table().ok().flatten());
    imports.is_some_and(|imports| {
        imports
            .entries
            .0
            .iter()
            .any(|entry| entry.dll_name.eq_ignore_ascii_case(PE_LIBRARY_FILE_NAME))
    })
}

/// The file in `folder` named `name`, in any case.
pub(super) fn file_named(folder: &Path, name: &str) -> Result<Option<PathBuf>> {
    let files =
        std::fs::read_dir(folder).with_context(|| format!("reading {}", folder.display()))?;
    Ok(files
        .filter_map(|file| Some(file.ok()?.path()))
        .find(|file| {
            let file_name = file.file_name().and_then(OsStr::to_str);
            file_name.is_some_and(|file_name| file_name.eq_ignore_ascii_case(name))
        }))
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<()> {
    if std::fs::read(path).is_ok_and(|there| there == bytes) {
        return Ok(());
    }
    replace(path, |new| std::fs::write(new, bytes))
}

/// Copies `from` to `to`, unless `to` has its size and time. The stub is too
/// large to compare on each launch.
fn copy_if_changed(from: &Path, to: &Path) -> Result<()> {
    let source = std::fs::metadata(from).with_context(|| format!("reading {}", from.display()))?;
    let modified = source.modified()?;
    let same = std::fs::metadata(to).is_ok_and(|there| {
        there.len() == source.len() && there.modified().is_ok_and(|time| time == modified)
    });
    if same {
        return Ok(());
    }
    replace(to, |new| {
        std::fs::copy(from, new)?;
        std::fs::File::options()
            .write(true)
            .open(new)?
            .set_modified(modified)
    })
}

/// Has `write` make a new file, which then takes the place of `path`: a game
/// still running keeps the file it has loaded.
fn replace(path: &Path, write: impl FnOnce(&Path) -> std::io::Result<()>) -> Result<()> {
    let mut new = path.as_os_str().to_owned();
    new.push(".xur-new");
    let new = PathBuf::from(new);
    let replaced = write(&new).and_then(|()| std::fs::rename(&new, path));
    if replaced.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    replaced.with_context(|| format!("writing {}", path.display()))
}

#[cfg(all(test, unix))]
mod tests;
