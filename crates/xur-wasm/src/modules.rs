//! The modules a session's programs can use, for a page to list.

use xur::runtime::doc::dump;

use crate::session::Session;

/// What a page should know about a module that works differently in the
/// browser than on the command line.
const NOTES: &[(&str, &str)] = &[("std::fs", "in-memory"), ("std::http", "CORS")];

impl Session {
    /// The path of every module that has a function or a type, read from
    /// the session's registry, in order. A module that differs from the
    /// native one carries a note: `std::fs (in-memory)`.
    pub fn modules(&self) -> Vec<String> {
        // `std::test` is for the tests of the runtime, not for scripts.
        dump(self.registry(), &["std::test"])
            .modules
            .into_iter()
            .filter(|module| !module.functions.is_empty() || !module.types.is_empty())
            .map(
                |module| match NOTES.iter().find(|(path, _)| *path == module.path) {
                    Some((_, note)) => format!("{} ({note})", module.path),
                    None => module.path,
                },
            )
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_what_the_registry_provides() {
        let modules = Session::default().modules();
        for expected in [
            "std::fs (in-memory)",
            "std::http (CORS)",
            "std::io",
            "std::re::dotnet",
            "std::re::pe",
            "std::time",
            "web",
        ] {
            assert!(
                modules.iter().any(|m| m == expected),
                "{expected}: {modules:?}"
            );
        }
        // Neither a module the browser build leaves out nor a name that is
        // no module at all.
        for absent in ["std::process", "std::net", "std::re::image", "std::test"] {
            assert!(!modules.iter().any(|m| m.starts_with(absent)), "{absent}");
        }
        // Every note is on a module that exists.
        for (path, _) in NOTES {
            assert!(modules.iter().any(|m| m.starts_with(path)), "{path}");
        }
    }
}
