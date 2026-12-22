//! The static type of an expression or pattern.

use std::fmt;

use xur_resolve::{DefId, FloatKind, IntKind, NativeTypeId, PrimTy, Resolutions};

use crate::signatures::NativeSignatures;

/// An inference variable, local to one function body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TyVid(pub(crate) u32);

/// A static type. Xur is checked dynamically, so where nothing is known a
/// type is [`Ty::Unknown`], which every type is compatible with: inference
/// learns what it can and never needs a type to be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    /// Not known statically, as for an unwritten type or a dynamic value.
    Unknown,
    /// The type of an expression that never produces a value (`return`,
    /// `break`): compatible with every type.
    Never,
    Unit,
    /// A primitive builtin. `PrimTy::Map` is never used; maps are
    /// [`Ty::Map`], which knows its key and value types.
    Prim(PrimTy),
    Tuple(Vec<Ty>),
    /// `[T]`
    List(Box<Ty>),
    /// `map<K, V>`
    Map(Box<Ty>, Box<Ty>),
    /// `*T`
    Ptr(Box<Ty>),
    /// `a..b`, over elements of the given type.
    Range(Box<Ty>),
    /// `fn(A, B) -> C`
    Fn {
        params: Vec<Ty>,
        ret: Box<Ty>,
    },
    /// A struct or enum defined in Xur (the prelude's `Option` and `Result`
    /// included), with its type arguments.
    Adt {
        def: DefId,
        args: Vec<Ty>,
    },
    /// A type registered from Rust.
    Native(NativeTypeId),
    /// A type parameter of the function or `impl` being checked.
    Param(DefId),
    /// A module, as `std::io` or a `std::import` constant.
    Module,
    /// Any one of several types, `A | B`, as native functions take and
    /// return. Never empty or a single type.
    Union(Vec<Ty>),
    /// The elements of an untyped list, one built from items of different
    /// types: any value, like `Unknown`, except that the list passes for no
    /// `[T]` but `[_]`.
    Untyped,
    /// An inference variable. Never in a finished
    /// [`TypeckResults`](crate::TypeckResults).
    Var(TyVid),
}

impl Ty {
    pub const BOOL: Ty = Ty::Prim(PrimTy::Bool);
    pub const STR: Ty = Ty::Prim(PrimTy::Str);
    pub const BYTES: Ty = Ty::Prim(PrimTy::Bytes);
    pub const I64: Ty = Ty::Prim(PrimTy::Int(IntKind::I64));
    pub const U8: Ty = Ty::Prim(PrimTy::Int(IntKind::U8));
    pub const F64: Ty = Ty::Prim(PrimTy::Float(FloatKind::F64));
    pub const RECORD: Ty = Ty::Prim(PrimTy::Record);

    pub fn list(elem: Ty) -> Ty {
        Ty::List(Box::new(elem))
    }

    pub fn map(key: Ty, value: Ty) -> Ty {
        Ty::Map(Box::new(key), Box::new(value))
    }

    pub fn ptr(target: Ty) -> Ty {
        Ty::Ptr(Box::new(target))
    }

    /// Any one of `options`: the option itself if there is one.
    pub fn union(mut options: Vec<Ty>) -> Ty {
        match options.len() {
            0 => Ty::Unknown,
            1 => options.remove(0),
            _ => Ty::Union(options),
        }
    }

    pub fn func(params: Vec<Ty>, ret: Ty) -> Ty {
        Ty::Fn {
            params,
            ret: Box::new(ret),
        }
    }

    /// Whether nothing at all is known: worth no hint.
    pub fn is_unknown(&self) -> bool {
        matches!(self, Ty::Unknown)
    }

    /// Whether `Unknown` occurs anywhere in the type.
    pub fn has_unknown(&self) -> bool {
        let mut found = false;
        self.walk(&mut |ty| found |= matches!(ty, Ty::Unknown));
        found
    }

    /// Visits this type and every type inside it.
    pub fn walk(&self, f: &mut impl FnMut(&Ty)) {
        f(self);
        match self {
            Ty::Tuple(tys) | Ty::Adt { args: tys, .. } | Ty::Union(tys) => {
                tys.iter().for_each(|t| t.walk(f))
            }
            Ty::List(t) | Ty::Ptr(t) | Ty::Range(t) => t.walk(f),
            Ty::Map(k, v) => {
                k.walk(f);
                v.walk(f);
            }
            Ty::Fn { params, ret } => {
                params.iter().for_each(|t| t.walk(f));
                ret.walk(f);
            }
            Ty::Unknown
            | Ty::Never
            | Ty::Unit
            | Ty::Prim(_)
            | Ty::Native(_)
            | Ty::Param(_)
            | Ty::Module
            | Ty::Untyped
            | Ty::Var(_) => {}
        }
    }

