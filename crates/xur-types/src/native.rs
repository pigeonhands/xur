//! Types of native functions and values for one call, from what the
//! program's [`NativeSignatures`](crate::NativeSignatures) describe.

use xur_resolve::{DefId, DefKind, Namespace, NativeFnId, NativeTypeId, PrimTy, Res};
use xur_span::Symbol;

use crate::env::Env;
use crate::signatures::{NativeParameters, NativeTy};
use crate::ty::Ty;

/// What the type parameters in a native signature stand for: `T` is the
/// receiver's element (a list's item), `K`/`V` a map's key and value, `U`
/// one the call chooses (what a closure returns). And where its type names
/// are looked up first.
#[derive(Debug, Clone)]
pub(crate) struct NativeParams {
    pub t: Ty,
    pub u: Ty,
    pub k: Ty,
    pub v: Ty,
    /// The native module the signature's function is registered in, whose
    /// types its names mean before any other module's.
    pub module: Option<DefId>,
}

impl NativeParams {
    /// Every parameter `_`: a signature as the function checks it.
    pub fn unknown() -> Self {
        Self {
            t: Ty::Unknown,
            u: Ty::Unknown,
            k: Ty::Unknown,
            v: Ty::Unknown,
            module: None,
        }
    }

    fn named(&self, name: &str) -> Option<Ty> {
        Some(match name {
            "T" => self.t.clone(),
            "U" => self.u.clone(),
            "K" => self.k.clone(),
            "V" => self.v.clone(),
            _ => return None,
        })
    }

    /// The receiver's `n`th type argument.
    fn positional(&self, n: u8) -> Ty {
        match n {
            0 => self.t.clone(),
            1 => self.v.clone(),
            _ => Ty::Unknown,
        }
    }
}

/// A native function's parameter and return types.
#[derive(Debug, Clone)]
pub(crate) struct NativeSig {
    /// `None` when the function takes anything (a raw function that
    /// doesn't say).
    pub params: Option<Vec<Ty>>,
    pub param_names: Vec<String>,
    pub ret: Ty,
    /// How many arguments it takes, where its registration says.
    pub arity: Option<Arity>,
}

/// How many arguments a function takes: from `min` to `max`, or any number
/// from `min` if `max` is `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Arity {
    pub min: usize,
    pub max: Option<usize>,
}

impl Arity {
    pub fn exact(n: usize) -> Self {
        Arity {
            min: n,
            max: Some(n),
        }
    }

    pub fn accepts(self, n: usize) -> bool {
        n >= self.min && self.max.is_none_or(|max| n <= max)
    }
}

/// How a native function is called, which decides whether its signature
/// lists a receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeCall {
    /// By path, every parameter given as an argument.
    Path,
    /// As a method of a builtin type, whose signatures leave the receiver
    /// out.
    BuiltinMethod,
    /// As a method of the registered type, whose methods list the receiver
    /// first (and whose other functions don't take one).
    TypeMethod(NativeTypeId),
}

