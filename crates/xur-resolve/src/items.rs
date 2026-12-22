//! Finding the syntax behind definitions.

use std::collections::HashMap;
use std::sync::Arc;

use crate::{BuiltinAttrs, DefId, ModuleIdx, Program, Resolutions};
use xur_ast::visit::{self, Visitor};
use xur_ast::{
    Attribute, ConstItem, FieldDef, Fn, Generics, Item, ItemKind, Module, NodeId, Variant,
    VariantData,
};

/// What lowering needs to know about a definition. The references point
/// into the modules' syntax trees, which the [`ItemIndex`] keeps alive.
#[derive(Debug, Clone, Copy)]
pub enum ItemRef<'ast> {
    Fn {
        item: &'ast Fn,
        attrs: &'ast [Attribute],
        module: ModuleIdx,
        impl_generics: Option<&'ast Generics>,
    },
    Const {
        item: &'ast ConstItem,
        module: ModuleIdx,
    },
    /// A struct or enum variant: the shape of its constructor, and the
    /// attributes written on it.
    Ctor {
        data: &'ast VariantData,
        attrs: &'ast [Attribute],
        /// For `#[repr(inttype)]` enum variants, the integer discriminant.
        repr_value: Option<i64>,
        /// The type parameters of the struct, or of a variant's enum, which
        /// the fields' types may name.
        generics: &'ast Generics,
    },
    /// An enum definition: its attributes (e.g. `#[try(unwrap = Ok)]`).
    Enum { attrs: &'ast [Attribute] },
}

/// Every function, constant and constructor of the loaded modules, by
/// definition. Updated as modules are imported.
///
/// The index shares ownership of each module's syntax tree, so its entries
/// stay valid for as long as the index does, whatever happens to the
/// [`Program`] they were indexed from.
#[derive(Debug, Default)]
pub struct ItemIndex {
    /// References into the trees held by `modules`; see [`ItemIndex::get`].
    items: HashMap<DefId, ItemRef<'static>>,
    /// The tree of each indexed module. Never removed from or replaced, so
    /// the references in `items` stay valid until the index is dropped.
    modules: Vec<Arc<Module>>,
    /// What the language's own attributes say on each function, struct,
    /// variant and enum that has any.
    builtin_attrs: HashMap<DefId, BuiltinAttrs>,
    /// What an item with none of them is given.
    no_builtin_attrs: BuiltinAttrs,
}

impl ItemIndex {
    pub fn new(program: &Program) -> Self {
        let mut index = Self::default();
        index.update(program);
        index
    }

    /// Indexes the modules loaded since the last update.
    pub fn update(&mut self, program: &Program) {
        let modules = &program.krate.modules;
        for (i, module) in modules.iter().enumerate().skip(self.modules.len()) {
            let ast = Arc::clone(&module.ast);
            // SAFETY: the reference points into the heap allocation of an
            // `Arc<Module>` that `self.modules` holds from here until the
            // index is dropped, and nothing mutates a shared `Module`. The
            // `'static` references derived from it are stored only in
            // `self.items`, which is dropped with `self.modules`, and are
            // only handed out shortened to a borrow of the index.
            let tree: &'static Module = unsafe { &*Arc::as_ptr(&ast) };
            self.modules.push(ast);
            let mut indexer = Indexer {
                resolutions: program.resolutions(),
                module: ModuleIdx(i),
                items: &mut self.items,
                builtin_attrs: &mut self.builtin_attrs,
                current_impl: None,
                current_enum_generics: None,
            };
            indexer.visit_module(tree);
        }
    }

