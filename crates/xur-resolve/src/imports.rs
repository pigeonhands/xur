//! Resolving `use` declarations.
//!
//! An import may depend on another (`use a::b;` where `a` is itself
//! imported), so imports are retried until a pass makes no progress, and
//! only then are the remaining failures reported.

use xur_ast::{UseBase, UseTree};
use xur_errors::Diag;

use crate::Resolver;
use crate::def::{DefId, DefKind, Namespace, Res};
use crate::ident::{Lookup, undeclared_module};
use crate::loader::{LoadedModule, UseFile};
use crate::scope::{Binding, Vis};
use crate::use_path::written_path;

pub(crate) struct UseImport<'a> {
    /// The module the `use` is in.
    pub module: DefId,
    pub tree: &'a UseTree,
    pub vis: Vis,
    pub start: UseStart,
}

/// Where the path of a `use` is looked up from.
#[derive(Debug, Clone, Copy)]
pub(crate) enum UseStart {
    /// The names in scope in the module the `use` is in.
    Scope,
    /// The module of the script file the path names.
    File(UseFile),
    /// The path names a script file that was reported as not found.
    MissingFile,
    /// The path names a script file, but was not there when the module's
    /// files were loaded: it is in generated code.
    NotLoaded,
}

impl UseStart {
    /// Where `tree`, a `use` of the module `loaded`, starts.
    pub(crate) fn of(tree: &UseTree, loaded: &LoadedModule) -> Self {
        let id = tree.path.id;
        match (tree.base, loaded.uses.get(&id)) {
            (UseBase::Scope, _) => Self::Scope,
            (UseBase::File { .. }, Some(&file)) => Self::File(file),
            (UseBase::File { .. }, None) if loaded.unlocated_uses.contains(&id) => {
                Self::MissingFile
            }
            (UseBase::File { .. }, None) => Self::NotLoaded,
        }
    }
}

