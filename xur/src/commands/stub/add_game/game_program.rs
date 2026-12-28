//! Which of the files in a game's folder is the game, and what it can load
//! the stub through.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use pewter::PEFile;

use xur_std::stub_config::{names, program_name};
use xur_std::stub_install::DEFAULT_SKIPPED_PROGRAMS;

use super::super::proton::{file_named, loads_the_stub};

/// The DLLs to stand in for, the first choice first: small ones that many
/// games load at the start, and that Proton doesn't replace.
const PROXY_LIBRARIES: &[&str] = &["winhttp", "version", "winmm", "dinput8"];

/// Programs that come with a game's runtime and are never the game: .NET's
/// writer of crash dumps.
const RUNTIME_HELPERS: &[&str] = &["createdump"];

/// The executable of a game.
#[derive(Debug, PartialEq)]
pub(super) struct GameProgram {
    /// Its absolute path.
    pub(super) path: PathBuf,
    pub(super) platform: Platform,
}

#[derive(Debug, PartialEq)]
pub(super) enum Platform {
    Linux,
    /// Run by Proton.
    Windows {
        /// The library a proxy can stand in for, if one was found.
        proxy_dll: Option<String>,
    },
}

/// What an executable is, by its header.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Format {
    windows: bool,
    x86_64: bool,
}

impl GameProgram {
    /// The game at `game`, its folder or its executable.
    pub(super) fn find(game: &Path) -> Result<Self> {
        let game = std::path::absolute(game)?;
        let metadata =
            std::fs::metadata(&game).with_context(|| format!("game {}", game.display()))?;
        let path = if metadata.is_dir() {
            program_in(&game)?
        } else {
            game
        };
        let format = format_of(&path)?.ok_or_else(|| {
            anyhow!(
                "{} is not a program: name the executable it starts",
                path.display()
            )
        })?;
        if !format.x86_64 {
            bail!(
                "{} is not a 64-bit x86 program, and the stub is",
                path.display()
            );
        }
        if !format.windows {
            let platform = Platform::Linux;
            return Ok(Self { path, platform });
        }
        if is_unreal(&path)? {
            return Err(windows_unreal_error(&path));
        }
        let platform = Platform::Windows {
            proxy_dll: proxy_library(&path)?,
        };
        Ok(Self { path, platform })
    }

    pub(super) fn folder(&self) -> Result<&Path> {
        self.path.parent().context("the game has no folder")
    }
}

/// Why the Windows Unreal game `game` is refused.
fn windows_unreal_error(game: &Path) -> anyhow::Error {
    anyhow!(
        "{} is a Windows Unreal game: Steam starts one program, which starts the real \
         one from another folder, and `xur stub launch` can't put the stub in that one",
        game.display()
    )
}

