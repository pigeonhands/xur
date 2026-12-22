//! Declaring items in scopes (rustc's `build_reduced_graph`).

use xur_ast::{
    Attribute, Expr, ExprKind, Impl, Item, ItemKind, Lit, LitKind, MetaItem, MetaItemInner,
    MetaItemKind, TyKind, UnOp, VariantData, Visibility,
};
use xur_errors::Diag;
use xur_span::{Ident, Symbol};

use crate::attributes::{AttrInput, AttrLit, AttrTarget};
use crate::def::{DefData, DefId, DefKind, Namespace, Res};
use crate::imports::UseImport;
use crate::loader::ModuleIdx;
use crate::loader::static_import;
use crate::scope::{Binding, Vis};
use crate::{Resolver, create_scoped_def};

impl<'a> Resolver<'a> {
    /// Declares every module's top-level items in the module's scope, and
    /// queues its `use` declarations.
    pub(crate) fn collect_items(&mut self, modules: &[ModuleIdx]) {
        let krate = self.krate;
        for &idx in modules {
            let (module, loaded) = (self.module_def(idx), krate.module(idx));
            self.collect_attributes(AttrTarget::Module(module), &loaded.ast.attrs);
            for item in &loaded.ast.items {
                let vis = vis(item.vis);
                if let ItemKind::Use(trees) = &item.kind {
                    for tree in trees {
                        self.pending_imports.push(UseImport { module, tree, vis });
                    }
                    continue;
                }
                for (namespaces, ident, res) in self.define_item(module, module, item) {
                    let binding = Binding {
                        res,
                        vis,
                        span: Some(ident.span),
                    };
                    self.declare(module, namespaces, ident, binding);
                }
            }
        }
    }

    /// Creates the definitions for `item`, whose parent is `parent` and
    /// which is in `module`, and returns the names it introduces. `use`
    /// declarations introduce no names here; see [`Resolver::resolve_imports`].
    pub(crate) fn define_item(
        &mut self,
        parent: DefId,
        module: DefId,
        item: &Item,
    ) -> Vec<(&'static [Namespace], Ident, Res)> {
        let mut names = Vec::new();
        match &item.kind {
            // Imports and impls introduce no names of their own; see
            // `resolve_imports` and `collect_impls`.
            ItemKind::Use(_) | ItemKind::Impl(_) => {}
            ItemKind::Const(konst) => match self.static_import_target(&konst.expr) {
                // `const math = std::import("...")` names a module, which is
                // both a value and a path prefix.
                Some(target) => {
                    let res = Res::Def(DefKind::Mod, target);
                    names.push((Namespace::BOTH, konst.ident, res));
                }
                None => {
                    let res = self.create_def(item, DefKind::Const, konst.ident, parent);
                    names.push((Namespace::VALUE, konst.ident, res));
                }
            },
            ItemKind::Fn(func) => {
                let res = self.create_def(item, DefKind::Fn, func.ident, parent);
                if let Res::Def(_, def) = res {
                    self.collect_attributes(AttrTarget::Item(def), &item.attrs);
                }
                names.push((Namespace::VALUE, func.ident, res));
            }
            ItemKind::Struct(ident, _, data) => {
                let data_def = DefData {
                    kind: DefKind::Struct,
                    name: ident.name,
                    parent: Some(parent),
                    span: Some(ident.span),
                };
                let def =
                    create_scoped_def(&mut self.defs, &mut self.scopes, data_def, Some(module));
                self.node_defs.insert(item.id, def);
                self.collect_attributes(AttrTarget::Item(def), &item.attrs);
                if let VariantData::Struct(fields) | VariantData::Tuple(fields) = data {
                    for (i, field) in fields.iter().enumerate() {
                        self.collect_attributes(AttrTarget::Field(def, i as u32), &field.attrs);
                    }
                }
                let res = Res::Def(DefKind::Struct, def);
                // Tuple and unit structs also name their constructor.
                let namespaces = match data {
                    VariantData::Struct(_) => Namespace::TYPE,
                    VariantData::Tuple(_) | VariantData::Unit => Namespace::BOTH,
                };
                names.push((namespaces, *ident, res));
            }
            ItemKind::Enum(ident, _, def) => {
                let data = DefData {
                    kind: DefKind::Enum,
                    name: ident.name,
                    parent: Some(parent),
                    span: Some(ident.span),
                };
                let enum_def =
                    create_scoped_def(&mut self.defs, &mut self.scopes, data, Some(module));
                self.node_defs.insert(item.id, enum_def);
                self.collect_attributes(AttrTarget::Item(enum_def), &item.attrs);
                names.push((Namespace::TYPE, *ident, Res::Def(DefKind::Enum, enum_def)));

                let mut next_discriminant = find_repr_attr(&item.attrs);
                for variant in &def.variants {
                    let def = self.defs.create(DefData {
                        kind: DefKind::Variant,
                        name: variant.ident.name,
                        parent: Some(enum_def),
                        span: Some(variant.ident.span),
                    });
                    self.node_defs.insert(variant.id, def);
                    if let Some(next) = &mut next_discriminant {
                        let value = match &variant.discriminant {
                            Some(disc) => eval_discriminant(disc),
                            None => Some(*next),
                        };
                        if let Some(v) = value {
                            self.repr_values.insert(def, v);
                            *next = v + 1;
                        }
                    }
                    let binding = Binding {
                        res: Res::Def(DefKind::Variant, def),
                        vis: Vis::Public,
                        span: Some(variant.ident.span),
                    };
                    self.declare(enum_def, Namespace::BOTH, variant.ident, binding);
                }
            }
        }
        names
    }

