//! Listing what every name in a module resolved to, for tooling such as
//! `xur debug resolve`.

use xur_ast::visit::{self, Visitor};
use xur_ast::{Module, NodeId, Pat, PatKind, Path};
use xur_span::{SourceMap, Span};

use crate::{Res, Resolutions};

/// A place where a name is written: a path, or an identifier pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NameRef {
    pub id: NodeId,
    pub span: Span,
}

/// Every path and identifier pattern in `module`, in source order.
pub fn names(module: &Module) -> Vec<NameRef> {
    let mut collector = Collector(Vec::new());
    collector.visit_module(module);
    collector.0.sort_by_key(|name| name.span.start);
    collector.0
}

struct Collector(Vec<NameRef>);

impl<'ast> Visitor<'ast> for Collector {
    fn visit_path(&mut self, path: &'ast Path) {
        self.0.push(NameRef {
            id: path.id,
            span: path.span,
        });
        visit::walk_path(self, path);
    }

    fn visit_pat(&mut self, pat: &'ast Pat) {
        if let PatKind::Ident(_) = pat.kind {
            self.0.push(NameRef {
                id: pat.id,
                span: pat.span,
            });
        }
        visit::walk_pat(self, pat);
    }
}

/// Every name of the program by position, to find the one at a position
/// without walking any syntax tree.
#[derive(Debug, Default)]
pub(crate) struct NameIndex {
    /// Sorted by where each name starts; a name inside another (a path
    /// among a path's generic arguments) comes after the one around it.
    names: Vec<NameRef>,
    /// For each entry, the furthest end of it and every entry before it:
    /// once that is short of a position, nothing earlier reaches it.
    furthest_end: Vec<usize>,
}

impl NameIndex {
    pub(crate) fn extend(&mut self, names: impl IntoIterator<Item = NameRef>) {
        self.names.extend(names);
        // Outer before inner where two start together.
        self.names
            .sort_by_key(|name| (name.span.start, std::cmp::Reverse(name.span.end)));
        self.furthest_end.clear();
        let mut furthest = 0;
        for name in &self.names {
            furthest = furthest.max(name.span.end);
            self.furthest_end.push(furthest);
        }
    }

    /// The innermost name whose span holds `position`, ends included.
    fn at(&self, position: usize) -> Option<NameRef> {
        let after = self
            .names
            .partition_point(|name| name.span.start <= position);
        (0..after)
            .rev()
            .take_while(|&index| self.furthest_end[index] >= position)
            .map(|index| self.names[index])
            .find(|name| name.span.end >= position)
    }
}

impl Resolutions {
    /// The name written at the global `position`: the innermost path or
    /// identifier pattern whose span holds it, a position just after the
    /// name's last character included, as a cursor at the end of a word is.
    /// Look the name's [`NameRef::id`] up in [`Resolutions::resolution_of`] for what
    /// it means.
    pub fn name_at(&self, position: usize) -> Option<NameRef> {
        self.name_index.at(position)
    }

    /// Describes `res`, e.g. "builtin function std::io::println" or
    /// "local x at main.xur:2:9". `None` for a local these resolutions or
    /// `source_map` do not know, as one from another program would be.
    pub fn describe(&self, res: Res, source_map: &SourceMap) -> Option<String> {
        Some(match res {
            Res::Def(kind, def) => format!("{} {}", kind.descr(), self.def_path(def)),
            Res::Local(id) => {
                let ident = self.locals.get(&id)?;
                let file = source_map.try_lookup_file(ident.span.start)?;
                let position = file.line_col(ident.span.start);
                format!("local {ident} at {}:{position}", file.name)
            }
            Res::PrimTy(ty) => format!("builtin type {}", ty.name()),
            Res::TyParamAssoc(param, name) => {
                format!("{}::{name}", self.def_path(param))
            }
            Res::Err => "error".to_owned(),
        })
    }
}
