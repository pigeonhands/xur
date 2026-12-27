//! Finding the shared library to preload into a host.

use std::path::{Path, PathBuf};

/// The stub's shared library, in the build's profile directory: the nearest
/// directory above this test's binary that holds it.
///
/// Building a test doesn't put it there, only building the package does, so
/// it can be older than the code being tested. That fails the test here,
/// saying so, rather than somewhere in a host that runs the old code.
pub fn stub_library() -> PathBuf {
    let test_binary = std::env::current_exe().unwrap();
    let library = test_binary
        .ancestors()
        .map(|directory| directory.join(xur_stub::ELF_LIBRARY_FILE_NAME))
        .find(|library| library.is_file())
        .unwrap_or_else(|| {
            panic!(
                "no stub library above {}: {BUILD_IT}",
                test_binary.display()
            )
        });
    if let Some(source) = changed_source(&library) {
        panic!("{} is older than {source}: {BUILD_IT}", library.display());
    }
    library
}

const BUILD_IT: &str =
    "run `cargo build -p xur-stub` with the features and profile of this test, then the test again";

/// A source file of `library` changed or removed since it was built. Cargo
/// lists them beside it, as `library: source source ...`, with a backslash
/// before each space in a name.
fn changed_source(library: &Path) -> Option<String> {
    let built = library.metadata().unwrap().modified().unwrap();
    let list = std::fs::read_to_string(library.with_extension("d")).unwrap();
    let (_, sources) = list.split_once(": ").unwrap();
    let sources = sources.trim_end().replace("\\ ", "\0");
    sources
        .split(' ')
        .map(|source| source.replace('\0', " "))
        .find(|source| {
            let modified = Path::new(source)
                .metadata()
                .and_then(|data| data.modified());
            modified.map_or(true, |modified| modified > built)
        })
}
