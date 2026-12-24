//! Loading modules and resolving names.
//!
//! A [`Program`] is loaded from its root file and can grow at runtime as
//! further modules are imported. Each batch of new modules is resolved in
//! phases:
//! 1. The modules reachable through literal-path `std::import`s and through
//!    `use`s of script files (`use ::proxies;`, see [`use_path`]) are
//!    parsed, their files found through the program's
//!    [`FileLoader`](xur_span::FileLoader).
//! 2. Macros are expanded: the items an expander generates are parsed and
//!    added to the module of the item that asked for them.
//! 3. Every module's items are declared in its scope, the values of
//!    `#[repr(..)]` enum variants are worked out, and registered attributes
//!    are parsed.
//! 4. `use` declarations are resolved, repeatedly until no more make
//!    progress, since one import may depend on another. A `use` of a script
//!    file binds the module loaded in step 1, or an item of it.
//! 5. The functions of `impl` blocks are declared in their type's scope,
//!    and each enum is given the built-in functions it does not define.
//! 6. The names used inside items (bodies, types, patterns) are resolved
//!    against local scopes and then the module.
//!
//! Names only ever resolve statically. Members reached through a value
//! (`math.add`, `point.x`) are not names and are left for later stages.
//!
//! # Loading a program and asking what a name means
//!
//! ```
//! use std::path::Path;
//!
//! use xur_resolve::{NativeFnDecl, NativeFnId, NativeModule, Program};
//! use xur_span::MemoryFileLoader;
//!
//! let files = [
//!     ("main.xur", "use ::shapes;\nfn main() { shapes::area(2) }"),
//!     ("shapes.xur", "pub fn area(side: i64) -> i64 { side * side }"),
//! ];
//! // The native modules a program can name are described to the resolver; a
//! // runtime's registry does this for the whole standard library.
//! let std = NativeModule {
//!     name: "std".to_owned(),
//!     functions: vec![NativeFnDecl {
//!         name: "panic".to_owned(),
//!         id: NativeFnId(0),
//!         param_names: vec!["format".to_owned()],
//!     }],
//!     ..Default::default()
//! };
//! let (program, diags) = Program::load(
//!     Path::new("main.xur"),
//!     Box::new(MemoryFileLoader::new(files)),
//!     Box::new(vec![std]),
//!     None,
//! )
//! .unwrap();
//! assert!(diags.is_empty());
//!
//! // What the name written at a position means.
//! let root = program.krate.module(program.krate.root);
//! let position = root.ast.span.start + files[0].1.find("shapes::area").unwrap();
//! let resolutions = program.resolutions();
//! let name = resolutions.name_at(position).unwrap();
//! let res = resolutions.resolution_of(name.id).unwrap();
//! let meaning = resolutions.describe(res, &program.krate.source_map);
//! assert_eq!(meaning.as_deref(), Some("function shapes::area"));
//!
//! // The file a `use` loaded, and the files that load a file.
//! let shapes = program.module_at(Path::new("shapes.xur")).unwrap();
//! assert!(root.uses.values().all(|used| used.module == shapes));
//! assert_eq!(program.importers_of(Path::new("shapes.xur")), [Path::new("main.xur")]);
//! assert_eq!(program.project_root(), Path::new(""));
//! ```
//!
//! # Attributes
//!
//! Every reader of an attribute starts from [`NormalizedAttr`], the one
//! reading of its syntax: the input of a registered native attribute
//! ([`AttrInput`]), the arguments a macro is given
//! ([`macros::MacroArguments`]), and the attributes the language itself
//! reads, which an [`ItemIndex`] answers for by definition
//! ([`ItemIndex::builtin_attrs`]).

pub mod attributes;
mod builtin_attrs;
mod collect;
mod def;
pub(crate) mod expand;
mod ident;
mod imports;
mod items;
mod lang;
mod late;
mod loader;
pub mod macros;
mod names;
mod native;
mod natives;
mod normalized_attr;
mod parse_cache;
mod program;
mod repr;
mod rt_type;
mod scope;
pub mod use_path;

