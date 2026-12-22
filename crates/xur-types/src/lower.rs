//! Written types to [`Ty`].

use xur_ast::TyKind;
use xur_resolve::{DefKind, PrimTy, Res};

use crate::env::Env;
use crate::ty::Ty;

impl Env<'_> {
    /// The type `ty` names. `self_ty` is what `Self` and an unwritten
    /// `self` type mean, inside an `impl`. Generic arguments left out take
    /// their default, else `Unknown`; so does `_`.
    pub fn lower_ty(&self, ty: &xur_ast::Ty, self_ty: Option<&Ty>) -> Ty {
        match &ty.kind {
            TyKind::Path(path) => {
                let args: Vec<Ty> = path
                    .segments
                    .last()
                    .and_then(|seg| seg.args.as_ref())
                    .map(|args| {
                        args.args
                            .iter()
                            .map(|a| self.lower_ty(a, self_ty))
                            .collect()
                    })
                    .unwrap_or_default();
                let is_self = path.as_ident().is_some_and(|i| i.name.as_str() == "Self");
                if is_self && let Some(self_ty) = self_ty {
                    return self_ty.clone();
                }
                match self.resolutions.resolution_of(path.id) {
                    Some(Res::PrimTy(prim)) => self.lower_prim(prim, args),
                    Some(Res::Def(DefKind::Struct | DefKind::Enum, def)) => {
                        self.adt_with_args(def, args, self_ty)
                    }
                    Some(Res::Def(DefKind::NativeType(id), _)) => Ty::Native(id),
                    Some(Res::Def(DefKind::TyParam, def)) => Ty::Param(def),
                    // Not a type that is known statically: an associated
                    // type of a parameter, a path that failed to resolve
                    // (already reported), or one never resolved.
                    Some(
                        Res::Def(
                            DefKind::Mod
                            | DefKind::Fn
                            | DefKind::Const
                            | DefKind::Variant
                            | DefKind::NativeFn(_)
                            | DefKind::NativeVariant(_),
                            _,
                        )
                        | Res::Local(_)
                        | Res::TyParamAssoc(..)
                        | Res::Err,
                    )
                    | None => Ty::Unknown,
                }
            }
            TyKind::Tuple(tys) if tys.is_empty() => Ty::Unit,
            TyKind::Tuple(tys) => {
                Ty::Tuple(tys.iter().map(|t| self.lower_ty(t, self_ty)).collect())
            }
            TyKind::Paren(inner) => self.lower_ty(inner, self_ty),
            TyKind::List(elem) => Ty::list(self.lower_ty(elem, self_ty)),
            TyKind::Record => Ty::RECORD,
            TyKind::Ptr(target) => Ty::ptr(self.lower_ty(target, self_ty)),
            TyKind::Fn { params, ret } => Ty::func(
                params.iter().map(|t| self.lower_ty(t, self_ty)).collect(),
                ret.as_ref().map_or(Ty::Unit, |t| self.lower_ty(t, self_ty)),
            ),
            TyKind::Infer | TyKind::Err => Ty::Unknown,
        }
    }

    fn lower_prim(&self, prim: PrimTy, args: Vec<Ty>) -> Ty {
        match prim {
            PrimTy::Map => {
                let mut args = args.into_iter();
                Ty::map(
                    args.next().unwrap_or(Ty::Unknown),
                    args.next().unwrap_or(Ty::Unknown),
                )
            }
            other => Ty::Prim(other),
        }
    }

    /// `def<args>`, with defaults for the arguments left out.
    pub fn adt_with_args(
        &self,
        def: xur_resolve::DefId,
        args: Vec<Ty>,
        self_ty: Option<&Ty>,
    ) -> Ty {
        let params = self.params_of(def);
        let mut full: Vec<Ty> = Vec::with_capacity(params.len());
        let mut args = args.into_iter();
        for param in params {
            let ty = match args.next() {
                Some(ty) => ty,
                None => match param.default {
                    Some(default) => {
                        // A default may mention earlier parameters.
                        let earlier: Vec<_> = params
                            .iter()
                            .map(|p| p.def)
                            .zip(full.iter().cloned())
                            .collect();
                        self.lower_ty(default, self_ty).subst(&earlier)
                    }
                    None => Ty::Unknown,
                },
            };
            full.push(ty);
        }
        Ty::Adt { def, args: full }
    }

    /// The type parameters of the struct or enum `adt`, paired with `args`.
    pub fn adt_subst(&self, adt: xur_resolve::DefId, args: &[Ty]) -> Vec<(xur_resolve::DefId, Ty)> {
        self.params_of(adt)
            .iter()
            .map(|p| p.def)
            .zip(args.iter().cloned())
            .collect()
    }
}