impl Env<'_> {
    /// The signature of the native function `id` called as `call`, without
    /// the receiver's parameter.
    pub fn native_sig(&self, id: NativeFnId, call: NativeCall, np: &NativeParams) -> NativeSig {
        let np = &NativeParams {
            module: self.native_fn_module(id),
            ..np.clone()
        };
        let f = self.native_signature(id);
        let hinted = |np: &NativeParams| {
            f.return_hint
                .as_ref()
                .map_or(Ty::Unknown, |hint| self.native_ty(hint, np))
        };
        match &f.parameters {
            NativeParameters::Typed {
                params: param_types,
                required,
                receiver_first,
                rest,
                ret,
            } => {
                let skip = match call {
                    NativeCall::TypeMethod(ty) => usize::from(self.natives.is_method_of(id, ty)),
                    NativeCall::BuiltinMethod => usize::from(*receiver_first),
                    NativeCall::Path => 0,
                };
                let params: Vec<Ty> = param_types[skip..]
                    .iter()
                    .map(|d| self.native_ty(d, np))
                    .collect();
                // Names are given either for every parameter or for those
                // after the receiver.
                let names_skip = if f.param_names.len() == param_types.len() {
                    skip
                } else {
                    0
                };
                let param_names = f.param_names.iter().skip(names_skip).cloned().collect();
                let mut ret = self.native_ty(ret, np);
                if ret.is_unknown() && f.return_hint.is_some() {
                    ret = hinted(np);
                }
                // A type's function that doesn't take the type first, called
                // as a method, gets the receiver as its first argument anyway.
                let arity =
                    (skip == 1 || !matches!(call, NativeCall::TypeMethod(_))).then(|| Arity {
                        min: required.saturating_sub(skip),
                        max: (!rest).then_some(param_types.len() - skip),
                    });
                NativeSig {
                    params: Some(params),
                    param_names,
                    ret,
                    arity,
                }
            }
            NativeParameters::Declared {
                params: declared,
                ret,
                inferred_ret,
            } => {
                // Arguments line up with parameters only if the optional ones
                // come last: `scroll(id?, max_height?, body)` tells its
                // arguments apart by their types.
                let positional = declared
                    .iter()
                    .skip_while(|p| !p.optional && !p.rest)
                    .all(|p| p.optional || p.rest);
                let params = positional
                    .then(|| declared.iter().map(|p| self.native_ty(&p.ty, np)).collect());
                let param_names = declared.iter().map(|p| p.name.clone()).collect();
                // The written return type, unless it says nothing and a hint
                // says more.
                let inferred = |np: &NativeParams| {
                    inferred_ret
                        .as_ref()
                        .map(|inferred| self.native_ty(inferred, np))
                };
                let ret = match ret {
                    Some(written) => match self.native_ty(written, np) {
                        Ty::Unknown => inferred(np).unwrap_or(Ty::Unknown),
                        ty => ty,
                    },
                    None => inferred(np).unwrap_or(Ty::Unit),
                };
                let arity = Arity {
                    min: declared.iter().filter(|p| !p.optional && !p.rest).count(),
                    max: (!declared.iter().any(|p| p.rest)).then_some(declared.len()),
                };
                NativeSig {
                    params,
                    param_names,
                    ret,
                    arity: Some(arity),
                }
            }
            NativeParameters::Unknown => NativeSig {
                params: None,
                param_names: f.param_names.clone(),
                ret: hinted(np),
                arity: None,
            },
        }
    }

    /// The type a [`NativeTy`] describes, for a call whose type parameters
    /// are `np`.
    pub fn native_ty(&self, described: &NativeTy, np: &NativeParams) -> Ty {
        let all = |items: &[NativeTy]| -> Vec<Ty> {
            items.iter().map(|item| self.native_ty(item, np)).collect()
        };
        match described {
            NativeTy::Unknown => Ty::Unknown,
            NativeTy::Never => Ty::Never,
            NativeTy::Unit => Ty::Unit,
            NativeTy::Prim(prim) => Ty::Prim(*prim),
            NativeTy::Module => Ty::Module,
            NativeTy::Native(id) => Ty::Native(*id),
            NativeTy::List(elem) => Ty::list(self.native_ty(elem, np)),
            NativeTy::Map(key, value) => {
                Ty::map(self.native_ty(key, np), self.native_ty(value, np))
            }
            NativeTy::Ptr(target) => Ty::ptr(self.native_ty(target, np)),
            NativeTy::Tuple(items) => Ty::Tuple(all(items)),
            NativeTy::Fn { params, ret } => Ty::func(all(params), self.native_ty(ret, np)),
            NativeTy::Union(options) => Ty::union(all(options)),
            NativeTy::Option(some) => self.option_of(self.native_ty(some, np)),
            NativeTy::Result(ok, err) => {
                self.result_of(self.native_ty(ok, np), self.native_ty(err, np))
            }
            NativeTy::Named(name, args) => self.named_ty(name, all(args), np),
            NativeTy::Param(name) => np.named(name).unwrap_or(Ty::Unknown),
            NativeTy::ReceiverArg(n) => np.positional(*n),
        }
    }

    /// A named type with its arguments: a builtin, a type parameter, a
    /// registered native type or a Xur type.
    fn named_ty(&self, name: &str, args: Vec<Ty>, np: &NativeParams) -> Ty {
        let mut args = args.into_iter();
        let mut next = || args.next().unwrap_or(Ty::Unknown);
        match name {
            "str" | "String" => return Ty::STR,
            "int" => return Ty::I64,
            "float" => return Ty::F64,
            "any" | "_" | "fn" | "Value" | "number" => return Ty::Unknown,
            "list" | "Vec" => return Ty::list(next()),
            "map" => {
                let k = next();
                return Ty::map(k, next());
            }
            "ptr" => return Ty::ptr(next()),
            "module" => return Ty::Module,
            "()" => return Ty::Unit,
            "Option" => return self.option_of(next()),
            "Result" => {
                let ok = next();
                let err = args.next().unwrap_or(Ty::STR);
                return self.result_of(ok, err);
            }
            _ => {}
        }
        if let Some(ty) = np.named(name) {
            return ty;
        }
        if let Some(prim) = PrimTy::from_name(Symbol::intern(name)) {
            return match prim {
                PrimTy::Map => Ty::map(Ty::Unknown, Ty::Unknown),
                other => Ty::Prim(other),
            };
        }
        // Modules may register different types under one name: the
        // function's own module comes first.
        if let Some(module) = np.module
            && let Some(Res::Def(DefKind::NativeType(id), _)) =
                self.resolutions
                    .lookup(module, Namespace::Type, Symbol::intern(name))
        {
            return Ty::Native(id);
        }
        if let Some(id) = self.natives.type_named(name) {
            return Ty::Native(id);
        }
        // The only Xur types native code can name are the prelude's: a
        // program's own type that happens to share the name is unrelated.
        if let Some(prelude) = self.prelude
            && let Some(Res::Def(DefKind::Struct | DefKind::Enum, def)) =
                self.resolutions
                    .lookup(prelude, Namespace::Type, Symbol::intern(name))
        {
            return self.adt_with_args(def, args.collect(), None);
        }
        Ty::Unknown
    }
}
