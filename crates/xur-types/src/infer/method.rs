//! Method calls and field accesses: what they resolve to on the
//! receiver's type.

use xur_ast::{MethodCall, NodeId};
use xur_resolve::{DefKind, NativeFnId, PrimTy, Res};
use xur_span::Symbol;

use super::{Conv, FnCtxt};
use crate::env::ReprEnum;
use crate::native::{Arity, NativeCall, NativeParams};
use crate::results::{Callee, MethodRes, TypeErrorKind};
use crate::signatures::BuiltinReceiver;
use crate::ty::Ty;

/// A method found on a receiver's type.
pub(crate) struct Method {
    pub callee: Callee,
    /// The parameters after the receiver.
    pub params: Option<Vec<Ty>>,
    /// The types the arguments must have (`params` as the callee checks
    /// them), and who checks them.
    pub checked: Option<Vec<Ty>>,
    pub conv: Conv,
    pub param_names: Vec<String>,
    pub ret: Ty,
    /// How many arguments it takes after the receiver, where known.
    pub arity: Option<Arity>,
}

/// The builtin type whose methods values of `ty` have.
pub(crate) fn builtin_of(ty: &Ty) -> Option<BuiltinReceiver> {
    Some(match ty {
        Ty::Prim(prim) => match prim {
            PrimTy::Bool => BuiltinReceiver::Bool,
            PrimTy::Int(_) => BuiltinReceiver::Int,
            PrimTy::Float(_) => BuiltinReceiver::Float,
            PrimTy::Str => BuiltinReceiver::Str,
            PrimTy::Bytes => BuiltinReceiver::Bytes,
            PrimTy::Map => BuiltinReceiver::Map,
            PrimTy::Record => BuiltinReceiver::Record,
            PrimTy::Type => return None,
        },
        Ty::Tuple(_) => BuiltinReceiver::Tuple,
        Ty::List(_) => BuiltinReceiver::List,
        Ty::Map(..) => BuiltinReceiver::Map,
        Ty::Ptr(_) => BuiltinReceiver::Ptr,
        Ty::Range(_) => BuiltinReceiver::Range,
        Ty::Adt { .. } => BuiltinReceiver::Struct,
        // Not values of one known type, or without built-in methods.
        Ty::Unknown
        | Ty::Never
        | Ty::Unit
        | Ty::Fn { .. }
        | Ty::Native(_)
        | Ty::Param(_)
        | Ty::Module
        | Ty::Union(_)
        | Ty::Untyped
        | Ty::Var(_) => return None,
    })
}

impl FnCtxt<'_, '_> {
    pub(super) fn method_call_ty(&mut self, id: NodeId, call: &MethodCall) -> Ty {
        /// The list methods that add an item, by the position of the item
        /// among their arguments. (`extend` converts each item of the list
        /// it's given, as a native function's argument.)
        const LIST_ADDERS: &[(&str, usize)] = &[("push", 0), ("insert", 1)];
        let receiver = self.check_expr(&call.receiver, None);
        let receiver = self.int_or_float_default(&receiver);
        let turbofish = match &call.seg.args {
            Some(args) => args.args.iter().map(|ty| self.lower(ty)).collect(),
            None => Vec::new(),
        };
        let name = call.seg.ident.name;
        let Some(method) = self.lookup_method(&receiver, name, &turbofish) else {
            if self.has_no_methods(&receiver, name) {
                self.error(
                    call.seg.ident.span,
                    TypeErrorKind::NoMethod {
                        similar: similar(
                            name.as_str(),
                            crate::members::method_names(self.env, &receiver),
                        ),
                        receiver: receiver.clone(),
                        name: name.as_str().to_owned(),
                    },
                );
            }
            self.check_args(&call.args, &[], None, Conv::Xur);
            return Ty::Unknown;
        };
        let params = method.params.clone().unwrap_or_default();
        self.check_args(&call.args, &params, method.checked.as_deref(), method.conv);
        // An item added to a list must be of its element type, as where
        // that type is written.
        if let Ty::List(elem) = self.table.shallow(&receiver)
            && let Some(&(_, at)) = LIST_ADDERS.iter().find(|(m, _)| *m == name.as_str())
            && let Some(item) = call.args.get(at)
        {
            let found = self.expr_ty_of(item);
            self.require(item.span, &super::expr::known(*elem), &found, Conv::Xur);
        }
        self.check_arity(call.span, name.as_str(), method.arity, call.args.len());
        self.record_method(
            id,
            MethodRes {
                callee: method.callee,
                receiver,
                params,
                param_names: method.param_names,
                ret: method.ret.clone(),
            },
        );
        method.ret
    }

