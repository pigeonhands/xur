//! A function's complete written signature, for hosts that call script
//! functions with arguments they build (such as a form in a web page).
//!
//! Unlike [`RtType`](crate::RtType), which keeps only what a runtime check
//! needs, a [`TypeSig`] keeps everything written: list element types, the
//! fields of structs (recursively, with their attributes), the variants of
//! enums, and the type arguments of native types (`web::Slider<u8>`).

use xur_ast::{
    Attribute, FieldDef, FnRetTy, LitKind, MetaItem, MetaItemInner, MetaItemKind, PatKind, Ty,
    TyKind,
};
use xur_resolve::{DefId, DefKind, Namespace, PrimTy, Program, Res, Resolutions};
use xur_span::Symbol;

use crate::ItemIndex;
use crate::ir::RtType;
use crate::types::prim_rt_type;

/// A function's parameters and return type.
#[derive(Debug, Clone, PartialEq)]
pub struct FnSig {
    pub params: Vec<ParamSig>,
    pub ret: TypeSig,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParamSig {
    /// The parameter's name, or `_` for a pattern that isn't a plain name.
    pub name: String,
    pub ty: TypeSig,
}

/// A written type, in full.
#[derive(Debug, Clone, PartialEq)]
pub enum TypeSig {
    Unit,
    Bool,
    Str,
    Bytes,
    Map,
    /// An integer type and its range, e.g. `u8` (0 to 255).
    Int {
        name: &'static str,
        min: i128,
        max: i128,
    },
    Float {
        name: &'static str,
    },
    /// `[T]`
    List(Box<TypeSig>),
    /// `(A, B)`
    Tuple(Vec<TypeSig>),
    /// A user struct and its fields, in declaration order.
    Struct {
        def: DefId,
        name: String,
        fields: Vec<FieldSig>,
    },
    /// A user enum and its variants, in declaration order.
    Enum {
        def: DefId,
        name: String,
        variants: Vec<VariantSig>,
    },
    /// A type a native module registered, with any type arguments written
    /// after it (`Slider<u8>` has `[u8]`).
    Native {
        def: DefId,
        name: String,
        args: Vec<TypeSig>,
    },
    /// A struct met again inside its own fields; see the outer one for its
    /// fields.
    Recursive {
        def: DefId,
        name: String,
    },
    /// An inferred, generic, pointer, function or record type: anything.
    Any,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldSig {
    /// The field's name, or its position for a tuple struct.
    pub name: String,
    pub ty: TypeSig,
    /// The attributes written on the field, e.g. `#[range(0, 100)]`.
    pub attrs: Vec<AttrSig>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariantSig {
    pub def: DefId,
    pub name: String,
    /// Whether it has no fields (`Red`, not `Rgb(u8, u8, u8)`).
    pub unit: bool,
}

/// An attribute such as `#[range(0, 100, step = 5)]`: its name and arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct AttrSig {
    pub name: String,
    pub args: Vec<AttrArg>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AttrArg {
    Str(String),
    Int(u64),
    Float(f64),
    Bool(bool),
    /// A bare name, `C` in `repr(C)`.
    Word(String),
    /// `step = 5`
    NameValue(String, Box<AttrArg>),
    /// A nested list, `align(4)` in `repr(align(4))`.
    List(AttrSig),
}

impl AttrSig {
    /// The `i`th argument as a number, if it is one.
    pub fn number(&self, i: usize) -> Option<f64> {
        self.args.get(i).and_then(AttrArg::number)
    }

    /// The value of a `name = value` argument.
    pub fn named(&self, name: &str) -> Option<&AttrArg> {
        self.args.iter().find_map(|arg| match arg {
            AttrArg::NameValue(n, value) if n == name => Some(&**value),
            _ => None,
        })
    }
}

impl AttrArg {
    pub fn number(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }
}

/// The signature of the top-level function `name` in the program's root
/// module, or `None` if there is no such function.
pub fn fn_signature(program: &Program, index: &ItemIndex, name: &str) -> Option<FnSig> {
    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    let Some(Res::Def(DefKind::Fn, def)) =
        resolutions.lookup(root, Namespace::Value, Symbol::intern(name))
    else {
        return None;
    };
    let crate::ItemRef::Fn { item, .. } = index.get(def)? else {
        return None;
    };
    let sigs = Sigs {
        resolutions,
        index,
        seen: Vec::new(),
    };
    let mut sigs = sigs;
    let params = item
        .decl
        .inputs
        .iter()
        .map(|param| ParamSig {
            name: match &param.pat.kind {
                PatKind::Ident(ident) => ident.name.to_string(),
                _ => "_".to_owned(),
            },
            ty: sigs.ty(&param.ty),
        })
        .collect();
    let ret = match &item.decl.output {
        FnRetTy::Default(_) => TypeSig::Unit,
        FnRetTy::Ty(ty) => sigs.ty(ty),
    };
    Some(FnSig { params, ret })
}

struct Sigs<'a> {
    resolutions: &'a Resolutions,
    index: &'a ItemIndex,
    /// The structs being expanded, to stop at recursive ones.
    seen: Vec<DefId>,
}

impl Sigs<'_> {
    fn ty(&mut self, ty: &Ty) -> TypeSig {
        match &ty.kind {
            TyKind::Path(path) => {
                let args = || {
                    path.segments
                        .last()
                        .and_then(|segment| segment.args.as_ref())
                        .map(|args| args.args.as_slice())
                        .unwrap_or_default()
                };
                match self.resolutions.res.get(&path.id) {
                    Some(Res::PrimTy(prim)) => prim_sig(*prim),
                    Some(&Res::Def(DefKind::Struct, def)) => self.strukt(def),
                    Some(&Res::Def(DefKind::Enum, def)) => self.enum_sig(def),
                    Some(&Res::Def(DefKind::NativeType(_), def)) => TypeSig::Native {
                        def,
                        name: self.resolutions.def_path(def),
                        args: args().iter().map(|ty| self.ty(ty)).collect(),
                    },
                    _ => TypeSig::Any,
                }
            }
            TyKind::Tuple(tys) if tys.is_empty() => TypeSig::Unit,
            TyKind::Tuple(tys) => TypeSig::Tuple(tys.iter().map(|ty| self.ty(ty)).collect()),
            TyKind::Paren(ty) => self.ty(ty),
            TyKind::List(ty) => TypeSig::List(Box::new(self.ty(ty))),
            TyKind::Ptr(_)
            | TyKind::Fn { .. }
            | TyKind::Record
            | TyKind::Infer
            | TyKind::ImplicitSelf
            | TyKind::Err => TypeSig::Any,
        }
    }

