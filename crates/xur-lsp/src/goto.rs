//! Go to definition and find references.

use tower_lsp::lsp_types::*;

use xur_resolve::{Program, Res, names};

use crate::util::{name_at_offset, span_to_range};

/// The definition the name at `offset` points to, as a location. Resolves
/// across files, so a `module::Item` written against a `std::import`ed
/// module jumps to `Item` in the imported file.
pub fn definition_at(program: &Program, offset: usize) -> Option<Location> {
    let resolutions = program.resolutions();
    let name = name_at_offset(program, offset)?;
    let res = *resolutions.res.get(&name.id)?;
    let span = match res {
        Res::Def(_, def_id) => resolutions.defs.get(def_id).span,
        Res::Local(node_id) => resolutions.locals.get(&node_id).map(|id| id.span),
        _ => None,
    }?;
    let (uri, range) = span_to_range(&program.krate.source_map, span);
    Some(Location::new(uri, range))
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
    program: &Program,
    offset: usize,
    include_declaration: bool,
) -> Option<Vec<Location>> {
    let resolutions = program.resolutions();
    let sm = &program.krate.source_map;
    let name = name_at_offset(program, offset)?;
    let &target_res = resolutions.res.get(&name.id)?;

    let mut locations = Vec::new();

    for module in &program.krate.modules {
        for candidate in names(&module.ast) {
            if let Some(&res) = resolutions.res.get(&candidate.id)
                && same_target(res, target_res)
            {
                let (uri, range) = span_to_range(sm, candidate.span);
                locations.push(Location::new(uri, range));
            }
        }
    }

    if include_declaration {
        let def_span = match target_res {
            Res::Def(_, def_id) => resolutions.defs.get(def_id).span,
            Res::Local(node_id) => resolutions.locals.get(&node_id).map(|id| id.span),
            _ => None,
        };
        if let Some(span) = def_span {
            let (uri, range) = span_to_range(sm, span);
            let loc = Location::new(uri, range);
            if !locations.contains(&loc) {
                locations.push(loc);
            }
        }
    }

    Some(locations)
}