#[cfg(test)]
mod tests;

use std::any::Any;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use xur_ast::NodeId;
use xur_errors::Diag;
use xur_span::{Ident, Symbol};

pub use attributes::{AttrError, AttrInput, AttrLit, AttrTarget, AttributeKind};
pub use builtin_attrs::{BuiltinAttrs, DecoratorAttr};
pub use def::{DefData, DefId, DefKind, Definitions, Namespace, PrimTy, Res};
pub use items::{ItemIndex, ItemRef};
pub use lang::LangItems;
pub use loader::{Crate, LoadedModule, ModuleIdx, UseFile};
pub use names::{NameRef, names};
pub use native::{
    NativeFnDecl, NativeFnId, NativeModule, NativeProvider, NativeTypeDecl, NativeTypeId,
    NativeVariantDecl, NativeVariantKind,
};
pub use normalized_attr::{AttrName, NormalizedArgument, NormalizedArguments, NormalizedAttr};
pub use parse_cache::ParseCache;
pub use program::{Import, LoadOptions, Program};
pub use rt_type::{FloatKind, IntKind, RtType};

/// The name of the attribute [`Resolutions::has_dynamic_typing`] looks for.
pub const DYNAMIC_TYPING: &str = "dynamic_typing";

use imports::UseImport;
use scope::{Binding, Scope, Vis};

/// The results of name resolution, keyed by AST node.
#[derive(Debug)]
pub struct Resolutions {
    pub(crate) defs: Definitions,
    /// What each path and each identifier pattern refers to. A pattern that
    /// binds a variable resolves to [`Res::Local`] of itself.
    pub(crate) res: HashMap<NodeId, Res>,
    /// The name of each local variable, by the pattern that binds it.
    pub(crate) locals: HashMap<NodeId, Ident>,
    /// The definition created for each item, variant and generic parameter.
    pub(crate) node_defs: HashMap<NodeId, DefId>,
    /// The module definition of each loaded file, by [`ModuleIdx`].
    pub(crate) module_defs: Vec<DefId>,
    /// File modules whose name is left out of [`Resolutions::def_path`]: the
    /// root module and the prelude.
    unnamed_modules: Vec<DefId>,
    /// The names declared in each module and enum.
    scopes: HashMap<DefId, Scope>,
    /// The top-level native modules, such as `std`, by name.
    native_roots: HashMap<Symbol, DefId>,
    /// Lazy native modules not yet expanded, with their paths.
    lazy_natives: HashMap<DefId, Vec<String>>,
    /// Repr enum variants (native and xur-defined), keyed by their DefId.
    pub(crate) repr_values: HashMap<DefId, i64>,
    /// Parsed values of registered attributes, keyed by the node they are on
    /// and the attribute name. The value is the `#[derive(Facet)]` type the
    /// attribute was registered with, type-erased (downcast via
    /// [`Resolutions::attribute`]).
    attributes: HashMap<AttrTarget, HashMap<Symbol, Arc<dyn Any + Send + Sync>>>,
    /// How many of `defs` have been considered for the enum built-ins
    /// (`from_str`, `len`, `values`), which each enum is given once.
    enum_builtins_checked: usize,
    /// Where every name is written, for [`Resolutions::name_at`].
    name_index: names::NameIndex,
    /// What each segment of each `use` path resolved to, by the path's
    /// node id, for [`Resolutions::use_segment_res`].
    use_segments: HashMap<NodeId, Vec<Option<Res>>>,
}