    /// The syntax behind `def`, borrowed from the index.
    pub fn get(&self, def: DefId) -> Option<ItemRef<'_>> {
        self.items.get(&def).copied()
    }

    /// The fields of the struct or variant `def`, named or positional, in
    /// declaration order, or `None` if `def` has no fields.
    pub fn fields(&self, def: DefId) -> Option<&[FieldDef]> {
        match self.get(def)? {
            ItemRef::Ctor {
                data: VariantData::Struct(fields) | VariantData::Tuple(fields),
                ..
            } => Some(fields),
            _ => None,
        }
    }

    /// The named fields of the struct or variant `def`, in declaration
    /// order, or `None` if it has no named fields.
    pub fn named_fields(&self, def: DefId) -> Option<&[FieldDef]> {
        match self.get(def)? {
            ItemRef::Ctor {
                data: VariantData::Struct(fields),
                ..
            } => Some(fields),
            ItemRef::Ctor {
                data: VariantData::Unit,
                ..
            } => Some(&[]),
            _ => None,
        }
    }

    /// The attributes on the function, struct/variant, or enum `def`.
    pub fn attrs(&self, def: DefId) -> Option<&[Attribute]> {
        match self.get(def)? {
            ItemRef::Fn { attrs, .. } | ItemRef::Ctor { attrs, .. } | ItemRef::Enum { attrs } => {
                Some(attrs)
            }
            ItemRef::Const { .. } => None,
        }
    }

    /// What the language's own attributes (`#[repr(inttype)]`,
    /// `#[decorate(..)]`, `#[try(..)]`, `#[coerce(strict)]`) say on the
    /// function, struct, variant or enum `def`. A definition with none of
    /// them, or one that is not indexed, has them all unset.
    pub fn builtin_attrs(&self, def: DefId) -> &BuiltinAttrs {
        self.builtin_attrs
            .get(&def)
            .unwrap_or(&self.no_builtin_attrs)
    }

    /// The repr discriminant of a `#[repr(inttype)]` variant, if any.
    pub fn repr_value(&self, def: DefId) -> Option<i64> {
        match self.get(def)? {
            ItemRef::Ctor { repr_value, .. } => repr_value,
            _ => None,
        }
    }

    /// Every indexed definition.
    pub fn iter(&self) -> impl Iterator<Item = (DefId, ItemRef<'_>)> + '_ {
        self.items.iter().map(|(&def, &item)| (def, item))
    }
}

struct Indexer<'a> {
    resolutions: &'a Resolutions,
    module: ModuleIdx,
    items: &'a mut HashMap<DefId, ItemRef<'static>>,
    builtin_attrs: &'a mut HashMap<DefId, BuiltinAttrs>,
    current_impl: Option<&'static Generics>,
    /// When inside an enum, its type parameters.
    current_enum_generics: Option<&'static Generics>,
}

impl Indexer<'_> {
    fn add(&mut self, node: NodeId, item: ItemRef<'static>) {
        if let Some(&def) = self.resolutions.node_defs.get(&node) {
            let attrs = match item {
                ItemRef::Fn { attrs, .. }
                | ItemRef::Ctor { attrs, .. }
                | ItemRef::Enum { attrs } => attrs,
                ItemRef::Const { .. } => &[],
            };
            let builtin = BuiltinAttrs::read(attrs);
            if builtin != BuiltinAttrs::default() {
                self.builtin_attrs.insert(def, builtin);
            }
            self.items.insert(def, item);
        }
    }
}

/// Visits trees the index keeps alive; see [`ItemIndex::update`].
impl Visitor<'static> for Indexer<'_> {
    fn visit_item(&mut self, item: &'static Item) {
        let module = self.module;
        match &item.kind {
            ItemKind::Fn(func) => {
                let impl_generics = self.current_impl;
                self.add(
                    item.id,
                    ItemRef::Fn {
                        item: func,
                        attrs: &item.attrs,
                        module,
                        impl_generics,
                    },
                );
            }
            ItemKind::Const(konst) => self.add(
                item.id,
                ItemRef::Const {
                    item: konst,
                    module,
                },
            ),
            ItemKind::Struct(_, generics, data) => {
                let attrs = &item.attrs;
                self.add(
                    item.id,
                    ItemRef::Ctor {
                        data,
                        attrs,
                        repr_value: None,
                        generics,
                    },
                );
            }
            ItemKind::Enum(_, generics, _) => {
                self.add(item.id, ItemRef::Enum { attrs: &item.attrs });
                self.current_enum_generics = Some(generics);
                visit::walk_item(self, item);
                self.current_enum_generics = None;
                return;
            }
            ItemKind::Impl(imp) => {
                let saved = self.current_impl;
                self.current_impl = if imp.generics.params.is_empty() {
                    None
                } else {
                    Some(&imp.generics)
                };
                visit::walk_item(self, item);
                self.current_impl = saved;
                return;
            }
            ItemKind::Use(_) => {}
        }
        visit::walk_item(self, item);
    }

    fn visit_variant(&mut self, variant: &'static Variant) {
        let (data, attrs) = (&variant.data, &variant.attrs);
        let repr_value = self
            .resolutions
            .node_defs
            .get(&variant.id)
            .and_then(|def| self.resolutions.repr_values.get(def))
            .copied();
        self.add(
            variant.id,
            ItemRef::Ctor {
                data,
                attrs,
                repr_value,
                generics: self
                    .current_enum_generics
                    .expect("a variant is indexed inside its enum"),
            },
        );
        visit::walk_variant(self, variant);
    }
}