    fn create_def(&mut self, item: &Item, kind: DefKind, ident: Ident, parent: DefId) -> Res {
        let def = self.defs.create(DefData {
            kind,
            name: ident.name,
            parent: Some(parent),
            span: Some(ident.span),
        });
        self.node_defs.insert(item.id, def);
        Res::Def(kind, def)
    }

    /// Parses any registered attributes on `attrs` and records their values on
    /// `target`. Unregistered attributes are left for their legacy handlers.
    fn collect_attributes(&mut self, target: AttrTarget, attrs: &[Attribute]) {
        let natives = self.natives;
        for attr in attrs {
            let Some(name) = attr.meta.path.as_ident().map(|i| i.name) else {
                continue;
            };
            let name_str = name.as_str();
            if natives.attribute_kind(&[name_str]).is_none() {
                // An unrecognized inner (module) attribute is a mistake worth
                // reporting — these are declarative switches (e.g. a typo'd
                // `#![disable_jt]`) whose silent loss would be a footgun. An
                // unknown attribute on an item stays silently skipped, as
                // before, since items carry attributes meant for other tools.
                if matches!(target, AttrTarget::Module(_)) {
                    self.diags.push(Diag::error(
                        format!("unknown top-level attribute `#![{name_str}]`"),
                        attr.span,
                    ));
                }
                continue;
            }
            let input = attr_input(&attr.meta);
            match natives.parse_attribute(&[name_str], &input) {
                Some(Ok(value)) => {
                    self.attributes
                        .entry(target)
                        .or_default()
                        .insert(name, value);
                }
                Some(Err(err)) => {
                    let span = err.span.unwrap_or(attr.span);
                    self.diags.push(Diag::error(
                        format!("invalid `#[{name_str}]`: {}", err.message),
                        span,
                    ));
                }
                None => {}
            }
        }
    }

    /// The module `expr` loads, if it is `std::import` with a literal path.
    pub(crate) fn static_import_target(&self, expr: &Expr) -> Option<DefId> {
        let (callee, _, _) = static_import(expr)?;
        self.krate
            .modules
            .iter()
            .find_map(|module| module.imports.get(&callee))
            .map(|&idx| self.module_def(idx))
    }