    /// An int or float literal's type, which a method call can't wait on:
    /// `5.abs()` calls an int method.
    pub(super) fn int_or_float_default(&mut self, ty: &Ty) -> Ty {
        match self.table.var_kind(ty) {
            Some(super::VarKind::Int) => Ty::Prim(PrimTy::Int(xur_resolve::IntKind::I64)),
            Some(super::VarKind::Float) => Ty::F64,
            _ => self.table.shallow(ty),
        }
    }

    /// The method `name` of values of type `receiver`, its signature
    /// instantiated for that receiver.
    pub(crate) fn lookup_method(
        &mut self,
        receiver: &Ty,
        name: Symbol,
        turbofish: &[Ty],
    ) -> Option<Method> {
        let receiver = self.table.shallow(receiver);
        let env = self.env;
        match &receiver {
            Ty::Adt { def, .. } => match env.resolutions.assoc_fn(*def, name) {
                Some(Res::Def(DefKind::Fn, fn_def)) if env.is_decorated(fn_def) => Some(Method {
                    callee: Callee::Fn(fn_def),
                    params: None,
                    checked: None,
                    conv: Conv::Xur,
                    param_names: Vec::new(),
                    ret: Ty::Unknown,
                    arity: None,
                }),
                Some(Res::Def(DefKind::Fn, fn_def)) => {
                    let (mut params, ret, mut names, has_self) =
                        self.fn_instance_full(fn_def, turbofish)?;
                    let mut checked = self.checked_params(fn_def);
                    if has_self && !params.is_empty() {
                        let self_ty = params.remove(0);
                        self.table.unify(&self_ty, &receiver);
                        names.remove(0);
                        if let Some(checked) = &mut checked {
                            checked.remove(0);
                        }
                    }
                    // Without `self`, the receiver is still passed first.
                    let arity = has_self.then(|| Arity::exact(params.len()));
                    Some(Method {
                        callee: Callee::Fn(fn_def),
                        params: Some(params),
                        checked,
                        conv: Conv::Xur,
                        param_names: names,
                        ret,
                        arity,
                    })
                }
                Some(Res::Def(DefKind::NativeFn(id), _)) => {
                    Some(self.native_method(id, NativeCall::BuiltinMethod, &receiver))
                }
                _ => {
                    let id = env
                        .natives
                        .builtin_method(BuiltinReceiver::Struct, name.as_str())?;
                    Some(self.native_method(id, NativeCall::BuiltinMethod, &receiver))
                }
            },
            Ty::Native(ty) => {
                let id = env.natives.type_function(*ty, name.as_str())?;
                Some(self.native_method(id, NativeCall::TypeMethod(*ty), &receiver))
            }
            other => {
                let builtin = builtin_of(other)?;
                let id = env.natives.builtin_method(builtin, name.as_str())?;
                Some(self.native_method(id, NativeCall::BuiltinMethod, &receiver))
            }
        }
    }

    /// A native method's signature for `receiver`: its `T`, `K` and `V`
    /// are the receiver's type arguments.
    fn native_method(&mut self, id: NativeFnId, call: NativeCall, receiver: &Ty) -> Method {
        let mut np = self.fresh_native_params();
        match receiver {
            Ty::List(elem) | Ty::Range(elem) => np.t = super::expr::known((**elem).clone()),
            Ty::Map(k, v) => {
                np.k = (**k).clone();
                np.v = (**v).clone();
                np.t = (**v).clone();
            }
            Ty::Prim(PrimTy::Bytes) => np.t = Ty::U8,
            Ty::Adt { args, .. } => {
                if let Some(first) = args.first() {
                    np.t = first.clone();
                }
                if let Some(second) = args.get(1) {
                    np.v = second.clone();
                }
            }
            _ => {}
        }
        let sig = self.env.native_sig(id, call, &np);
        Method {
            callee: Callee::Native(id),
            params: sig.params,
            checked: self.checked_native_params(id, call),
            conv: Conv::Native,
            param_names: sig.param_names,
            ret: sig.ret,
            arity: sig.arity,
        }
    }

