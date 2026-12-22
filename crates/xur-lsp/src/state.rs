//! One program analysed: resolved, type-checked and indexed, with the
//! conversions between its positions and an editor's.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tower_lsp::lsp_types::{Location, Position, Range, Url};
use xur_errors::Diag;
use xur_resolve::{ItemIndex, Program};
use xur_runtime::Registry;
use xur_span::{SourceFile, Span};
use xur_types::{DisplayCx, Ty, TypeckResults};

use crate::util::{offset_to_position, position_to_offset, uri_to_path};

pub struct AnalysisState {
    pub program: Program,
    pub registry: Arc<Registry>,
    pub items: ItemIndex,
    /// The inferred type of every expression and pattern, computed once
    /// per change rather than per request.
    pub types: TypeckResults,
    /// What loading and resolving the program found wrong with it.
    load_diagnostics: Vec<Diag>,
    /// The URI the editor opened each open file with. An editor may spell
    /// a file's URI in more than one way, and tells its own spelling apart
    /// from any other.
    uris: Arc<HashMap<PathBuf, Url>>,
}

impl AnalysisState {
    #[cfg(test)]
    pub fn new(program: Program, registry: Arc<Registry>) -> Self {
        Self::with_diagnostics(program, registry, Vec::new(), Arc::default())
    }

    /// The analysis of `program`, which loaded with `load_diagnostics`.
    /// `uris` has the URI of each file the editor has open.
    pub fn with_diagnostics(
        program: Program,
        registry: Arc<Registry>,
        load_diagnostics: Vec<Diag>,
        uris: Arc<HashMap<PathBuf, Url>>,
    ) -> Self {
        let items = ItemIndex::new(&program);
        let types = xur_types::check_program(&program, &items, &registry);
        Self {
            program,
            registry,
            items,
            types,
            load_diagnostics,
            uris,
        }
    }

    /// The program's type errors, shown as errors: each is a mistake the
    /// program is sure to hit if it gets there.
    pub fn type_diagnostics(&self) -> Vec<Diag> {
        self.types
            .diagnostics(&self.program, &self.registry, xur_errors::Level::Error)
    }

    /// Everything wrong with the program: what loading and resolving it
    /// found, its type errors, and the mistakes only found when its code
    /// is lowered to bytecode (a struct literal missing a field, `break`
    /// outside a loop). The last are left out where a type error already
    /// covers the place, and for a program that did not resolve.
    pub fn diagnostics(&self) -> Vec<Diag> {
        let mut diagnostics = self.load_diagnostics.clone();
        let type_errors = self.type_diagnostics();
        if self.load_diagnostics.is_empty() {
            let lowered = xur_bytecode::lower_program(&self.program, &self.items).diags;
            diagnostics.extend(lowered.into_iter().filter(|diag| {
                type_errors.iter().all(|other| {
                    diag.span.end <= other.span.start || other.span.end <= diag.span.start
                })
            }));
        }
        diagnostics.extend(type_errors);
        diagnostics
    }

    /// The type as Xur writes it.
    pub fn ty_str(&self, ty: &Ty) -> String {
        let cx = DisplayCx {
            resolutions: self.program.resolutions(),
            registry: &self.registry,
        };
        ty.display(&cx).to_string()
    }

    /// Whether the file `path` is one of the program's modules.
    pub fn contains(&self, path: &Path) -> bool {
        self.program.module_at(path).is_some()
    }

    /// The program's source file for the file `path`, if it is one of its
    /// modules. Files are told apart by path, not by how a URI or an
    /// import spells it.
    pub fn file_at(&self, path: &Path) -> Option<&Arc<SourceFile>> {
        let module = self.program.krate.module(self.program.module_at(path)?);
        self.program
            .krate
            .source_map
            .try_lookup_file(module.ast.span.start)
    }

    /// The program's source file for the document `uri`.
    pub fn file(&self, uri: &Url) -> Option<&Arc<SourceFile>> {
        self.file_at(&uri_to_path(uri)?)
    }

    /// The global offset of `position` in the document `uri`.
    pub fn offset(&self, uri: &Url, position: Position) -> Option<usize> {
        position_to_offset(self.file(uri)?, position)
    }

    /// The URI of `file`: the one the editor opened it with, if it has it
    /// open.
    pub fn uri_of(&self, file: &SourceFile) -> Url {
        let path = Path::new(&file.name);
        match self.uris.get(path) {
            Some(uri) => uri.clone(),
            None => Url::from_file_path(path)
                .unwrap_or_else(|()| Url::parse(&format!("file:///{}", file.name)).unwrap()),
        }
    }

    /// `span` as an editor names it.
    pub fn location(&self, span: Span) -> Location {
        let file = self.program.krate.source_map.lookup_file(span.start);
        let range = Range {
            start: offset_to_position(file, span.start),
            end: offset_to_position(file, span.end.min(file.end())),
        };
        Location::new(self.uri_of(file), range)
    }

    /// The range of `span` in its file.
    pub fn range(&self, span: Span) -> Range {
        self.location(span).range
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
