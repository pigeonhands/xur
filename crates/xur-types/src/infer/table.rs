//! Inference variables and unification.

use crate::ty::{Ty, TyVid};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VarKind {
    /// Any type.
    General,
    /// An integer literal's type: some int width, `i64` if nothing says.
    Int,
    /// A float literal's type: `f32` or `f64`, `f64` if nothing says.
    Float,
}

#[derive(Debug, Clone)]
enum Slot {
    Unbound(VarKind),
    Bound(Ty),
}

/// The variables of one body.
#[derive(Debug, Default)]
pub(crate) struct Table {
    slots: Vec<Slot>,
}

impl Table {
    pub fn fresh_kind(&mut self, kind: VarKind) -> Ty {
        let vid = TyVid(u32::try_from(self.slots.len()).expect("too many type variables"));
        self.slots.push(Slot::Unbound(kind));
        Ty::Var(vid)
    }

    pub fn fresh(&mut self) -> Ty {
        self.fresh_kind(VarKind::General)
    }

    /// The type a variable is bound to, followed until it isn't one; other
    /// types as they are.
    pub fn shallow(&self, ty: &Ty) -> Ty {
        let mut ty = ty.clone();
        while let Ty::Var(vid) = ty {
            match &self.slots[vid.0 as usize] {
                Slot::Bound(bound) => ty = bound.clone(),
                Slot::Unbound(_) => break,
            }
        }
        ty
    }

    /// The kind of an unbound variable.
    pub fn var_kind(&self, ty: &Ty) -> Option<VarKind> {
        match self.shallow(ty) {
            Ty::Var(vid) => match self.slots[vid.0 as usize] {
                Slot::Unbound(kind) => Some(kind),
                Slot::Bound(_) => None,
            },
            _ => None,
        }
    }

    /// Replaces every `Unknown` with a fresh variable, so a partly written
    /// type (`Option<_>`) can still learn its missing parts.
    pub fn freshen(&mut self, ty: &Ty) -> Ty {
        ty.map_parts(&mut |t| matches!(t, Ty::Unknown).then(|| self.fresh()))
    }

    /// Makes `a` and `b` the same type where they can be; whether they
    /// could. `Unknown` and `Never` agree with everything.
    pub fn unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let a = self.shallow(a);
        let b = self.shallow(b);
        match (&a, &b) {
            (Ty::Unknown | Ty::Never | Ty::Untyped, _)
            | (_, Ty::Unknown | Ty::Never | Ty::Untyped) => true,
            (Ty::Var(x), Ty::Var(y)) if x == y => true,
            (Ty::Var(x), Ty::Var(y)) => {
                let kx = self.kind_of(*x);
                let ky = self.kind_of(*y);
                match (kx, ky) {
                    (VarKind::General, _) => self.bind(*x, b.clone()),
                    (_, VarKind::General) => self.bind(*y, a.clone()),
                    (kx, ky) if kx == ky => self.bind(*x, b.clone()),
                    _ => false,
                }
            }
            (Ty::Var(x), other) | (other, Ty::Var(x)) => {
                let fits = match self.kind_of(*x) {
                    VarKind::General => !self.occurs(*x, other),
                    VarKind::Int => matches!(other, Ty::Prim(xur_resolve::PrimTy::Int(_))),
                    VarKind::Float => matches!(other, Ty::Prim(xur_resolve::PrimTy::Float(_))),
                };
                fits && self.bind(*x, other.clone())
            }
            (Ty::Unit, Ty::Unit) | (Ty::Module, Ty::Module) => true,
            // A union says too little to learn from; requirements check it.
            (Ty::Union(_), _) | (_, Ty::Union(_)) => true,
            (Ty::Prim(p), Ty::Prim(q)) => p == q,
            (Ty::Native(p), Ty::Native(q)) => p == q,
            (Ty::Param(p), Ty::Param(q)) => p == q,
            (Ty::List(x), Ty::List(y))
            | (Ty::Ptr(x), Ty::Ptr(y))
            | (Ty::Range(x), Ty::Range(y)) => self.unify(x, y),
            (Ty::Map(k1, v1), Ty::Map(k2, v2)) => {
                let k = self.unify(k1, k2);
                self.unify(v1, v2) && k
            }
            (Ty::Tuple(xs), Ty::Tuple(ys)) => self.unify_all(xs, ys) && xs.len() == ys.len(),
            (Ty::Adt { def: d1, args: a1 }, Ty::Adt { def: d2, args: a2 }) => {
                d1 == d2 && self.unify_all(a1, a2)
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
                let params = self.unify_all(p1, p2) && p1.len() == p2.len();
                self.unify(r1, r2) && params
            }
            // Types of two different kinds. The kinds are named so that a new
            // one is given its own case above.
            (
                Ty::Unit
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
                | Ty::Module,
                _,
            ) => false,
        }
    }

    /// Unifies pairwise, carrying on past a failure to learn what it can.
    fn unify_all(&mut self, xs: &[Ty], ys: &[Ty]) -> bool {
        let mut ok = true;
        for (x, y) in xs.iter().zip(ys) {
            ok &= self.unify(x, y);
        }
        ok
    }

    fn kind_of(&self, vid: TyVid) -> VarKind {
        match self.slots[vid.0 as usize] {
            Slot::Unbound(kind) => kind,
            Slot::Bound(_) => VarKind::General,
        }
    }

    fn bind(&mut self, vid: TyVid, ty: Ty) -> bool {
        self.slots[vid.0 as usize] = Slot::Bound(ty);
        true
    }

    fn occurs(&self, vid: TyVid, ty: &Ty) -> bool {
        let mut found = false;
        ty.walk(&mut |t| {
            if !found && let Ty::Var(_) = t {
                found = match self.shallow(t) {
                    Ty::Var(w) => w == vid,
                    bound => self.occurs(vid, &bound),
                };
            }
        });
        found
    }

    /// The type with every variable replaced by what it is bound to.
    /// Unbound ones become `Unknown`, or their literal's default.
    pub fn resolve(&self, ty: &Ty) -> Ty {
        ty.map_parts(&mut |t| match t {
            Ty::Var(_) => Some(match self.shallow(t) {
                Ty::Var(vid) => match self.kind_of(vid) {
                    VarKind::General => Ty::Unknown,
                    VarKind::Int => Ty::I64,
                    VarKind::Float => Ty::F64,
                },
                bound => self.resolve(&bound),
            }),
            _ => None,
        })
    }
}