    fn strukt(&mut self, def: DefId) -> TypeSig {
        let name = self.resolutions.def_path(def);
        if self.seen.contains(&def) {
            return TypeSig::Recursive { def, name };
        }
        self.seen.push(def);
        let fields = self
            .index
            .fields(def)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(i, field)| self.field(i, field))
            .collect();
        self.seen.pop();
        TypeSig::Struct { def, name, fields }
    }

    fn field(&mut self, i: usize, field: &FieldDef) -> FieldSig {
        FieldSig {
            name: field
                .ident
                .map(|ident| ident.name.to_string())
                .unwrap_or_else(|| i.to_string()),
            ty: self.ty(&field.ty),
            attrs: field.attrs.iter().map(attr_sig).collect(),
        }
    }

    fn enum_sig(&self, def: DefId) -> TypeSig {
        let variants = self
            .resolutions
            .defs
            .iter()
            .filter(|(_, data)| data.kind == DefKind::Variant && data.parent == Some(def))
            .map(|(variant, data)| VariantSig {
                def: variant,
                name: data.name.to_string(),
                unit: self.index.fields(variant).is_none_or(<[_]>::is_empty),
            })
            .collect();
        TypeSig::Enum {
            def,
            name: self.resolutions.def_path(def),
            variants,
        }
    }
}

fn prim_sig(prim: PrimTy) -> TypeSig {
    match prim_rt_type(prim) {
        RtType::Bool => TypeSig::Bool,
        RtType::Str => TypeSig::Str,
        RtType::Bytes => TypeSig::Bytes,
        RtType::Map => TypeSig::Map,
        RtType::Int { name, min, max } => TypeSig::Int { name, min, max },
        RtType::Float { name } => TypeSig::Float { name },
        _ => TypeSig::Any,
    }
}

fn attr_sig(attr: &Attribute) -> AttrSig {
    meta_sig(&attr.meta)
}

fn meta_sig(meta: &MetaItem) -> AttrSig {
    let name = path_name(meta);
    let args = match &meta.kind {
        MetaItemKind::Word => Vec::new(),
        MetaItemKind::NameValue(lit) => vec![lit_arg(&lit.kind)],
        MetaItemKind::List(items) => items
            .iter()
            .map(|item| match item {
                MetaItemInner::Lit(lit) => lit_arg(&lit.kind),
                MetaItemInner::MetaItem(inner) => match &inner.kind {
                    MetaItemKind::Word => AttrArg::Word(path_name(inner)),
                    MetaItemKind::NameValue(lit) => {
                        AttrArg::NameValue(path_name(inner), Box::new(lit_arg(&lit.kind)))
                    }
                    MetaItemKind::List(_) => AttrArg::List(meta_sig(inner)),
                },
            })
            .collect(),
    };
    AttrSig { name, args }
}

fn path_name(meta: &MetaItem) -> String {
    meta.path
        .segments
        .iter()
        .map(|segment| segment.ident.name.as_str())
        .collect::<Vec<_>>()
        .join("::")
}

fn lit_arg(lit: &LitKind) -> AttrArg {
    match lit {
        LitKind::Str(s) => AttrArg::Str(s.to_string()),
        LitKind::Int(n) => AttrArg::Int(*n),
        LitKind::Float(f) => AttrArg::Float(f.as_str().parse().unwrap_or(f64::NAN)),
        LitKind::Bool(b) => AttrArg::Bool(*b),
        other => AttrArg::Word(format!("{other:?}")),
    }
}