impl Resolutions {
    /// Resolutions with nothing but the native modules `natives`.
    fn new(natives: &[NativeModule]) -> Self {
        let mut defs = Definitions::default();
        let mut scopes = HashMap::new();
        let mut lazy_natives = HashMap::new();
        let mut repr_values = HashMap::new();
        let native_roots = natives::declare(
            &mut defs,
            &mut scopes,
            &mut lazy_natives,
            &mut repr_values,
            natives,
        );
        Self {
            defs,
            res: HashMap::new(),
            locals: HashMap::new(),
            node_defs: HashMap::new(),
            module_defs: Vec::new(),
            unnamed_modules: Vec::new(),
            scopes,
            native_roots,
            lazy_natives,
            repr_values,
            attributes: HashMap::new(),
            enum_builtins_checked: 0,
            name_index: names::NameIndex::default(),
            use_segments: HashMap::new(),
        }
    }

    /// Empty resolutions with no definitions. For lookups that only need
    /// the registry (no xur-defined types).
    pub fn empty() -> Self {
        Self {
            defs: Definitions::default(),
            res: HashMap::new(),
            locals: HashMap::new(),
            node_defs: HashMap::new(),
            module_defs: Vec::new(),
            unnamed_modules: Vec::new(),
            scopes: HashMap::new(),
            native_roots: HashMap::new(),
            lazy_natives: HashMap::new(),
            repr_values: HashMap::new(),
            attributes: HashMap::new(),
            enum_builtins_checked: 0,
            name_index: names::NameIndex::default(),
            use_segments: HashMap::new(),
        }
    }

    /// Every definition of the program.
    pub fn definitions(&self) -> &Definitions {
        &self.defs
    }

    /// What the path or identifier pattern `node` refers to. A pattern that
    /// binds a variable resolves to [`Res::Local`] of itself. `None` for a
    /// node that is neither, and for a name that did not resolve.
    pub fn resolution_of(&self, node: NodeId) -> Option<Res> {
        self.res.get(&node).copied()
    }

    /// The name of the local variable bound by the pattern `binding`.
    pub fn local_of(&self, binding: NodeId) -> Option<Ident> {
        self.locals.get(&binding).copied()
    }

