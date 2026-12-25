//! Naming written types at runtime, and the runtime checks for them.

use xur_ast::{Ty, TyKind};
use xur_resolve::{DefId, DefKind, PrimTy, Res, Resolutions};

use crate::ir::RtType;

/// The runtime check for a written type, or `None` when nothing about it can
/// be checked (an inferred or generic type).
pub fn rt_type(resolutions: &Resolutions, ty: &Ty) -> Option<RtType> {
    match rt_type_or_any(resolutions, ty) {
        RtType::Any => None,
        ty => Some(ty),
    }
}

fn rt_type_or_any(resolutions: &Resolutions, ty: &Ty) -> RtType {
    match &ty.kind {
        TyKind::Path(path) => match resolutions.resolution_of(path.id) {
            Some(Res::PrimTy(prim)) => prim_rt_type(prim),
            Some(Res::Def(DefKind::Struct | DefKind::Enum, def)) => RtType::Adt {
                def,
                name: resolutions.def_path(def),
                args: type_args(resolutions, path),
            },
            Some(Res::Def(DefKind::NativeType(id), def)) => RtType::Native {
                id,
                name: resolutions.def_path(def),
            },
            _ => RtType::Any,
        },
        TyKind::Tuple(tys) if tys.is_empty() => RtType::Unit,
        TyKind::Tuple(tys) => RtType::Tuple(
            tys.iter()
                .map(|ty| rt_type_or_any(resolutions, ty))
                .collect(),
        ),
        TyKind::Paren(ty) => rt_type_or_any(resolutions, ty),
        TyKind::Ptr(pointee) => RtType::Ptr(Box::new(rt_type_or_any(resolutions, pointee))),
        TyKind::List(elem) => RtType::List(Box::new(rt_type_or_any(resolutions, elem))),
        TyKind::Fn { params, ret } => RtType::Fn {
            params: params
                .iter()
                .map(|ty| rt_type_or_any(resolutions, ty))
                .collect(),
            ret: Box::new(match ret {
                Some(ty) => rt_type_or_any(resolutions, ty),
                None => RtType::Unit,
            }),
        },
        TyKind::Record => RtType::Prim(PrimTy::Record),
        TyKind::Infer | TyKind::Err => RtType::Any,
    }
}

/// The checks for the type arguments written on `path` (`Option<Game>`),
/// empty when there are none or none of them can be checked.
fn type_args(resolutions: &Resolutions, path: &xur_ast::Path) -> Vec<RtType> {
    let args: Vec<RtType> = path
        .segments
        .last()
        .and_then(|segment| segment.args.as_ref())
        .map(|args| {
            args.args
                .iter()
                .map(|ty| rt_type_or_any(resolutions, ty))
                .collect()
        })
        .unwrap_or_default();
    if args.iter().all(|ty| *ty == RtType::Any) {
        Vec::new()
    } else {
        args
    }
}

/// Which of `generics`' type parameters `field_ty` names, if it is a bare
/// type parameter (`T`): the field a type argument checks.
pub fn field_type_param(
    resolutions: &Resolutions,
    generics: &xur_ast::Generics,
    field_ty: &Ty,
) -> Option<usize> {
    let TyKind::Path(path) = &field_ty.kind else {
        return None;
    };
    let Some(Res::Def(DefKind::TyParam, param)) = resolutions.resolution_of(path.id) else {
        return None;
    };
    generics
        .params
        .iter()
        .position(|declared| resolutions.def_of_node(declared.id) == Some(param))
}

pub(crate) fn prim_rt_type(prim: PrimTy) -> RtType {
    RtType::Prim(prim)
}

/// How a written type is named at runtime, e.g. by `type_name`: `u32`,
/// `Point`, `[u8]`, or `_` for a type left to be inferred.
pub fn type_name(resolutions: &Resolutions, ty: &Ty) -> String {
    match &ty.kind {
        TyKind::Path(path) => match resolutions.resolution_of(path.id) {
            Some(Res::Def(_, def)) => resolutions.definitions().get(def).name.to_string(),
            Some(Res::PrimTy(prim)) => prim.name().to_owned(),
            _ => "_".to_owned(),
        },
        TyKind::Tuple(tys) => {
            let names: Vec<_> = tys.iter().map(|ty| type_name(resolutions, ty)).collect();
            format!("({})", names.join(", "))
        }
        TyKind::Paren(ty) => type_name(resolutions, ty),
        TyKind::Ptr(ty) => format!("*{}", type_name(resolutions, ty)),
        TyKind::List(ty) => format!("[{}]", type_name(resolutions, ty)),
        TyKind::Fn { params, ret } => {
            let params: Vec<_> = params.iter().map(|ty| type_name(resolutions, ty)).collect();
            let ret = match ret {
                Some(ty) => type_name(resolutions, ty),
                None => "()".to_owned(),
            };
            format!("fn({}) -> {}", params.join(", "), ret)
        }
        TyKind::Record => "@".to_owned(),
        TyKind::Infer | TyKind::Err => "_".to_owned(),
    }
}

/// The struct, enum or native type a written type names, if any.
pub fn type_def(resolutions: &Resolutions, ty: &Ty) -> Option<DefId> {
    match &ty.kind {
        TyKind::Path(path) => match resolutions.resolution_of(path.id)? {
            Res::Def(DefKind::Struct | DefKind::Enum | DefKind::NativeType(_), def) => Some(def),
            _ => None,
        },
        TyKind::Paren(ty) => type_def(resolutions, ty),
        _ => None,
    }
}
