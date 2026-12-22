//! What the VM derives once about each struct and enum variant.
//!
//! A typed parameter, a `?` or a coercion asks the same questions about a
//! value's constructor every time: which type it builds, which fields carry
//! a type parameter, what its attributes say. The answers follow from the
//! definition alone, so they are worked out on first use and kept: by
//! [`Shared`] for the life of the program, and by each interpreter in a
//! small cache in front of that.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use xur_ast::{Attribute, LitKind, MetaItemInner, MetaItemKind, VariantData};
use xur_resolve::{DefId, DefKind, ItemIndex, ItemRef, Namespace, Program, Res};
use xur_span::Symbol;

use crate::Shared;

/// The facts about one struct or enum variant.
#[derive(Debug)]
pub(crate) struct CtorFacts {
    /// The type of the values the constructor builds: the struct itself, or
    /// the enum a variant belongs to.
    pub(crate) ty: DefId,
    /// How values are built: the number of fields, and whether they are
    /// named.
    pub(crate) shape: CtorShape,
    /// For each field, which of the type's parameters its type is, when it
    /// is a bare one (`T`): the fields a type argument (`Option<Game>`)
    /// checks.
    pub(crate) field_type_params: Box<[Option<usize>]>,
    /// Whether a record converted to the struct must supply every field
    /// (`#[coerce(strict)]`).
    pub(crate) coerce_strict: bool,
    /// What `?` does with a value built by the constructor.
    pub(crate) try_role: TryRole,
}

/// The fields a constructor takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CtorShape {
    /// No fields: the name is the value.
    Unit,
    /// This many positional fields: `Name(a, b)`.
    Tuple(usize),
    /// Named fields: `Name { a, b }`.
    Named,
}

/// What `?` does with a value, by its constructor.
#[derive(Debug)]
pub(crate) enum TryRole {
    /// The variant its enum's `#[try(unwrap = "..")]` names: `?` yields its
    /// first field.
    Unwrap,
    /// Another variant of such an enum: `?` returns the value.
    Return,
    /// `?` doesn't apply, for the reason given.
    Invalid(String),
}

/// The facts found so far, by constructor.
#[derive(Default)]
pub(crate) struct CtorFactsTable {
    /// Entries are only ever inserted, never replaced or removed, so each
    /// `CtorFacts` lives as long as the table: [`Shared::ctor_facts`] relies
    /// on it.
    facts: RwLock<HashMap<DefId, Arc<CtorFacts>>>,
}

impl Shared {
    /// The facts about the struct or variant `ctor`, borrowed for as long as
    /// `self` lives.
    pub(crate) fn ctor_facts(&self, ctor: DefId) -> &CtorFacts {
        let table = &self.ctor_facts.facts;
        let found = crate::read(table).get(&ctor).map(Arc::as_ptr);
        let facts = match found {
            Some(facts) => facts,
            None => {
                let facts = self.with_world(|program, items| derive(program, items, ctor));
                let mut table = crate::write(table);
                Arc::as_ptr(table.entry(ctor).or_insert_with(|| Arc::new(facts)))
            }
        };
        // SAFETY: the table keeps its `Arc` of these facts until `self` is
        // dropped (entries are never replaced or removed, see
        // `CtorFactsTable::facts`), so they outlive the returned borrow of
        // `self`.
        unsafe { &*facts }
    }
}

