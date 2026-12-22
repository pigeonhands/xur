//! Navigation on `use` paths, segment by segment.
//!
//! In `use ::net::http::get;` each segment names something else: `net` a
//! directory, `http` the file `net/http.xur`, `get` an item of that file.
//! Only the last is what the whole path resolves to, so the segment under
//! the cursor is looked up on its own.

use tower_lsp::lsp_types::{Location, Range};
use xur_ast::visit::{self, Visitor};
use xur_ast::{Item, ItemKind, UseTree};
use xur_resolve::{DefKind, Res};
use xur_span::Span;

use crate::goto::definition_span;
use crate::state::AnalysisState;

/// One segment of a `use` path, or the name the path is bound to.
#[derive(Debug, Clone, Copy)]
pub struct UseSegment {
    /// What the segment names. `None` for a directory, and for a segment
    /// after one that did not resolve.
    pub res: Option<Res>,
    /// The segment as written.
    pub span: Span,
}

/// The `use` path with a segment or its new name at the global `offset`,
/// in any module of the program.
pub fn use_tree_at(state: &AnalysisState, offset: usize) -> Option<&UseTree> {
    struct Finder<'ast> {
        offset: usize,
        found: Option<&'ast UseTree>,
    }
    impl<'ast> Visitor<'ast> for Finder<'ast> {
        fn visit_item(&mut self, item: &'ast Item) {
            if let ItemKind::Use(trees) = &item.kind {
                let holds = |span: Span| span.start <= self.offset && self.offset <= span.end;
                let on_name = |tree: &&UseTree| {
                    let names = tree.path.segments.iter().map(|segment| segment.ident);
                    names.chain(tree.rename).any(|name| holds(name.span))
                };
                self.found = self.found.or(trees.iter().find(on_name));
            }
            visit::walk_item(self, item);
        }
    }
    let module = state.program.krate.modules.iter().find(|module| {
        let span = module.ast.span;
        span.start <= offset && offset <= span.end
    })?;
    let mut finder = Finder {
        offset,
        found: None,
    };
    finder.visit_module(&module.ast);
    finder.found
}

/// The segment of a `use` path at the global `offset`, if it is on one.
/// On the name after `as`, what the path as a whole names.
pub fn segment_at(state: &AnalysisState, offset: usize) -> Option<UseSegment> {
    let tree = use_tree_at(state, offset)?;
    let resolutions = state.program.resolutions();
    let segments = &tree.path.segments;
    if let Some(rename) = tree.rename
        && rename.span.start <= offset
        && offset <= rename.span.end
    {
        return Some(UseSegment {
            res: resolutions.use_segment_res(tree.path.id, segments.len() - 1),
            span: rename.span,
        });
    }
    let index = segments.iter().position(|segment| {
        let span = segment.ident.span;
        span.start <= offset && offset <= span.end
    })?;
    Some(UseSegment {
        res: resolutions.use_segment_res(tree.path.id, index),
        span: segments[index].ident.span,
    })
}

/// Where `res` is defined: for a script's module, the start of its file.
pub fn definition_location(state: &AnalysisState, res: Res) -> Option<Location> {
    if let Res::Def(DefKind::Mod, module_def) = res {
        let resolutions = state.program.resolutions();
        let index = resolutions
            .module_defs()
            .iter()
            .position(|def| *def == module_def)?;
        let module = state.program.krate.modules.get(index)?;
        let file = state.file_at(&module.path)?;
        return Some(Location::new(state.uri_of(file), Range::default()));
    }
    Some(state.location(definition_span(state, res)?))
}

/// Go-to-definition on a `use` path: `None` if `offset` is not on one,
/// `Some(None)` on a segment with nothing to go to (a directory, a native
/// module), else the file of a file segment or the item of an item
/// segment.
pub fn definition_at(state: &AnalysisState, offset: usize) -> Option<Option<Location>> {
    let segment = segment_at(state, offset)?;
    Some(segment.res.and_then(|res| definition_location(state, res)))
}
