//! Method calls and field accesses: what they resolve to on the
//! receiver's type.

use xur_ast::{MethodCall, NodeId};
use xur_resolve::{DefKind, NativeFnId, PrimTy, Res};
use xur_runtime::BuiltinType;
use xur_span::Symbol;

use super::{Conv, FnCtxt};
use crate::native::NativeCall;
use crate::results::{Callee, MethodRes};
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
}

/// The builtin type whose methods values of `ty` have.
pub(crate) fn builtin_of(ty: &Ty) -> Option<BuiltinType> {
    Some(match ty {
        Ty::Prim(prim) => match prim {
            PrimTy::Bool => BuiltinType::Bool,
            PrimTy::Int(_) => BuiltinType::Int,
            PrimTy::Float(_) => BuiltinType::Float,
            PrimTy::Str => BuiltinType::Str,
            PrimTy::Bytes => BuiltinType::Bytes,
            PrimTy::Map => BuiltinType::Map,
            PrimTy::Record => BuiltinType::Record,
            PrimTy::Type => return None,
        },
        Ty::Tuple(_) => BuiltinType::Tuple,
        Ty::List(_) => BuiltinType::List,
        Ty::Map(..) => BuiltinType::Map,
        Ty::Ptr(_) => BuiltinType::Ptr,
        Ty::Range(_) => BuiltinType::Range,
        Ty::Adt { .. } => BuiltinType::Struct,
        _ => return None,
    })
}

impl FnCtxt<'_, '_> {
    pub(super) fn method_call_ty(&mut self, id: NodeId, call: &MethodCall) -> Ty {
        let receiver = self.check_expr(&call.receiver, None);
        let receiver = self.int_or_float_default(&receiver);
        let turbofish = match &call.seg.args {
            Some(args) => args.args.iter().map(|ty| self.lower(ty)).collect(),
            None => Vec::new(),
        };
        let name = call.seg.ident.name;
        let Some(method) = self.lookup_method(&receiver, name, &turbofish) else {
            self.check_args(&call.args, &[], None, Conv::Xur);
            return Ty::Unknown;
        };
        let params = method.params.clone().unwrap_or_default();
        self.check_args(&call.args, &params, method.checked.as_deref(), method.conv);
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
    fn int_or_float_default(&mut self, ty: &Ty) -> Ty {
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
                    Some(Method {
                        callee: Callee::Fn(fn_def),
                        params: Some(params),
                        checked,
                        conv: Conv::Xur,
                        param_names: names,
                        ret,
                    })
                }
                Some(Res::Def(DefKind::NativeFn(id), _)) => {
                    Some(self.native_method(id, NativeCall::BuiltinMethod, &receiver))
                }
                _ => {
                    let id = env
                        .registry
                        .builtin_method(BuiltinType::Struct, name.as_str())?;
                    Some(self.native_method(id, NativeCall::BuiltinMethod, &receiver))
                }
            },
            Ty::Native(ty) => {
                let id = env.registry.type_function(*ty, name.as_str())?;
                Some(self.native_method(id, NativeCall::TypeMethod(*ty), &receiver))
            }
            other => {
                let builtin = builtin_of(other)?;
                let id = env.registry.builtin_method(builtin, name.as_str())?;
                Some(self.native_method(id, NativeCall::BuiltinMethod, &receiver))
            }
        }
    }

    /// A native method's signature for `receiver`: its `T`, `K` and `V`
    /// are the receiver's type arguments.
    fn native_method(&mut self, id: NativeFnId, call: NativeCall, receiver: &Ty) -> Method {
        let mut np = self.fresh_native_params();
        match receiver {
            Ty::List(elem) | Ty::Range(elem) => np.t = (**elem).clone(),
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
        }
    }

    /// The type of the field `name` of a value of type `base`.
    pub(crate) fn field_ty(&mut self, base: &Ty, name: &str) -> Ty {
        let env = self.env;
        match self.table.shallow(base) {
            Ty::Adt { def, args } => {
                if !matches!(env.resolutions.defs.get(def).kind, DefKind::Struct) {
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
                .native_field_ty(env.registry.type_shape(id), name)
                .unwrap_or(Ty::Unknown),
            Ty::Ptr(target) => self.field_ty(&target, name),
            _ => Ty::Unknown,
        }
    }
}