    /// Every local variable: the pattern that binds it and its name.
    pub fn local_bindings(&self) -> impl Iterator<Item = (NodeId, Ident)> + '_ {
        self.locals.iter().map(|(&binding, &name)| (binding, name))
    }

    /// The definition created for the item, variant or generic parameter
    /// `node`.
    pub fn def_of_node(&self, node: NodeId) -> Option<DefId> {
        self.node_defs.get(&node).copied()
    }

    /// The module definition of the loaded file `module`.
    ///
    /// # Panics
    ///
    /// If `module` is not a module of the program these resolutions are of.
    pub fn module_def(&self, module: ModuleIdx) -> DefId {
        self.module_defs[module.0]
    }

    /// The module definition of each loaded file, by [`ModuleIdx`].
    pub fn module_defs(&self) -> &[DefId] {
        &self.module_defs
    }

    /// The integer value of the `#[repr(inttype)]` enum variant `variant`,
    /// native or defined in a script.
    pub fn repr_value_of(&self, variant: DefId) -> Option<i64> {
        self.repr_values.get(&variant).copied()
    }

    /// Every `#[repr(inttype)]` enum variant with its integer value, in no
    /// particular order.
    pub fn repr_variants(&self) -> impl Iterator<Item = (DefId, i64)> + '_ {
        self.repr_values
            .iter()
            .map(|(&variant, &value)| (variant, value))
    }

    /// The parsed value of attribute `name` on `target`, as its registered
    /// type `T` (the `#[derive(Facet)]` type it was registered with).
    pub fn attribute<T: Any>(&self, target: AttrTarget, name: &str) -> Option<&T> {
        self.attributes
            .get(&target)?
            .get(&Symbol::intern(name))?
            .downcast_ref::<T>()
    }

    /// Whether the file `def` is in, or is the module of, says
    /// `#![dynamic_typing]`: its variables without a written type may change
    /// type.
    pub fn has_dynamic_typing(&self, def: DefId) -> bool {
        let mut module = def;
        loop {
            let definition = self.definitions().get(module);
            match definition.parent {
                Some(parent) if !matches!(definition.kind, DefKind::Mod) => module = parent,
                _ => break,
            }
        }
        self.attributes
            .get(&AttrTarget::Module(module))
            .is_some_and(|attributes| attributes.contains_key(&Symbol::intern(DYNAMIC_TYPING)))
    }

    /// What segment `segment` (from 0) of the `use` path with node id
    /// `path` (a [`UseTree`](xur_ast::UseTree)'s `path.id`) names: `std`,
    /// `std::io` and `std::io::println` for the three segments of
    /// `use std::io::println;`.
    ///
    /// In a path that names a script file, the segment that names the file
    /// is the file's module ([`UseFile::file_segments`] says which), the
    /// segments after it are the items, and the directory segments before
    /// it name nothing and give `None`. `None` also for a segment the
    /// resolver did not reach because an earlier one failed, and for a
    /// `path` that is not a `use` path.
    pub fn use_segment_res(&self, path: NodeId, segment: usize) -> Option<Res> {
        *self.use_segments.get(&path)?.get(segment)?
    }

    /// The path a definition is known by, e.g. `std::io::println`,
    /// `math::div` or `Result::Ok`. Items of the root module and the prelude
    /// are written without a module prefix.
    pub fn def_path(&self, id: DefId) -> String {
        format_def_path(&self.defs, &self.unnamed_modules, id)
    }

    /// The binding of `name` in namespace `ns` declared directly in the
    /// module or type `scope`.
    pub fn lookup(&self, scope: DefId, ns: Namespace, name: Symbol) -> Option<Res> {
        Some(self.scopes.get(&scope)?.get(ns, name)?.res)
    }

    /// The function `name` of the struct, enum or native type `ty`: from an
    /// `impl` block, or registered with a native type. For dispatching
    /// `value.name()` at runtime.
    pub fn assoc_fn(&self, ty: DefId, name: Symbol) -> Option<Res> {
        match self.scopes.get(&ty)?.get(Namespace::Value, name)?.res {
            res @ Res::Def(DefKind::Fn | DefKind::NativeFn(_), _) => Some(res),
            _ => None,
        }
    }

    /// Every name declared in `scope` in namespace `ns`.
    pub fn scope_entries(&self, scope: DefId, ns: Namespace) -> Vec<(Symbol, Res)> {
        let Some(s) = self.scopes.get(&scope) else {
            return Vec::new();
        };
        s.iter(ns).map(|(name, b)| (name, b.res)).collect()
    }

    /// Every name declared in `scope` in namespace `ns` that may be named
    /// from module `from`: all names when `scope` belongs to `from`, and
    /// only the public ones otherwise. Mirrors the privacy check applied to
    /// `scope::name` paths, so completion only offers reachable names.
    pub fn accessible_entries(
        &self,
        scope: DefId,
        ns: Namespace,
        from: DefId,
    ) -> Vec<(Symbol, Res)> {
        let Some(s) = self.scopes.get(&scope) else {
            return Vec::new();
        };
        let own_module = s.module == from;
        s.iter(ns)
            .filter(|(_, b)| own_module || b.vis == Vis::Public)
            .map(|(name, b)| (name, b.res))
            .collect()
    }

    /// The definition of a top-level root module by name (e.g. `std`).
    pub fn root_module(&self, name: Symbol) -> Option<DefId> {
        self.native_roots.get(&name).copied()
    }

    /// All top-level root modules (currently native; will include packages).
    pub fn root_modules(&self) -> impl Iterator<Item = (Symbol, DefId)> + '_ {
        self.native_roots.iter().map(|(&name, &def)| (name, def))
    }

    /// Make every top-level binding declared in module `from` visible
    /// everywhere by copying it into the prelude scope `prelude` as public.
    /// Used by the REPL so a later entry sees an earlier entry's definitions
    /// unqualified; re-binding a name overwrites the earlier one (shadowing).
    pub(crate) fn promote_to_prelude(&mut self, from: DefId, prelude: DefId) {
        for ns in [Namespace::Type, Namespace::Value] {
            let entries: Vec<(Symbol, Binding)> = match self.scopes.get(&from) {
                Some(scope) => scope.iter(ns).collect(),
                None => continue,
            };
            let Some(prelude_scope) = self.scopes.get_mut(&prelude) else {
                continue;
            };
            for (name, binding) in entries {
                prelude_scope.replace(
                    ns,
                    name,
                    Binding {
                        vis: Vis::Public,
                        ..binding
                    },
                );
            }
        }
    }

    /// Every function of the struct, enum or native type `ty`, in the order
    /// they were defined.
    pub fn assoc_fns(&self, ty: DefId) -> Vec<(Symbol, DefId)> {
        let Some(scope) = self.scopes.get(&ty) else {
            return Vec::new();
        };
        let mut fns: Vec<_> = scope
            .iter(Namespace::Value)
            .filter_map(|(name, binding)| match binding.res {
                Res::Def(DefKind::Fn | DefKind::NativeFn(_), def) => Some((name, def)),
                _ => None,
            })
            .collect();
        fns.sort_by_key(|&(_, def)| def);
        fns
    }
}

