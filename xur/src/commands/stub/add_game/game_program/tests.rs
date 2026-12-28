use pewter::pe::{coff::ImageFileMachine, definition::PEImageDef};

use super::*;

/// A game's folder, removed at the end.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("xur-game-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn with(self, file: &str, bytes: &[u8]) -> Self {
        let path = self.0.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        self
    }

    /// The program found, by its path in the folder, or the error.
    fn found(&self) -> Result<String, String> {
        self.found_at("")
    }

    fn found_at(&self, path: &str) -> Result<String, String> {
        let program = GameProgram::find(&self.0.join(path)).map_err(|error| error.to_string())?;
        let path = program.path.strip_prefix(&self.0).unwrap();
        Ok(path.to_str().unwrap().to_owned())
    }

    fn proxy_dll(&self) -> Option<String> {
        match GameProgram::find(&self.0).unwrap().platform {
            Platform::Windows { proxy_dll } => proxy_dll,
            Platform::Linux => {
                panic!("the test made a Windows game, and it was taken for a Linux one")
            }
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The header of an ELF file for `machine`.
fn elf(machine: u8) -> Vec<u8> {
    let mut header = b"\x7fELF".to_vec();
    header.resize(64, 0);
    header[18] = machine;
    header
}

fn linux() -> Vec<u8> {
    elf(62)
}

/// A PE file that imports a function from each of `libraries`.
fn windows(libraries: &[&str]) -> Vec<u8> {
    let mut image = PEImageDef::new_dll(ImageFileMachine::Amd64);
    let functions: &[&str] = &["Function"];
    let imports: Vec<_> = libraries.iter().map(|name| (*name, functions)).collect();
    if !imports.is_empty() {
        image.add_import_table(&imports).unwrap();
    }
    image.write_file().unwrap()
}

#[test]
fn a_games_program_is_the_only_one_that_is_not_a_helper() {
    let folder = Folder::new("only")
        .with("Game", &linux())
        .with("crashpad_handler", &linux())
        .with("createdump", &linux())
        .with("libfmod.so", &linux())
        .with("libfmod.so.14", &linux())
        .with("readme.txt", b"MZ")
        .with("start.sh", b"#!/bin/sh");
    assert_eq!(folder.found().unwrap(), "Game");
    let script = folder.found_at("start.sh").unwrap_err();
    assert!(script.contains("is not a program"), "{script}");
}

#[test]
fn a_program_with_the_games_data_comes_before_others() {
    let unity = Folder::new("unity")
        .with("Mega.x86_64", &linux())
        .with("Server.x86_64", &linux())
        .with("Mega_Data/level", b"");
    assert_eq!(unity.found().unwrap(), "Mega.x86_64");
    let godot = Folder::new("godot")
        .with("Spire", &linux())
        .with("Tool", &linux())
        .with("Spire.pck", b"");
    assert_eq!(godot.found().unwrap(), "Spire");
}

#[test]
fn several_programs_are_listed_to_choose_from() {
    let folder = Folder::new("several")
        .with("Game", &linux())
        .with("GameServer", &linux());
    let error = folder.found().unwrap_err();
    assert!(error.contains("/Game\n") && error.contains("/GameServer"));
    assert_eq!(folder.found_at("GameServer").unwrap(), "GameServer");
    let empty = Folder::new("empty").found().unwrap_err();
    assert!(empty.contains("found no program"), "{empty}");
}

#[test]
fn a_program_that_is_not_64_bit_is_refused() {
    let folder = Folder::new("bits").with("Old", &elf(3));
    let error = folder.found().unwrap_err();
    assert!(error.contains("not a 64-bit"), "{error}");
    let folder = folder.with("New", &linux());
    assert_eq!(folder.found().unwrap(), "New");
}

#[test]
fn an_unreal_game_is_the_program_in_its_binaries() {
    let linux_game = Folder::new("unreal-linux")
        .with("Start", &linux())
        .with("Engine/Binaries/Linux/Reporter", &linux())
        .with("Hotel/Binaries/Linux/Hotel-Linux-Shipping", &linux());
    let real = "Hotel/Binaries/Linux/Hotel-Linux-Shipping";
    assert_eq!(linux_game.found().unwrap(), real);

    let windows_game = Folder::new("unreal-windows")
        .with("Hotel.exe", &windows(&["VERSION.dll"]))
        .with("Launcher.exe", &windows(&[]))
        .with(
            "Hotel/Binaries/Win64/Hotel-Win64-Shipping.exe",
            &windows(&[]),
        );
    for path in [
        "",
        "Hotel.exe",
        "Hotel/Binaries/Win64/Hotel-Win64-Shipping.exe",
    ] {
        let error = windows_game.found_at(path).unwrap_err();
        assert!(error.contains("Windows Unreal game"), "{error}");
    }
}

#[test]
fn a_proxy_stands_in_for_a_library_the_game_loads() {
    // By itself, without a preferred one, and through a DLL beside it.
    let direct = Folder::new("direct").with("G.exe", &windows(&["KERNEL32.dll", "WINMM.dll"]));
    assert_eq!(direct.proxy_dll().as_deref(), Some("winmm"));
    let none = Folder::new("none").with("G.exe", &windows(&["KERNEL32.dll"]));
    assert_eq!(none.proxy_dll(), None);
    let unity = Folder::new("beside")
        .with("G.exe", &windows(&["UnityPlayer.dll"]))
        .with("unityplayer.dll", &windows(&["VERSION.dll", "WINHTTP.dll"]));
    assert_eq!(unity.proxy_dll().as_deref(), Some("winhttp"));
}

#[test]
fn a_library_another_mod_loader_has_taken_is_passed_over() {
    let folder = Folder::new("taken")
        .with("G.exe", &windows(&["VERSION.dll", "WINHTTP.dll"]))
        .with("WinHttp.dll", &windows(&["doorstop.dll"]));
    assert_eq!(folder.proxy_dll().as_deref(), Some("version"));
    // The stub's own proxy is put there again.
    let folder = folder.with("WinHttp.dll", &windows(&["xur_stub.dll"]));
    assert_eq!(folder.proxy_dll().as_deref(), Some("winhttp"));
}
