//! Definitions the runtime itself needs to know.

use crate::{DefId, DefKind, Namespace, Program, Res};
use xur_span::Symbol;

/// The prelude's `Option` and `Result` variants, which Rust's `Option` and
/// `Result` convert to and from.
#[derive(Debug, Clone, Copy)]
pub struct LangItems {
    pub some: DefId,
    pub none: DefId,
    pub ok: DefId,
    pub err: DefId,
}

impl LangItems {
    /// The four variants, if `program` has a prelude that defines them all.
    pub(crate) fn new(program: &Program) -> Option<Self> {
        let resolutions = program.resolutions();
        let prelude = resolutions.module_defs[program.krate.prelude?.0];
        let variant = |name: &str| match resolutions.lookup(
            prelude,
            Namespace::Value,
            Symbol::intern(name),
        ) {
            Some(Res::Def(DefKind::Variant, def)) => Some(def),
            _ => None,
        };
        Some(Self {
            some: variant("Some")?,
            none: variant("None")?,
            ok: variant("Ok")?,
            err: variant("Err")?,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use xur_span::MemoryFileLoader;

    use super::*;

    const TEST_PRELUDE: &str = "\
#[try(unwrap = \"Ok\")]
pub enum Result<T, E = str> { Ok(T) Err(E) }
pub use Result::Ok;
pub use Result::Err;
#[try(unwrap = \"Some\")]
pub enum Option<T> { Some(T) None }
pub use Option::Some;
pub use Option::None;
";

    #[test]
    fn finds_the_prelude_variants() {
        let loader = MemoryFileLoader::new([("main.xur", "")]);
        let (program, _) = Program::load(
            Path::new("main.xur"),
            Box::new(loader),
            Box::new(Vec::new()),
            Some(TEST_PRELUDE),
        )
        .unwrap();
        let lang = LangItems::new(&program).unwrap();
        let path = |def| program.resolutions().def_path(def);
        assert_eq!(path(lang.some), "Option::Some");
        assert_eq!(path(lang.err), "Result::Err");
    }

    #[test]
    fn a_program_without_them_has_none() {
        let load = |prelude| {
            let loader = MemoryFileLoader::new([("main.xur", "enum Option { Some, None }")]);
            Program::load(
                Path::new("main.xur"),
                Box::new(loader),
                Box::new(Vec::new()),
                prelude,
            )
            .unwrap()
        };
        // The root module's own `Option` is not the language's.
        let (program, diags) = load(None);
        assert!(diags.is_empty(), "{diags:#?}");
        assert!(program.lang_items().is_none());
        assert_eq!(program.krate.prelude, None);
        // A prelude that defines only some of them.
        let (program, _) = load(Some(
            "pub enum Option<T> { Some(T) None }\npub use Option::Some;",
        ));
        assert!(program.lang_items().is_none());
    }
}