/// Resolves the modules `new` of `krate`, which were added since
/// `resolutions` was last updated.
fn resolve_modules(
    krate: &Crate,
    natives: &dyn NativeProvider,
    resolutions: Resolutions,
    new: Range<usize>,
) -> (Resolutions, Vec<Diag>) {
    let mut resolver = Resolver::resume(krate, natives, resolutions);
    let new: Vec<_> = new.map(ModuleIdx).collect();
    resolver.declare_modules(&new);
    resolver.collect_items(&new);
    resolver.resolve_imports();
    resolver.collect_impls(&new);
    resolver.inject_enum_builtins();
    resolver.resolve_bodies(&new);
    resolver.inject_enum_builtins();
    let new_names = new.iter().flat_map(|&idx| names(&krate.module(idx).ast));
    resolver.name_index.extend(new_names);
    resolver.suspend()
}

struct Resolver<'a> {
    krate: &'a Crate,
    natives: &'a dyn NativeProvider,
    defs: Definitions,
    /// The names declared in each module and enum.
    scopes: HashMap<DefId, Scope>,
    res: HashMap<NodeId, Res>,
    locals: HashMap<NodeId, Ident>,
    node_defs: HashMap<NodeId, DefId>,
    module_defs: Vec<DefId>,
    native_roots: HashMap<Symbol, DefId>,
    lazy_natives: HashMap<DefId, Vec<String>>,
    repr_values: HashMap<DefId, i64>,
    attributes: HashMap<AttrTarget, HashMap<Symbol, Arc<dyn Any + Send + Sync>>>,
    enum_builtins_checked: usize,
    name_index: names::NameIndex,
    use_segments: HashMap<NodeId, Vec<Option<Res>>>,
    /// What each module's `use` declarations import, by the name imported:
    /// where a bare attribute name is looked up.
    attribute_imports: HashMap<DefId, HashMap<String, Vec<String>>>,
    /// `use` declarations not yet resolved.
    pending_imports: Vec<UseImport<'a>>,
    /// What the type of each `impl` block resolved to, by the impl item.
    impl_self_tys: HashMap<NodeId, Res>,
    diags: Vec<Diag>,
}

