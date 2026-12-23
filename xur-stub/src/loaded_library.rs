//! Whether the stub is running as a library loaded into a host process.
//!
//! The stub's start-up work (its log, its crash handler, its scripts) is for
//! a host the library was preloaded or injected into. A tool that links the
//! crate to document or check scripts has the same constructor in its own
//! executable, where none of that work is wanted.

use stubbing::module::ModuleInfo;

/// Whether this code is in a shared library the process loaded, rather than
/// linked into the process's own executable. `true` where that can't be told.
///
/// The stub's constructor asks, with the loader's lock held: this only looks
/// at modules that are loaded, and loads none.
pub(crate) fn loaded_as_a_library() -> bool {
    !in_the_executable(loaded_as_a_library as *const () as usize)
}

/// Whether `address` is in the image of the process's executable.
fn in_the_executable(address: usize) -> bool {
    ModuleInfo::main_program().is_ok_and(|executable| executable.contains(address))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_binary_links_the_stub_into_its_own_executable() {
        assert!(!loaded_as_a_library());
    }

    #[cfg(unix)]
    #[test]
    fn an_address_in_another_library_is_not_in_the_executable() {
        assert!(in_the_executable(in_the_executable as *const () as usize));
        assert!(!in_the_executable(libc::getpid as *const () as usize));
    }
}