    /// Rebuilds the type bottom-up, replacing each part with `f` of it.
    pub fn map_parts(&self, f: &mut impl FnMut(&Ty) -> Option<Ty>) -> Ty {
        if let Some(ty) = f(self) {
            return ty;
        }
        match self {
            Ty::Tuple(tys) => Ty::Tuple(tys.iter().map(|t| t.map_parts(f)).collect()),
            Ty::Union(tys) => Ty::Union(tys.iter().map(|t| t.map_parts(f)).collect()),
            Ty::Adt { def, args } => Ty::Adt {
                def: *def,
                args: args.iter().map(|t| t.map_parts(f)).collect(),
            },
            Ty::List(t) => Ty::List(Box::new(t.map_parts(f))),
            Ty::Ptr(t) => Ty::Ptr(Box::new(t.map_parts(f))),
            Ty::Range(t) => Ty::Range(Box::new(t.map_parts(f))),
            Ty::Map(k, v) => Ty::Map(Box::new(k.map_parts(f)), Box::new(v.map_parts(f))),
            Ty::Fn { params, ret } => Ty::Fn {
                params: params.iter().map(|t| t.map_parts(f)).collect(),
                ret: Box::new(ret.map_parts(f)),
            },
            Ty::Unknown
            | Ty::Never
            | Ty::Unit
            | Ty::Prim(_)
            | Ty::Native(_)
            | Ty::Param(_)
            | Ty::Module
            | Ty::Untyped
            | Ty::Var(_) => self.clone(),
        }
    }

    /// Replaces type parameters by `subst`; parameters it doesn't name stay.
    pub fn subst(&self, subst: &[(DefId, Ty)]) -> Ty {
        if subst.is_empty() {
            return self.clone();
        }
        self.map_parts(&mut |ty| match ty {
            Ty::Param(def) => subst.iter().find(|(p, _)| p == def).map(|(_, t)| t.clone()),
            _ => None,
        })
    }

    /// Shows the type as it is written in Xur, e.g. `Option<str>`, `[i64]`.
    pub fn display<'a>(&'a self, cx: &'a DisplayCx<'a>) -> TyDisplay<'a> {
        TyDisplay { ty: self, cx }
    }
}

/// What naming a type needs: definitions and native types by name.
#[derive(Clone, Copy)]
pub struct DisplayCx<'a> {
    pub resolutions: &'a Resolutions,
    pub natives: &'a dyn NativeSignatures,
}

pub struct TyDisplay<'a> {
    ty: &'a Ty,
    cx: &'a DisplayCx<'a>,
}

impl fmt::Display for TyDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cx = self.cx;
        let list = |f: &mut fmt::Formatter<'_>, tys: &[Ty]| -> fmt::Result {
            for (i, ty) in tys.iter().enumerate() {
                if i > 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{}", ty.display(cx))?;
            }
            Ok(())
        };
        match self.ty {
            Ty::Unknown | Ty::Untyped | Ty::Var(_) => f.write_str("_"),
            Ty::Never => f.write_str("!"),
            Ty::Unit => f.write_str("()"),
            Ty::Prim(p) => f.write_str(p.name()),
            Ty::Tuple(tys) => {
                f.write_str("(")?;
                list(f, tys)?;
                if tys.len() == 1 {
                    f.write_str(",")?;
                }
                f.write_str(")")
            }
            Ty::List(t) => write!(f, "[{}]", t.display(cx)),
            Ty::Map(k, v) if k.is_unknown() && v.is_unknown() => f.write_str("map"),
            Ty::Map(k, v) => write!(f, "map<{}, {}>", k.display(cx), v.display(cx)),
            Ty::Ptr(t) => write!(f, "*{}", t.display(cx)),
            Ty::Range(t) => write!(f, "range<{}>", t.display(cx)),
            Ty::Fn { params, ret } => {
                f.write_str("fn(")?;
                list(f, params)?;
                f.write_str(")")?;
                if **ret != Ty::Unit {
                    write!(f, " -> {}", ret.display(cx))?;
                }
                Ok(())
            }
            Ty::Adt { def, args } => {
                f.write_str(cx.resolutions.definitions().get(*def).name.as_str())?;
                if !args.is_empty() {
                    f.write_str("<")?;
                    list(f, args)?;
                    f.write_str(">")?;
                }
                Ok(())
            }
            Ty::Native(id) => f.write_str(&cx.natives.type_name(*id)),
            Ty::Param(def) => f.write_str(cx.resolutions.definitions().get(*def).name.as_str()),
            Ty::Module => f.write_str("module"),
            Ty::Union(tys) => {
                for (i, ty) in tys.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(f, "{}", ty.display(cx))?;
                }
                Ok(())
            }
        }
    }
}
