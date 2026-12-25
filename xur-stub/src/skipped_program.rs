//! Programs the stub does nothing in.
//!
//! A game started with the library preloaded passes that on to every program
//! it starts. Its crash reporter would empty the game's log and run the
//! scripts a second time, so it is left alone, as is any program named by
//! [`SKIPPED_PROGRAMS_VARIABLE`].

use std::ffi::OsStr;
use std::path::Path;

use xur_std::stub_config::names;
use xur_std::stub_install::{DEFAULT_SKIPPED_PROGRAMS, SKIPPED_PROGRAMS_VARIABLE};

/// Whether the stub is to do nothing in this process: its program is on the
/// list in [`SKIPPED_PROGRAMS_VARIABLE`], or on the default one where that
/// isn't set.
pub(crate) fn is_skipped() -> bool {
    let list = std::env::var_os(SKIPPED_PROGRAMS_VARIABLE);
    let list = list
        .as_deref()
        .map_or(DEFAULT_SKIPPED_PROGRAMS.into(), OsStr::to_string_lossy);
    std::env::current_exe().is_ok_and(|program| lists(&list, &program))
}

/// Whether the comma-separated `list` names the file `program`. Case and an
/// executable's extension don't matter, on either side.
fn lists(list: &str, program: &Path) -> bool {
    list.split(',').any(|name| names(name.trim(), program))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_listed_by_its_file_name() {
        let list = "one, Two.exe,,crash handler";
        for listed in ["/usr/bin/one", "one.exe", "TWO", "/opt/crash handler"] {
            assert!(lists(list, Path::new(listed)), "{listed}");
        }
        for other in ["/one/game", "one2", "on", "/", ".exe", "Twö.exe"] {
            assert!(!lists(list, Path::new(other)), "{other}");
        }
        assert!(!lists("", Path::new("/usr/bin/one")));
    }

    #[test]
    fn the_default_list_is_of_crash_reporters() {
        for reporter in ["/game/crashpad_handler", "UnityCrashHandler64.exe"] {
            assert!(lists(DEFAULT_SKIPPED_PROGRAMS, Path::new(reporter)));
        }
        assert!(!lists(DEFAULT_SKIPPED_PROGRAMS, Path::new("/bin/bash")));
    }
}