impl Resolver<'_> {
    pub(crate) fn resolve_imports(&mut self) {
        loop {
            let pending = std::mem::take(&mut self.pending_imports);
            let before = pending.len();
            for import in pending {
                if self.try_resolve_import(&import).is_err() {
                    self.pending_imports.push(import);
                }
            }
            if self.pending_imports.len() == before {
                break;
            }
        }

        for import in std::mem::take(&mut self.pending_imports) {
            if let Err(Some(diag)) = self.try_resolve_import(&import) {
                self.report(diag);
            }
            // Declare the name anyway, unless it is taken, so that its uses
            // aren't reported again.
            let path = &import.tree.path;
            let name = import.tree.binding();
            let binding = Binding {
                res: Res::Err,
                vis: import.vis,
                span: Some(name.span),
            };
            let scope = self
                .scopes
                .get_mut(&import.module)
                .expect("modules have scopes");
            for ns in [Namespace::Type, Namespace::Value] {
                let _already_declared = scope.insert(ns, name.name, binding);
            }
            self.res.insert(path.id, Res::Err);
            // The file of a path whose item failed is still known.
            if let UseStart::File(file) = import.start {
                let mut segments = vec![None; path.segments.len()];
                segments[file.file_segments - 1] =
                    Some(Res::Def(DefKind::Mod, self.module_def(file.module)));
                self.use_segments.insert(path.id, segments);
            }
        }
    }

    /// Resolves `import` and declares the name it introduces, in every
    /// namespace the name is found in. On failure nothing is changed.
    fn try_resolve_import(&mut self, import: &UseImport<'_>) -> Lookup<()> {
        let tree = import.tree;
        let path = &tree.path;
        let mut segment_res = vec![None; path.segments.len()];
        let mut privacy = Vec::new();

        // The scope the path's item segments are looked up in, with the
        // segment that named it, and those segments. A path from a name in
        // scope starts at its first segment; one that names a file, at the
        // file's module.
        let (start, first_item) = match import.start {
            UseStart::Scope => {
                let (first, rest) = path.segments.split_first().expect("paths have a segment");
                if rest.is_empty() {
                    (None, 0)
                } else {
                    let start = self
                        .lookup_path_start_in_module(import.module, first.ident.name)
                        .ok_or_else(|| {
                            Some(undeclared_module(first.ident).with_note(file_use_hint(tree)))
                        })?;
                    segment_res[0] = Some(start.res);
                    (Some((start.res, first.ident)), 1)
                }
            }
            UseStart::File(file) => {
                let module = Res::Def(DefKind::Mod, self.module_def(file.module));
                let named_by = file.file_segments - 1;
                segment_res[named_by] = Some(module);
                (
                    Some((module, path.segments[named_by].ident)),
                    file.file_segments,
                )
            }
            UseStart::MissingFile => return Err(None),
            UseStart::NotLoaded => {
                let message = "a `use` of a script file cannot be generated by a macro";
                return Err(Some(
                    Diag::error(message, path.span)
                        .with_label(path.span, "this file is not loaded")
                        .with_note("write the `use` in the script file itself"),
                ));
            }
        };

        let found: Vec<(Namespace, Binding)> = match (start, &path.segments[first_item..]) {
            // `use ::proxies;`: the module itself, a value and a path prefix.
            (Some((module, _)), []) => {
                let binding = Binding {
                    res: module,
                    vis: Vis::Public,
                    span: None,
                };
                vec![(Namespace::Type, binding), (Namespace::Value, binding)]
            }
            (Some((start, first)), [prefix @ .., last]) => {
                let scope = self.resolve_prefix_segments(
                    start,
                    first,
                    prefix,
                    import.module,
                    &mut privacy,
                    &mut |index, res| segment_res[first_item + index] = Some(res),
                )?;
                let found: Vec<_> =
                    namespaces(|ns| self.lookup_in_scope(scope, ns, last.ident.name));
                if let Some(&(_, binding)) = found.first() {
                    privacy.extend(self.privacy_error(scope, binding, last.ident, import.module));
                } else {
                    // The name may be a macro or an attribute registered on
                    // the native module: those live outside the type/value
                    // namespaces but are valid import targets, for the
                    // attributes that name them.
                    let segments: Vec<&str> = path
                        .segments
                        .iter()
                        .map(|s| s.ident.name.as_str())
                        .collect();
                    if matches!(import.start, UseStart::Scope)
                        && (self.natives.macro_expander(&segments).is_some()
                            || self.natives.attribute_kind(&segments).is_some())
                    {
                        self.res.insert(path.id, Res::Err);
                        self.use_segments.insert(path.id, segment_res);
                        return Ok(());
                    }
                    let scope_path = self.def_path(scope);
                    return Err(Some(unresolved_import(
                        tree,
                        last.ident,
                        format!("no `{}` in `{scope_path}`", last.ident.name),
                    )));
                }
                found
            }
            (None, segments) => {
                let last = segments.last().expect("paths have a segment").ident;
                let found = namespaces(|ns| self.lookup_in_module(import.module, ns, last.name));
                if found.is_empty() {
                    let label = format!("no `{}` in scope", last.name);
                    return Err(Some(
                        unresolved_import(tree, last, label).with_note(file_use_hint(tree)),
                    ));
                }
                found
            }
        };

        self.diags.extend(privacy);
        let namespaces: Vec<_> = found.iter().map(|&(ns, _)| ns).collect();
        let name = tree.binding();
        let binding = Binding {
            res: found[0].1.res,
            vis: import.vis,
            span: Some(name.span),
        };
        self.declare(import.module, &namespaces, name, binding);
        self.res.insert(path.id, found[0].1.res);
        *segment_res.last_mut().expect("paths have a segment") = Some(found[0].1.res);
        self.use_segments.insert(path.id, segment_res);
        Ok(())
    }
}

/// The namespaces in which `lookup` finds a binding, type first.
fn namespaces(mut lookup: impl FnMut(Namespace) -> Option<Binding>) -> Vec<(Namespace, Binding)> {
    [Namespace::Type, Namespace::Value]
        .into_iter()
        .filter_map(|ns| lookup(ns).map(|binding| (ns, binding)))
        .collect()
}

fn unresolved_import(tree: &UseTree, last: xur_span::Ident, label: String) -> Diag {
    Diag::error(
        format!("unresolved import `{}`", written_path(tree)),
        last.span,
    )
    .with_label(last.span, label)
}

/// What to write to load the script file a path from an unknown name may
/// have been meant for: `use proxies;` → `use ::proxies;`.
fn file_use_hint(tree: &UseTree) -> String {
    let rename = match tree.rename {
        Some(name) => format!(" as {name}"),
        None => String::new(),
    };
    format!(
        "to load a script file write `use ::{}{rename};`",
        written_path(tree)
    )
}