impl<'a> Resolver<'a> {
    /// Picks up resolution where `resolutions` left off.
    fn resume(krate: &'a Crate, natives: &'a dyn NativeProvider, resolutions: Resolutions) -> Self {
        let Resolutions {
            defs,
            res,
            locals,
            node_defs,
            module_defs,
            unnamed_modules: _,
            scopes,
            native_roots,
            lazy_natives,
            repr_values,
            attributes,
            enum_builtins_checked,
            name_index,
            use_segments,
        } = resolutions;
        Self {
            krate,
            natives,
            defs,
            scopes,
            res,
            locals,
            node_defs,
            module_defs,
            native_roots,
            lazy_natives,
            repr_values,
            attributes,
            enum_builtins_checked,
            name_index,
            use_segments,
            attribute_imports: HashMap::new(),
            pending_imports: Vec::new(),
            impl_self_tys: HashMap::new(),
            diags: Vec::new(),
        }
    }

    /// Creates the module definitions of the newly loaded modules `new`.
    fn declare_modules(&mut self, new: &[ModuleIdx]) {
        for &idx in new {
            debug_assert_eq!(
                idx.0,
                self.module_defs.len(),
                "modules are resolved in order"
            );
            let module = self.krate.module(idx);
            let data = DefData {
                kind: DefKind::Mod,
                name: module.name,
                parent: None,
                span: Some(module.ast.span),
            };
            let def = create_scoped_def(&mut self.defs, &mut self.scopes, data, None);
            self.module_defs.push(def);
        }
    }

    fn module_def(&self, idx: ModuleIdx) -> DefId {
        self.module_defs[idx.0]
    }

    fn prelude(&self) -> Option<DefId> {
        self.krate.prelude.map(|idx| self.module_def(idx))
    }

    fn report(&mut self, diag: Diag) {
        self.diags.push(diag);
    }

    fn scope(&self, def: DefId) -> &Scope {
        &self.scopes[&def]
    }

    /// Declares the contents of `scope` if it is a lazy native module not
    /// yet expanded. Called before looking names up inside a scope.
    fn expand_lazy(&mut self, scope: DefId) {
        if let Some(path) = self.lazy_natives.remove(&scope) {
            let contents = self.natives.expand(&path);
            natives::populate(
                &mut self.defs,
                &mut self.scopes,
                &mut self.lazy_natives,
                &mut self.repr_values,
                scope,
                path,
                &contents,
            );
        }
    }

    /// Hands the accumulated state back, with the diagnostics of this batch.
    fn suspend(self) -> (Resolutions, Vec<Diag>) {
        let unnamed_modules = [Some(self.krate.root), self.krate.prelude]
            .into_iter()
            .flatten()
            .filter_map(|idx| self.module_defs.get(idx.0).copied())
            .collect();
        let resolutions = Resolutions {
            defs: self.defs,
            res: self.res,
            locals: self.locals,
            node_defs: self.node_defs,
            module_defs: self.module_defs,
            unnamed_modules,
            scopes: self.scopes,
            native_roots: self.native_roots,
            lazy_natives: self.lazy_natives,
            repr_values: self.repr_values,
            attributes: self.attributes,
            enum_builtins_checked: self.enum_builtins_checked,
            name_index: self.name_index,
            use_segments: self.use_segments,
        };
        (resolutions, self.diags)
    }
}

/// Joins the names of `id` and its parents with `::`, leaving out the name
/// of an `unnamed` outermost module unless it is `id` itself.
fn format_def_path(defs: &Definitions, unnamed: &[DefId], id: DefId) -> String {
    let lineage = defs.lineage(id);
    let skip = usize::from(lineage.len() > 1 && unnamed.contains(&lineage[0]));
    let names: Vec<_> = lineage[skip..]
        .iter()
        .map(|&id| defs.get(id).name.as_str())
        .collect();
    names.join("::")
}

/// Creates a module or enum definition along with its (empty) scope.
/// `module` is the module an enum is declared in; `None` for a module
/// itself.
fn create_scoped_def(
    defs: &mut Definitions,
    scopes: &mut HashMap<DefId, Scope>,
    data: DefData,
    module: Option<DefId>,
) -> DefId {
    let def = defs.create(data);
    scopes.insert(def, Scope::new(module.unwrap_or(def)));
    def
}

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;