/// Works out the facts about `ctor` from its definition.
fn derive(program: &Program, items: &ItemIndex, ctor: DefId) -> CtorFacts {
    let resolutions = program.resolutions();
    let def = resolutions.defs.get(ctor);
    let is_variant = def.kind == DefKind::Variant;
    let enum_def = if is_variant { def.parent } else { None };
    let (shape, field_type_params, coerce_strict) = match items.get(ctor) {
        Some(ItemRef::Ctor {
            data,
            generics,
            attrs,
            ..
        }) => {
            let fields: &[xur_ast::FieldDef] = match data {
                VariantData::Struct(fields) | VariantData::Tuple(fields) => fields,
                VariantData::Unit => &[],
            };
            let shape = match data {
                VariantData::Unit => CtorShape::Unit,
                VariantData::Tuple(fields) => CtorShape::Tuple(fields.len()),
                VariantData::Struct(_) => CtorShape::Named,
            };
            let params = fields
                .iter()
                .map(|field| xur_bytecode::field_type_param(resolutions, generics, &field.ty))
                .collect();
            (shape, params, is_coerce_strict(attrs))
        }
        Some(ItemRef::Fn { .. } | ItemRef::Const { .. } | ItemRef::Enum { .. }) | None => {
            (CtorShape::Named, Box::default(), false)
        }
    };
    let try_role = match enum_def {
        Some(enum_def) => try_role(program, items, ctor, enum_def),
        None => TryRole::Invalid("cannot apply `?` to this value".to_owned()),
    };
    CtorFacts {
        ty: enum_def.unwrap_or(ctor),
        shape,
        field_type_params,
        coerce_strict,
        try_role,
    }
}

/// What `?` does with the variant `ctor` of `enum_def`.
fn try_role(program: &Program, items: &ItemIndex, ctor: DefId, enum_def: DefId) -> TryRole {
    let resolutions = program.resolutions();
    let Some(ItemRef::Enum { attrs }) = items.get(enum_def) else {
        return TryRole::Invalid(
            "cannot apply `?`: type has no #[try(unwrap)] attribute".to_owned(),
        );
    };
    let Some(unwrap_name) = try_unwrap_variant(attrs) else {
        let name = resolutions.def_path(enum_def);
        return TryRole::Invalid(format!(
            "cannot apply `?` to `{name}`: add #[try(unwrap = VariantName)]"
        ));
    };
    let unwrap = resolutions.lookup(enum_def, Namespace::Value, Symbol::intern(unwrap_name));
    match unwrap {
        Some(Res::Def(DefKind::Variant, unwrap)) if unwrap == ctor => TryRole::Unwrap,
        Some(Res::Def(DefKind::Variant, _)) => TryRole::Return,
        _ => TryRole::Invalid(format!(
            "`?` attribute names variant `{unwrap_name}` which does not exist"
        )),
    }
}

/// The variant named by `#[try(unwrap = "Variant")]` among `attrs`.
fn try_unwrap_variant(attrs: &[Attribute]) -> Option<&str> {
    attrs
        .iter()
        .filter(|attr| is_named(attr, "try"))
        .find_map(|attr| {
            let MetaItemKind::List(items) = &attr.meta.kind else {
                return None;
            };
            items.iter().find_map(|item| match item {
                MetaItemInner::MetaItem(meta)
                    if meta
                        .path
                        .as_ident()
                        .is_some_and(|ident| ident.name.as_str() == "unwrap") =>
                {
                    match &meta.kind {
                        MetaItemKind::NameValue(lit) => match &lit.kind {
                            LitKind::Str(name) => Some(&**name),
                            _ => None,
                        },
                        _ => None,
                    }
                }
                _ => None,
            })
        })
}

/// Whether `attrs` has `#[coerce(strict)]`.
fn is_coerce_strict(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .filter(|attr| is_named(attr, "coerce"))
        .any(|attr| {
            matches!(&attr.meta.kind, MetaItemKind::List(items)
            if items.iter().any(|item| matches!(item,
                MetaItemInner::MetaItem(meta)
                    if meta.path.as_ident().is_some_and(|ident| ident.name.as_str() == "strict")
            )))
        })
}

/// Whether `attr` is `#[name]` or `#[name(..)]`.
fn is_named(attr: &Attribute, name: &str) -> bool {
    attr.meta
        .path
        .as_ident()
        .is_some_and(|ident| ident.name.as_str() == name)
}
