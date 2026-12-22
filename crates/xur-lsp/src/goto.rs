//! Go to definition and find references.

use tower_lsp::lsp_types::*;

use xur_resolve::{Res, names};
use xur_span::Span;

use crate::state::AnalysisState;

/// Where `res` is defined, if it is defined in a script.
pub fn definition_span(state: &AnalysisState, res: Res) -> Option<Span> {
    let resolutions = state.program.resolutions();
    match res {
        Res::Def(_, def_id) => resolutions.definitions().get(def_id).span,
        Res::Local(node_id) => resolutions.local_of(node_id).map(|id| id.span),
        Res::PrimTy(_) | Res::TyParamAssoc(..) | Res::Err => None,
    }
}

/// The definition the name at `offset` points to, as a location. Resolves
/// across files, so a `module::Item` written against an imported module
/// jumps to `Item` in the imported file.
pub fn definition_at(state: &AnalysisState, offset: usize) -> Option<Location> {
    let resolutions = state.program.resolutions();
    let name = resolutions.name_at(offset)?;
    let res = resolutions.resolution_of(name.id)?;
    Some(state.location(definition_span(state, res)?))
}

pub fn same_target(a: Res, b: Res) -> bool {
    match (a, b) {
        (Res::Def(_, a), Res::Def(_, b)) => a == b,
        (Res::Local(a), Res::Local(b)) => a == b,
        (Res::PrimTy(a), Res::PrimTy(b)) => a == b,
        _ => false,
    }
}

/// Every place the name at `offset` refers to the same thing as it does,
/// with its definition if `include_declaration`.
pub fn references(
    state: &AnalysisState,
    offset: usize,
    include_declaration: bool,
) -> Option<Vec<Location>> {
    let program = &state.program;
    let resolutions = program.resolutions();
    let name = resolutions.name_at(offset)?;
    let target_res = resolutions.resolution_of(name.id)?;

    let declaration = definition_span(state, target_res);
    let mut locations = Vec::new();

    for module in &program.krate.modules {
        for candidate in names(&module.ast) {
            // The pattern that binds a variable is a name that resolves to
            // it, and is its declaration.
            if let Some(res) = resolutions.resolution_of(candidate.id)
                && same_target(res, target_res)
                && Some(candidate.span) != declaration
            {
                locations.push(state.location(candidate.span));
            }
        }
    }

    if include_declaration && let Some(span) = declaration {
        locations.push(state.location(span));
    }

    Some(locations)
}
