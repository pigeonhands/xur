use pewter::pe::{
    coff::ImageFileMachine,
    definition::PEImageDef,
    sections::{SectionFlags, edata::ExportDef},
};

use super::*;

/// A folder of this test's own, removed at the end.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("xur-proton-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, file: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// The names and contents of the files in `folder`.
    fn files(&self, folder: &str) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(self.0.join(folder))
            .unwrap()
            .map(|file| file.unwrap().path())
            .map(|file| {
                let name = file.file_name().unwrap().to_str().unwrap().to_owned();
                (name, std::fs::read(file).unwrap())
            })
            .collect();
        files.sort();
        files
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A DLL that exports `names`.
fn library(machine: ImageFileMachine, names: &[&str]) -> Vec<u8> {
    let mut dll = PEImageDef::new_dll(machine);
    let code = dll
        .new_section(
            ".text",
            SectionFlags::CNT_CODE | SectionFlags::MEM_EXECUTE | SectionFlags::MEM_READ,
        )
        .add_data(&[0xC3]) as u32;
    let exports: Vec<_> = names
        .iter()
        .map(|name| ExportDef::rva(*name, code))
        .collect();
    dll.add_export_table("library.dll", 1, &exports).unwrap();
    dll.write_file().unwrap()
}

fn winhttp(functions: &[&str]) -> Vec<u8> {
    library(ImageFileMachine::Amd64, functions)
}

#[test]
fn the_proxy_is_installed_once_and_kept_up_to_date() {
    let folder = Folder::new("install");
    let game = folder.write("game/Game.exe", &winhttp(&["main"]));
    let real = folder.write("wine/winhttp.dll", &winhttp(&["Open"]));
    let stub = folder.write("stub.dll", b"stub 1");
    install_proxy(&game, "winhttp", &real, &stub).unwrap();

    let installed = folder.files("game");
    let names: Vec<_> = installed.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Game.exe",
            "winhttp.dll",
            "winhttp_orig.dll",
            "xur_stub.dll"
        ]
    );
    assert!(loads_the_stub(&installed[1].1));
    assert_eq!(installed[2].1, winhttp(&["Open"]));
    assert_eq!(installed[3].1, b"stub 1");

    // Nothing is written when nothing changed.
    let written = || {
        let file = std::fs::metadata(folder.0.join("game/winhttp.dll")).unwrap();
        std::os::unix::fs::MetadataExt::ino(&file)
    };
    let before = written();
    install_proxy(&game, "winhttp", &real, &stub).unwrap();
    assert_eq!(written(), before);
    assert_eq!(folder.files("game"), installed);

    // Another Proton, and another build of the stub.
    folder.write("wine/winhttp.dll", &winhttp(&["Open", "Close"]));
    folder.write("stub.dll", b"stub 22");
    install_proxy(&game, "winhttp", &real, &stub).unwrap();
    let updated = folder.files("game");
    assert_ne!(updated[1], installed[1]);
    assert_eq!(updated[2].1, winhttp(&["Open", "Close"]));
    assert_eq!(updated[3].1, b"stub 22");
}

#[test]
fn a_library_of_another_mod_loader_is_left_alone() {
    let folder = Folder::new("other");
    let game = folder.write("game/Game.exe", &winhttp(&["main"]));
    let real = folder.write("wine/winhttp.dll", &winhttp(&["Open"]));
    let stub = folder.write("stub.dll", b"stub");
    // In whatever case it is written.
    folder.write("game/WinHTTP.dll", &winhttp(&["TheirOpen"]));
    let before = folder.files("game");
    let error = install_proxy(&game, "winhttp", &real, &stub).unwrap_err();
    assert!(error.to_string().contains("isn't the stub's"), "{error}");
    assert_eq!(folder.files("game"), before);

    // Nor is a renamed library without its proxy.
    std::fs::remove_file(folder.0.join("game/WinHTTP.dll")).unwrap();
    folder.write("game/winhttp_orig.dll", b"theirs");
    let before = folder.files("game");
    let error = install_proxy(&game, "winhttp", &real, &stub).unwrap_err();
    assert!(error.to_string().contains("winhttp_orig.dll"), "{error}");
    assert_eq!(folder.files("game"), before);
}

#[test]
fn a_32_bit_game_is_refused() {
    let folder = Folder::new("32-bit");
    let game = folder.write("game/Game.exe", &library(ImageFileMachine::I386, &["main"]));
    let real = folder.write("wine/winhttp.dll", &winhttp(&["Open"]));
    let error = install_proxy(&game, "winhttp", &real, &real).unwrap_err();
    assert!(error.to_string().contains("64-bit"), "{error}");
    assert_eq!(folder.files("game").len(), 1);
}

#[test]
fn the_game_and_its_proton_are_found_in_the_command() {
    let folder = Folder::new("command");
    let game = folder.write("My Game/Game.EXE", b"");
    let proton = folder.write("Proton 11/proton", b"");
    let command: Vec<OsString> = vec![
        "/steam/reaper".into(),
        "--".into(),
        proton.into(),
        "waitforexitandrun".into(),
        "gone.exe".into(),
        game.clone().into(),
        "-windowed".into(),
    ];
    assert_eq!(windows_game(&command), Some(game.as_path()));
    assert_eq!(windows_game(&command[..4]), None);

    let data = folder.0.join("data");
    let find = || real_library("WinHttp", Some(data.clone()), &command);
    assert!(find().is_err());
    let own = folder.write("Proton 11/files/lib/wine/x86_64-windows/winhttp.dll", b"");
    assert_eq!(find().unwrap(), own);
    let prefix = folder.write("data/pfx/drive_c/windows/system32/winhttp.dll", b"");
    assert_eq!(find().unwrap(), prefix);
}

#[test]
fn an_override_is_added_to_those_there_are() {
    let with = |already: Option<&str>| with_override(already.map(Into::into), "winhttp");
    assert_eq!(with(None), "winhttp=n,b");
    assert_eq!(with(Some("dxgi=n")), "dxgi=n;winhttp=n,b");
    assert_eq!(with(Some("dxgi,WinHTTP=b")), "dxgi,WinHTTP=b");
}