    /// Declares `ident` in `namespaces` of the scope of `scope`. A clash is
    /// reported once, however many namespaces it occurs in.
    pub(crate) fn declare(
        &mut self,
        scope: DefId,
        namespaces: &[Namespace],
        ident: Ident,
        binding: Binding,
    ) {
        let scope_data = self.scopes.get_mut(&scope).expect("declaring in a scope");
        let clash = namespaces
            .iter()
            .filter_map(|&ns| {
                scope_data
                    .insert(ns, ident.name, binding)
                    .err()
                    .map(|existing| (ns, existing))
            })
            .collect::<Vec<_>>();
        if let Some(&(ns, existing)) = clash.first() {
            let is_injected_builtin = existing.span.is_none()
                && matches!(existing.res, Res::Def(DefKind::NativeFn(_), _));
            if is_injected_builtin {
                let scope_data = self.scopes.get_mut(&scope).expect("declaring in a scope");
                scope_data.replace(ns, ident.name, binding);
            } else {
                self.report(duplicate_definition(ident, existing, ns));
            }
        }
    }
}

fn vis(vis: Visibility) -> Vis {
    match vis {
        Visibility::Public(_) => Vis::Public,
        Visibility::Inherited => Vis::Private,
    }
}

fn duplicate_definition(ident: Ident, existing: Binding, ns: Namespace) -> Diag {
    let name = ident.name;
    let mut diag = Diag::error(
        format!("the name `{name}` is defined multiple times"),
        ident.span,
    )
    .with_label(ident.span, format!("`{name}` redefined here"));
    if let Some(span) = existing.span {
        let descr = existing.res.descr();
        diag = diag.with_label(
            span,
            format!("previous definition of the {descr} `{name}` here"),
        );
    }
    diag.with_note(format!(
        "`{name}` must be defined only once in the {} namespace of this module",
        ns.descr()
    ))
}

impl Resolver<'_> {
    /// Declares the functions of every top-level `impl` block in `modules`
    /// in the scope of the struct or enum it is for. Runs after imports, as
    /// the type may be imported.
    pub(crate) fn collect_impls(&mut self, modules: &[ModuleIdx]) {
        let krate = self.krate;
        for &idx in modules {
            let module = self.module_def(idx);
            for item in &krate.module(idx).ast.items {
                if let ItemKind::Impl(imp) = &item.kind {
                    self.collect_impl(module, item, imp);
                }
            }
        }
    }

    fn collect_impl(&mut self, module: DefId, item: &Item, imp: &Impl) {
        let self_res = match &imp.self_ty.kind {
            TyKind::Path(path) => self.resolve_module_level_path(module, path, Namespace::Type),
            _ => Res::Err,
        };
        self.impl_self_tys.insert(item.id, self_res);
        let ty = match self_res {
            Res::Def(DefKind::Struct | DefKind::Enum, ty) => ty,
            Res::Err => return,
            _ => {
                let span = imp.self_ty.span;
                self.report(
                    Diag::error(
                        "`impl` blocks can only add functions to structs and enums",
                        span,
                    )
                    .with_label(span, format!("this is a {}", self_res.descr())),
                );
                return;
            }
        };
        for fn_item in &imp.items {
            let ItemKind::Fn(func) = &fn_item.kind else {
                continue;
            };
            let res = self.create_def(fn_item, DefKind::Fn, func.ident, ty);
            if let Res::Def(_, def) = res {
                self.collect_attributes(AttrTarget::Item(def), &fn_item.attrs);
            }
            let binding = Binding {
                res,
                vis: vis(fn_item.vis),
                span: Some(func.ident.span),
            };
            self.declare(ty, Namespace::VALUE, func.ident, binding);
        }
    }
}