    /// Whether values of type `receiver`, which has no method `name`, are
    /// sure to fail calling it: their type is known and is all the runtime
    /// looks methods up by.
    fn has_no_methods(&self, receiver: &Ty, name: Symbol) -> bool {
        let env = self.env;
        match self.table.shallow(receiver) {
            // A repr enum's values are integers at runtime.
            Ty::Adt { def, .. } => !env.repr_enums.contains(&ReprEnum::Xur(def)),
            // A native type kept as a record also has the record methods.
            Ty::Native(id) => {
                !env.repr_enums.contains(&ReprEnum::Native(id))
                    && env
                        .natives
                        .builtin_method(BuiltinReceiver::Record, name.as_str())
                        .is_none()
            }
            Ty::Prim(prim) => !matches!(prim, PrimTy::Map | PrimTy::Record | PrimTy::Type),
            Ty::Tuple(_) | Ty::List(_) | Ty::Range(_) | Ty::Ptr(_) => true,
            _ => false,
        }
    }

    /// Whether values of type `base` are sure to have no field `name`.
    pub(crate) fn has_no_field(&self, base: &Ty, name: &str) -> bool {
        let env = self.env;
        match self.table.shallow(base) {
            Ty::Adt { def, .. } => {
                matches!(env.resolutions.definitions().get(def).kind, DefKind::Struct)
                    && env
                        .items
                        .fields(def)
                        .is_some_and(|fields| match name.parse::<usize>() {
                            Ok(index) => index >= fields.len(),
                            Err(_) => !fields
                                .iter()
                                .any(|f| f.ident.is_some_and(|i| i.name.as_str() == name)),
                        })
            }
            Ty::Tuple(elems) => name.parse::<usize>().map_or(true, |i| i >= elems.len()),
            Ty::Native(id) => {
                env.natives.type_fields(id).is_some() && env.natives.type_field(id, name).is_none()
            }
            Ty::Prim(prim) => !matches!(prim, PrimTy::Map | PrimTy::Record | PrimTy::Type),
            Ty::List(_) | Ty::Range(_) => true,
            _ => false,
        }
    }

    /// The type of the field `name` of a value of type `base`.
    pub(crate) fn field_ty(&mut self, base: &Ty, name: &str) -> Ty {
        let env = self.env;
        match self.table.shallow(base) {
            Ty::Adt { def, args } => {
                if !matches!(env.resolutions.definitions().get(def).kind, DefKind::Struct) {
                    return Ty::Unknown;
                }
                let fields = env.items.fields(def).unwrap_or(&[]);
                let field = match name.parse::<usize>() {
                    Ok(index) => fields.get(index),
                    Err(_) => fields
                        .iter()
                        .find(|f| f.ident.is_some_and(|i| i.name.as_str() == name)),
                };
                let Some(field) = field else {
                    return Ty::Unknown;
                };
                let subst = env.adt_subst(def, &args);
                let ty = env.lower_ty(&field.ty, None).subst(&subst);
                self.table.freshen(&ty)
            }
            Ty::Tuple(elems) => name
                .parse::<usize>()
                .ok()
                .and_then(|i| elems.get(i).cloned())
                .unwrap_or(Ty::Unknown),
            Ty::Native(id) => env
                .natives
                .type_field(id, name)
                .map_or(Ty::Unknown, |field| {
                    env.native_ty(&field, &NativeParams::unknown())
                }),
            Ty::Ptr(target) => self.field_ty(&target, name),
            _ => Ty::Unknown,
        }
    }
}

/// The one of `candidates` closest to `name`, if it's close enough to be a
/// likely misspelling: a few edits away, or the same but for case.
pub(crate) fn similar(name: &str, candidates: Vec<String>) -> Option<String> {
    let lower = name.to_lowercase();
    // Any two short names are a few edits apart; only longer ones are
    // misspellings of each other.
    let limit = name.chars().count() / 3;
    candidates
        .into_iter()
        .filter(|c| c != name)
        .map(|c| {
            let distance = if c.to_lowercase() == lower {
                0
            } else {
                edit_distance(&lower, &c.to_lowercase())
            };
            (distance, c)
        })
        .filter(|(distance, _)| *distance <= limit)
        .min()
        .map(|(_, c)| c)
}

/// How many single-character insertions, deletions, substitutions and
/// swaps of neighbours turn `a` into `b`.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    // d[i][j]: the distance between a[..i] and b[..j].
    let mut d = vec![vec![0; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let substitute = d[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]);
            let mut best = substitute.min(d[i - 1][j] + 1).min(d[i][j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[a.len()][b.len()]
}
