//! What can follow a `.` on a value of some type: its fields and methods.

use xur_resolve::{DefKind, ItemIndex, Program};
use xur_span::Symbol;

use crate::env::Env;
use crate::infer::{FnCtxt, builtin_of};
use crate::results::TypeckResults;
use crate::signatures::{BuiltinReceiver, NativeParameters, NativeSignatures};
use crate::ty::Ty;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemberKind {
    Field,
    Method,
}

impl std::fmt::Display for MemberKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Field => "field",
            Self::Method => "method",
        })
    }
}

/// A field or method of a type, with its type for that receiver: a field's
/// type, or a method's `fn(params) -> ret` without the receiver.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub name: String,
    pub kind: MemberKind,
    pub ty: Ty,
    /// A method's parameter names, where known.
    pub param_names: Vec<String>,
}

/// The fields and methods of values of type `receiver`, by name.
///
/// `results` are those of checking `program`: the types of methods without
/// a written return type are read from them, so asking is cheap enough to
/// do on every completion request and checks no function body.
pub fn members(
    results: &TypeckResults,
    program: &Program,
    items: &ItemIndex,
    natives: &dyn NativeSignatures,
    receiver: &Ty,
) -> Vec<Member> {
    let mut env = Env::new(program, items, natives);
    env.checked = Some(results);
    let mut fcx = FnCtxt::new(&env);
    let mut members = Vec::new();

    for name in field_names(&env, receiver) {
        let ty = fcx.field_ty(receiver, &name);
        members.push(Member {
            name,
            kind: MemberKind::Field,
            ty: fcx.table.resolve(&ty),
            param_names: Vec::new(),
        });
    }

    for name in method_names(&env, receiver) {
        let Some(method) = fcx.lookup_method(receiver, Symbol::intern(&name), &[]) else {
            continue;
        };
        let params = method.params.unwrap_or_default();
        let ty = Ty::func(params, method.ret);
        members.push(Member {
            name,
            kind: MemberKind::Method,
            ty: fcx.table.resolve(&ty),
            param_names: method.param_names,
        });
    }
    members.sort_by(|a, b| a.name.cmp(&b.name));
    members.dedup_by(|a, b| a.name == b.name);
    members
}

/// The names of the fields of `receiver`.
pub(crate) fn field_names(env: &Env<'_>, receiver: &Ty) -> Vec<String> {
    match receiver {
        Ty::Adt { def, .. }
            if matches!(
                env.resolutions.definitions().get(*def).kind,
                DefKind::Struct
            ) =>
        {
            env.items
                .named_fields(*def)
                .unwrap_or(&[])
                .iter()
                .filter_map(|f| f.ident.map(|i| i.name.to_string()))
                .collect()
        }
        Ty::Tuple(elems) => (0..elems.len()).map(|i| i.to_string()).collect(),
        Ty::Native(id) => env.natives.type_fields(*id).unwrap_or_default(),
        // An enum's value has no fields until it is matched on.
        Ty::Adt { .. }
        | Ty::Unknown
        | Ty::Never
        | Ty::Unit
        | Ty::Prim(_)
        | Ty::List(_)
        | Ty::Map(..)
        | Ty::Ptr(_)
        | Ty::Range(_)
        | Ty::Fn { .. }
        | Ty::Param(_)
        | Ty::Module
        | Ty::Union(_)
        | Ty::Untyped
        | Ty::Var(_) => Vec::new(),
    }
}

/// The names of the methods `receiver` can be called with: its own and
/// those every value of its kind has. Functions that take no receiver
/// (constructors) are left out.
pub(crate) fn method_names(env: &Env<'_>, receiver: &Ty) -> Vec<String> {
    let natives = env.natives;
    match receiver {
        Ty::Adt { def, .. } => {
            let mut names: Vec<String> = env
                .resolutions
                .assoc_fns(*def)
                .into_iter()
                .filter(|(_, fn_def)| env.has_self(*fn_def))
                .map(|(name, _)| name.to_string())
                .collect();
            names.extend(natives.builtin_methods(BuiltinReceiver::Struct));
            names
        }
        Ty::Native(id) => natives
            .type_methods(*id)
            .into_iter()
            .filter(|name| {
                let Some(f) = natives.type_function(*id, name) else {
                    return false;
                };
                match env.native_signature(f).parameters {
                    NativeParameters::Typed { .. } => natives.is_method_of(f, *id),
                    NativeParameters::Declared { .. } | NativeParameters::Unknown => true,
                }
            })
            .collect(),
        other => builtin_of(other).map_or_else(Vec::new, |b| natives.builtin_methods(b)),
    }
}
