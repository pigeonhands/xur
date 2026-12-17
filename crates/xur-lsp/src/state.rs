//! The analysis of the program the open files belong to, redone on each
//! change.

use std::collections::HashSet;
use std::sync::Arc;

use tower_lsp::lsp_types::Url;
use xur_resolve::{ItemIndex, Program};
use xur_runtime::Registry;
use xur_types::{DisplayCx, Ty, TypeckResults};

pub struct AnalysisState {
    pub program: Program,
    pub registry: Arc<Registry>,
    pub items: ItemIndex,
    /// The inferred type of every expression and pattern, computed once
    /// per change rather than per request.
    pub types: TypeckResults,
    /// The files diagnostics were last published for, to clear the ones
    /// that no longer have any.
    pub diagnosed_uris: HashSet<Url>,
}

impl AnalysisState {
    pub fn new(program: Program, registry: Arc<Registry>) -> Self {
        let items = ItemIndex::new(&program);
        let types = xur_types::check_program(&program, &items, &registry);
        Self {
            program,
            registry,
            items,
            types,
            diagnosed_uris: HashSet::new(),
        }
    }

    /// The program's type errors, shown as errors: each is a mistake the
    /// program is sure to hit if it gets there.
    pub fn type_diagnostics(&self) -> Vec<xur_errors::Diag> {
        self.types
            .diagnostics(&self.program, &self.registry, xur_errors::Level::Error)
    }

    /// The type as Xur writes it.
    pub fn ty_str(&self, ty: &Ty) -> String {
        let cx = DisplayCx {
            resolutions: self.program.resolutions(),
            registry: &self.registry,
        };
        ty.display(&cx).to_string()
    }
}

/// The native modules a script can use: the standard library, and with the
/// `stub` feature the stub's (`std::stub::*`), which are all under their
/// own path so they never clash with a program's names.
pub fn registry() -> Registry {
    let registry = xur_std::registry();
    #[cfg(feature = "stub")]
    xur_stub::register_modules(&registry);
    registry
}