impl Resolver<'_> {
    /// Injects `from_str`, `len` and `values` into every enum that doesn't
    /// already define them. Runs after `collect_impls` so user-defined
    /// functions take priority. Each enum is handled once, the first time
    /// it is seen: the provider registers new functions on every request.
    pub(crate) fn inject_enum_builtins(&mut self) {
        let enum_defs: Vec<DefId> = self
            .defs
            .iter()
            .skip(self.enum_builtins_checked)
            .filter_map(|(id, data)| {
                let is_enum = match data.kind {
                    DefKind::Enum => true,
                    DefKind::NativeType(_) => self.scopes.get(&id).is_some_and(|scope| {
                        scope
                            .iter(Namespace::Value)
                            .any(|(_, b)| matches!(b.res, Res::Def(DefKind::NativeVariant(_), _)))
                    }),
                    _ => false,
                };
                is_enum.then_some(id)
            })
            .collect();
        // Definitions are only ever appended, and the functions created
        // below are not enums, so everything up to here has been looked at.
        self.enum_builtins_checked = self.defs.len();

        for enum_def in enum_defs {
            let builtins = self.natives.register_enum_builtins(enum_def);
            for decl in builtins {
                let name = Symbol::intern(&decl.name);
                let scope = self.scopes.get_mut(&enum_def).expect("enum has a scope");
                if scope.get(Namespace::Value, name).is_some() {
                    continue;
                }
                let kind = DefKind::NativeFn(decl.id);
                let fn_def = self.defs.create(DefData {
                    kind,
                    name,
                    parent: Some(enum_def),
                    span: None,
                });
                let binding = Binding {
                    res: Res::Def(kind, fn_def),
                    vis: Vis::Public,
                    span: None,
                };
                let _ = scope.insert(Namespace::Value, name, binding);
            }
        }
    }
}

/// Normalizes a `#[name(...)]` meta into facet-free [`AttrInput`] for the
/// runtime parser: bare words into `words`, `k = lit` into `pairs`, plain
/// literals into `args`.
fn attr_input(meta: &MetaItem) -> AttrInput {
    let mut input = AttrInput {
        span: Some(meta.span),
        ..AttrInput::default()
    };
    if let MetaItemKind::List(items) = &meta.kind {
        for inner in items {
            let m = match inner {
                MetaItemInner::MetaItem(m) => m,
                MetaItemInner::Lit(lit) => {
                    input.args.push(attr_lit(lit));
                    continue;
                }
            };
            let Some(key) = m.path.as_ident().map(|i| i.name.to_string()) else {
                continue;
            };
            match &m.kind {
                MetaItemKind::Word => input.words.push(key),
                MetaItemKind::NameValue(lit) => input.pairs.push((key, attr_lit(lit))),
                MetaItemKind::List(_) => {}
            }
        }
    }
    input
}

fn attr_lit(lit: &Lit) -> AttrLit {
    match &lit.kind {
        // An attribute holds an `i64`: a literal above `i64::MAX` keeps its
        // 64 bits, as the `u64` it is.
        LitKind::Int(n) => AttrLit::Int(*n as i64),
        LitKind::Str(s) => AttrLit::Str(s.to_string()),
        LitKind::Bool(b) => AttrLit::Bool(*b),
        LitKind::Float(s) => AttrLit::Float(s.as_str().parse().unwrap_or(0.0)),
        LitKind::ByteStr(_) | LitKind::Err => AttrLit::Int(0),
    }
}

fn find_repr_attr(attrs: &[Attribute]) -> Option<i64> {
    for attr in attrs {
        let segments = &attr.meta.path.segments;
        if segments.len() != 1 || segments[0].ident.name.as_str() != "repr" {
            continue;
        }
        if let MetaItemKind::List(items) = &attr.meta.kind {
            for item in items {
                if let xur_ast::MetaItemInner::MetaItem(meta) = item {
                    let name = meta.path.segments.last().map(|s| s.ident.name.as_str());
                    if matches!(
                        name,
                        Some("u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64")
                    ) {
                        return Some(0);
                    }
                }
            }
        }
    }
    None
}

fn eval_discriminant(expr: &Expr) -> Option<i64> {
    match &expr.kind {
        ExprKind::Lit(lit) => match lit.kind {
            LitKind::Int(i) => i64::try_from(i).ok(),
            _ => None,
        },
        ExprKind::Unary(UnOp::Neg, inner) => eval_discriminant(inner).map(|v| -v),
        _ => None,
    }
}
