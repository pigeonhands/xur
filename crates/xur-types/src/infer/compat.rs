//! Requirements: where the program writes a type, the value there must be
//! one, as the runtime checks it.
//!
//! Inference only ever *hints* (it unifies to learn types and never
//! complains); a requirement is what reports a mismatch. Requirements sit
//! where the runtime checks a written type (arguments, returned values,
//! struct fields, annotated variables) and allow what the runtime converts
//! there: an integer to any integer type, a repr enum to and from its
//! integer, a record to and from a struct. Native functions convert more
//! of their arguments (an integer to a pointer, a list of integers to
//! bytes).
//!
//! A written type's parameters are erased to `_` first: the runtime
//! doesn't check them, so `fn same<T>(a: T, b: T)` takes any two values.

use xur_resolve::{DefId, DefKind, PrimTy};
use xur_span::Span;

use super::{FnCtxt, VarKind};
use crate::env::ReprEnum;
use crate::results::{TypeError, TypeErrorKind};
use crate::ty::Ty;

/// Who checks a requirement, which decides what converts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Conv {
    /// Xur's own checks of written types.
    Xur,
    /// A native function converting its arguments.
    Native,
}

/// `ty` with its type parameters erased to `_`, as the runtime checks it.
pub(crate) fn erase_params(ty: &Ty) -> Ty {
    ty.map_parts(&mut |t| matches!(t, Ty::Param(_)).then_some(Ty::Unknown))
}

impl FnCtxt<'_, '_> {
    /// Requires a value of type `found` where the program wrote `expected`,
    /// recording a mismatch at `span` if it can't be one.
    pub fn require(&mut self, span: Span, expected: &Ty, found: &Ty, conv: Conv) {
        if !self.compatible(expected, found, conv) {
            let untyped = matches!(
                (self.table.shallow(expected), self.table.shallow(found)),
                (Ty::List(_), Ty::List(elem)) if *elem == Ty::Untyped
            );
            let kind = if untyped {
                TypeErrorKind::UntypedList {
                    expected: expected.clone(),
                }
            } else {
                TypeErrorKind::Mismatch {
                    expected: expected.clone(),
                    found: found.clone(),
                }
            };
            self.error(span, kind);
        }
    }

    pub fn error(&mut self, span: Span, kind: TypeErrorKind) {
        self.results.errors.push(TypeError { span, kind });
    }