/// The one program in `folder` that is the game.
fn program_in(folder: &Path) -> Result<PathBuf> {
    let unreal = unreal_programs(folder, "Linux")?;
    if unreal.is_empty() && !unreal_programs(folder, "Win64")?.is_empty() {
        return Err(windows_unreal_error(folder));
    }
    let programs = if unreal.is_empty() {
        programs_in(folder)?
    } else {
        unreal
    };
    // Unity and Godot keep a game's data under the name of its program.
    let with_data: Vec<_> = programs
        .iter()
        .filter(|program| has_data(program))
        .cloned()
        .collect();
    match (with_data.as_slice(), programs.as_slice()) {
        ([program], _) | ([], [program]) => Ok(program.clone()),
        ([], []) => bail!(
            "found no program in {}: name the game's executable",
            folder.display()
        ),
        ([], several) | (several, _) => bail!(
            "found more than one program: name the one that is the game\n{}",
            several
                .iter()
                .map(|program| format!("  {}", program.display()))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

/// The programs in `folder`, by name, without those the stub does nothing in
/// and those of a runtime.
/// 32-bit ones are among them only if there are no others.
fn programs_in(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for path in entries(folder)? {
        let is_helper = || {
            let mut helpers = DEFAULT_SKIPPED_PROGRAMS
                .split(',')
                .chain(RUNTIME_HELPERS.iter().copied());
            helpers.any(|name| names(name, &path))
        };
        if path.is_file()
            && !is_library(&path)
            && !is_helper()
            && let Some(format) = format_of(&path)?
        {
            found.push((path, format));
        }
    }
    if found.iter().any(|(_, format)| format.x86_64) {
        found.retain(|(_, format)| format.x86_64);
    }
    Ok(found.into_iter().map(|(path, _)| path).collect())
}

/// What is in `folder`, sorted.
fn entries(folder: &Path) -> Result<Vec<PathBuf>> {
    let read =
        std::fs::read_dir(folder).with_context(|| format!("reading {}", folder.display()))?;
    let mut paths: Vec<_> = read.filter_map(|entry| Some(entry.ok()?.path())).collect();
    paths.sort();
    Ok(paths)
}

/// Whether `path` is named like a shared library, which has the header of a
/// program.
fn is_library(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let name = name.to_lowercase();
    name.ends_with(".so") || name.contains(".so.") || name.ends_with(".dll")
}

fn has_data(program: &Path) -> bool {
    let name = program_name(program);
    program.with_file_name(format!("{name}_Data")).is_dir()
        || program.with_file_name(format!("{name}.pck")).is_file()
}

/// The programs of an Unreal game in `folder` for `platform`, which are in
/// `<project>/Binaries/<platform>`. The engine's own are not the game.
fn unreal_programs(folder: &Path, platform: &str) -> Result<Vec<PathBuf>> {
    let mut programs = Vec::new();
    for project in entries(folder)? {
        let binaries = project.join("Binaries").join(platform);
        if project.file_name() != Some(OsStr::new("Engine")) && binaries.is_dir() {
            programs.extend(programs_in(&binaries)?);
        }
    }
    Ok(programs)
}

/// Whether the Windows program `path` is an Unreal game's: the one that is
/// started first, or the real one.
fn is_unreal(path: &Path) -> Result<bool> {
    let folder = path.parent().context("the game has no folder")?;
    Ok(folder.ends_with("Binaries/Win64") || !unreal_programs(folder, "Win64")?.is_empty())
}

/// What the header of `path` says it is; `None` if it isn't an executable.
/// Reads no more than that, as a game's files can be large.
fn format_of(path: &Path) -> Result<Option<Format>> {
    let mut header = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(4096).read_to_end(&mut header))
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(format_of_header(&header))
}

fn format_of_header(header: &[u8]) -> Option<Format> {
    const ELF_MACHINE_X86_64: u16 = 62;
    const PE_MACHINE_AMD64: u16 = 0x8664;
    let word = |at: usize| Some(u16::from_le_bytes(header.get(at..at + 2)?.try_into().ok()?));
    if header.starts_with(b"\x7fELF") {
        return Some(Format {
            windows: false,
            x86_64: word(18)? == ELF_MACHINE_X86_64,
        });
    }
    let signature = usize::from(word(0x3c)?);
    if !header.starts_with(b"MZ") || header.get(signature..signature + 4)? != b"PE\0\0" {
        return None;
    }
    Some(Format {
        windows: true,
        x86_64: word(signature + 4)? == PE_MACHINE_AMD64,
    })
}

/// The library for a proxy to stand in for in `program`: one that it loads
/// when it starts, or that a DLL beside it does (a Unity game's program loads
/// little more than `UnityPlayer.dll`), and that no other mod loader has
/// taken.
fn proxy_library(program: &Path) -> Result<Option<String>> {
    let folder = program.parent().context("the game has no folder")?;
    let mut loaded = imports(program)?;
    for library in loaded.clone() {
        if let Some(file) = file_named(folder, &library)? {
            loaded.extend(imports(&file)?);
        }
    }
    for library in PROXY_LIBRARIES {
        let file_name = format!("{library}.dll");
        if !loaded.contains(&file_name) {
            continue;
        }
        let free = match file_named(folder, &file_name)? {
            Some(file) => loads_the_stub(&std::fs::read(file)?),
            None => true,
        };
        if free {
            return Ok(Some((*library).to_owned()));
        }
    }
    Ok(None)
}

/// The file names of the DLLs the PE file `path` imports, in lower case. None
/// if its imports can't be read, as when it is packed.
fn imports(path: &Path) -> Result<BTreeSet<String>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let table = PEFile::parse(&bytes)
        .ok()
        .and_then(|file| file.read_import_table().ok().flatten());
    Ok(table
        .into_iter()
        .flat_map(|table| table.entries.0)
        .map(|entry| entry.dll_name.to_lowercase())
        .collect())
}

#[cfg(test)]
mod tests;