    /// Whether a value of type `found` can be used where `expected` is
    /// written, learning what it can about variables on the way.
    pub(crate) fn compatible(&mut self, expected: &Ty, found: &Ty, conv: Conv) -> bool {
        let e = self.table.shallow(expected);
        let f = self.table.shallow(found);
        let any = |t: &Ty| matches!(t, Ty::Unknown | Ty::Never | Ty::Untyped);
        if any(&e) || any(&f) {
            return true;
        }
        if (matches!(e, Ty::Var(_)) || matches!(f, Ty::Var(_))) && self.table.unify(&e, &f) {
            return true;
        }
        // A union takes any of its options; a value of a union type may be
        // any of them, which is enough without knowing more.
        if let Ty::Union(options) = &e {
            return options.iter().any(|o| self.compatible(o, &f, conv));
        }
        if let Ty::Union(options) = &f {
            return options.iter().any(|o| self.compatible(&e, o, conv));
        }
        let (e_int, f_int) = (self.int_like(&e), self.int_like(&f));
        if e_int && f_int
            || e_int && self.repr_enum(&f, conv)
            || f_int && self.repr_enum(&e, conv)
            || self.record_struct(&e, &f)
        {
            return true;
        }
        if conv == Conv::Native {
            match (&e, &f) {
                (Ty::Ptr(_), _) if f_int => return true,
                (Ty::Prim(PrimTy::Bytes), Ty::List(elem)) => {
                    let elem = self.table.shallow(elem);
                    if self.int_like(&elem) || matches!(elem, Ty::Unknown | Ty::Var(_)) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        match (&e, &f) {
            (Ty::Unit, Ty::Unit) | (Ty::Module, Ty::Module) => true,
            // Any float fits any float width: it is rounded to it.
            (Ty::Prim(PrimTy::Float(_)), Ty::Prim(PrimTy::Float(_))) => true,
            (Ty::Prim(p), Ty::Prim(q)) => p == q,
            (Ty::Native(p), Ty::Native(q)) => p == q,
            (Ty::Param(p), Ty::Param(q)) => p == q,
            // Xur takes a list only of the very element type it's written
            // with; a native function converts each item.
            (Ty::List(x), Ty::List(y)) if conv == Conv::Xur => self.same_elem(x, y),
            (Ty::List(x), Ty::List(y))
            | (Ty::Ptr(x), Ty::Ptr(y))
            | (Ty::Range(x), Ty::Range(y)) => self.compatible(x, y, conv),
            (Ty::Map(k1, v1), Ty::Map(k2, v2)) => {
                self.compatible(k1, k2, conv) && self.compatible(v1, v2, conv)
            }
            (Ty::Tuple(xs), Ty::Tuple(ys)) => {
                xs.len() == ys.len() && self.all_compatible(xs, ys, conv)
            }
            (Ty::Adt { def: d1, args: a1 }, Ty::Adt { def: d2, args: a2 }) => {
                d1 == d2 && self.all_compatible(a1, a2, conv)
            }
            (
                Ty::Fn {
                    params: p1,
                    ret: r1,
                },
                Ty::Fn {
                    params: p2,
                    ret: r2,
                },
            ) => {
                // A callback whose result is ignored may return anything.
                let ret =
                    matches!(self.table.shallow(r1), Ty::Unit) || self.compatible(r1, r2, conv);
                p1.len() == p2.len() && self.all_compatible(p2, p1, conv) && ret
            }
            // Types of two different kinds. The kinds are named so that a new
            // one is given its own case above.
            (
                Ty::Unknown
                | Ty::Never
                | Ty::Unit
                | Ty::Prim(_)
                | Ty::Tuple(_)
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Ptr(_)
                | Ty::Range(_)
                | Ty::Fn { .. }
                | Ty::Adt { .. }
                | Ty::Native(_)
                | Ty::Param(_)
                | Ty::Module
                | Ty::Union(_)
                | Ty::Untyped
                | Ty::Var(_),
                _,
            ) => false,
        }
    }

    /// Whether a list of `found`s passes where a list of `expected`s is
    /// written: the same type, as the runtime compares a list's element
    /// type, but for parts not known here. An integer literal's type still
    /// learns its width, as a list of integer literals does at runtime.
    /// Structs and enums match by definition, functions and maps all match,
    /// and floats of any width, as the runtime checks those.
    fn same_elem(&mut self, expected: &Ty, found: &Ty) -> bool {
        let e = self.table.shallow(expected);
        let f = self.table.shallow(found);
        if matches!(e, Ty::Unknown | Ty::Never) || matches!(f, Ty::Unknown | Ty::Never) {
            return true;
        }
        // (A written `_` is a variable here, which takes an untyped list.)
        if matches!(e, Ty::Var(_)) || matches!(f, Ty::Var(_)) {
            return self.table.unify(&e, &f);
        }
        // An untyped list is written `[_]`, and takes any list; it passes for
        // no other.
        if e == Ty::Untyped {
            return true;
        }
        if f == Ty::Untyped {
            return false;
        }
        if let Ty::Union(options) = &e {
            return options.iter().any(|o| self.same_elem(o, &f));
        }
        if let Ty::Union(options) = &f {
            return options.iter().any(|o| self.same_elem(&e, o));
        }
        match (&e, &f) {
            (Ty::Prim(p), Ty::Prim(q)) => p == q,
            (Ty::Unit, Ty::Unit) | (Ty::Module, Ty::Module) => true,
            (Ty::Native(p), Ty::Native(q)) => p == q,
            (Ty::Param(p), Ty::Param(q)) => p == q,
            (Ty::List(x), Ty::List(y)) => self.same_elem(x, y),
            (Ty::Tuple(xs), Ty::Tuple(ys)) => {
                xs.len() == ys.len() && {
                    let mut ok = true;
                    for (x, y) in xs.iter().zip(ys) {
                        ok &= self.same_elem(x, y);
                    }
                    ok
                }
            }
            (Ty::Adt { def: d1, .. }, Ty::Adt { def: d2, .. }) => d1 == d2,
            (Ty::Map(..), Ty::Map(..))
            | (Ty::Fn { .. }, Ty::Fn { .. })
            | (Ty::Ptr(_), Ty::Ptr(_))
            | (Ty::Range(_), Ty::Range(_)) => true,
            // Types of two different kinds. The kinds are named so that a new
            // one is given its own case above.
            (
                Ty::Unknown
                | Ty::Never
                | Ty::Unit
                | Ty::Prim(_)
                | Ty::Tuple(_)
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Ptr(_)
                | Ty::Range(_)
                | Ty::Fn { .. }
                | Ty::Adt { .. }
                | Ty::Native(_)
                | Ty::Param(_)
                | Ty::Module
                | Ty::Union(_)
                | Ty::Untyped
                | Ty::Var(_),
                _,
            ) => false,
        }
    }

    fn all_compatible(&mut self, xs: &[Ty], ys: &[Ty], conv: Conv) -> bool {
        let mut ok = true;
        for (x, y) in xs.iter().zip(ys) {
            ok &= self.compatible(x, y, conv);
        }
        ok
    }

    /// An integer type, or an integer literal's type not yet decided.
    fn int_like(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Prim(PrimTy::Int(_))) || self.table.var_kind(ty) == Some(VarKind::Int)
    }

    /// Whether values of type `ty` pass for integers when `conv` converts
    /// them: a native repr enum's always are integers, but a Xur repr enum's
    /// are its variants, which only a native function reads as their
    /// discriminants (the runtime's own checks keep them apart).
    fn repr_enum(&self, ty: &Ty, conv: Conv) -> bool {
        let repr = match ty {
            Ty::Adt { def, .. } if conv == Conv::Native => ReprEnum::Xur(*def),
            Ty::Native(id) => ReprEnum::Native(*id),
            _ => return false,
        };
        self.env.repr_enums.contains(&repr)
    }

    /// A record where a struct is written, or a struct where a record is:
    /// the runtime moves the fields across by name.
    fn record_struct(&self, e: &Ty, f: &Ty) -> bool {
        let is_struct =
            |ty: &Ty| matches!(ty, Ty::Adt { def, .. } if self.is_kind(*def, DefKind::Struct));
        let is_record = |ty: &Ty| matches!(ty, Ty::Prim(PrimTy::Record));
        is_record(e) && is_struct(f) || is_struct(e) && is_record(f)
    }

    fn is_kind(&self, def: DefId, kind: DefKind) -> bool {
        self.env.resolutions.definitions().get(def).kind == kind
    }
}
