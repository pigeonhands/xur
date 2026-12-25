//! Hooks on a function of a known native signature. The signature is the
//! one a script declared (`hook_as::<fn(A, ..) -> R>`), the one the
//! runtime says a method has, or the one a callback's own parameter and return types
//! describe ([`from_callback`](DeclaredHook::from_callback)). The hook is a
//! `hooking` native hook, which reads each argument where the platform's
//! convention puts it: structs by value, arguments on the stack, any return
//! type and any calling convention (x86 `stdcall`, `thiscall`, …).
//!
//! Each type is converted between its native value and a xur value by a
//! [`Param`]: integers, floats, `bool` and raw pointers directly, and the
//! [value types](super::value_types) through their own layout.
//!
//! A native hook calls the original itself, and so must know what it
//! returns. A hook made from a callback's types only knows what the callback
//! says: it [reads the saved registers](super::registers) while every
//! argument is in one, and is a native hook, on the callback's word, when
//! one isn't.

use std::ffi::c_void;
use std::sync::Arc;

use hooking::native::{CallConv, Signature, Type, Value};
use hooking::{HookTarget, NativeCall, NativeHook, NativeOutcome};
use xur_resolve::{FloatKind, IntKind, PrimTy, RtType};
use xur_runtime::convert::ConvertCx;
use xur_runtime::{FloatValue, IntValue, Pointee, Pointer, Value as XurValue, XurCallback};

use super::EnteredFrom;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use super::applied;
use super::value_types::{self, ValueType};
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use crate::stub::managed::hooked_original;

/// What the detour does with each call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// The callback's `Option` result overrides the return value; `None`
    /// runs the original.
    Detour,
    /// The callback returns the (possibly changed) arguments, and the
    /// original runs with them. (Only method pointers make these.)
    #[cfg_attr(not(any(feature = "hao-runtime", feature = "mono")), allow(dead_code))]
    RewriteArgs,
    /// The callback takes the [call](super::call_object) itself, to read
    /// and replace its arguments and run the original; its `Option` result
    /// is a detour's. (What a callback declaring a `Call` makes its hook.)
    CallObject,
}

/// The mode of a hook asked for as `mode` whose callback is `callback`: a
/// callback that takes the call makes its hook a [`Mode::CallObject`].
fn mode_for(callback: &XurCallback, mode: Mode) -> Result<Mode, String> {
    if !super::call_object::takes_call(callback) {
        return Ok(mode);
    }
    match mode {
        Mode::Detour | Mode::CallObject => Ok(Mode::CallObject),
        Mode::RewriteArgs => Err(
            "a callback that takes the `Call` replaces arguments with `set_arg`: \
             hook it as a detour"
                .to_owned(),
        ),
    }
}

/// How a declared type converts between native and xur values.
#[derive(Clone, Copy)]
pub(crate) enum Conversion {
    /// `()`: no value.
    Unit,
    /// An integer of the param's native type.
    Int,
    /// `bool`, passed as a native `i32`.
    Bool,
    /// `f32` or `f64`.
    Float,
    /// `*T`, a raw pointer.
    Pointer(Pointee),
    /// A native value type, by its own layout.
    Value(&'static ValueType),
    /// A struct of no type xur knows: no value converts to or from it.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    Opaque,
    /// A struct of no type xur knows, as the `bytes` of its native type.
    #[cfg(feature = "il2cpp-runtime")]
    Bytes,
}

/// One declared parameter (or the return): its native type and conversion.
#[derive(Clone)]
pub(crate) struct Param {
    pub(crate) native: Type,
    pub(crate) conversion: Conversion,
}

impl Param {
    /// The param a declared xur type stands for, or why it can't be passed.
    pub(super) fn from_declared(cx: &dyn ConvertCx, declared: &RtType) -> Result<Self, String> {
        let (native, conversion) = match declared {
            RtType::Unit => (Type::Void, Conversion::Unit),
            RtType::Ptr(pointee) => (Type::Pointer, Conversion::Pointer(Pointee::of(pointee))),
            RtType::Prim(PrimTy::Bool) => (Type::I32, Conversion::Bool),
            RtType::Prim(PrimTy::Int(kind)) => (int_type(*kind), Conversion::Int),
            RtType::Prim(PrimTy::Float(FloatKind::F32)) => (Type::F32, Conversion::Float),
            RtType::Prim(PrimTy::Float(FloatKind::F64)) => (Type::F64, Conversion::Float),
            RtType::Native { id, name } => match value_types::find(cx, *id) {
                Some(value_type) => ((value_type.native)(), Conversion::Value(value_type)),
                None => {
                    return Err(format!(
                        "`{name}` has no native layout (types passed by value: {})",
                        value_types::names()
                    ));
                }
            },
            RtType::Prim(
                PrimTy::Str | PrimTy::Bytes | PrimTy::Map | PrimTy::Record | PrimTy::Type,
            )
            | RtType::Any
            | RtType::Tuple(_)
            | RtType::List(_)
            | RtType::Adt { .. }
            | RtType::Fn { .. } => {
                return Err(format!(
                    "`{declared}` has no native layout: use an integer, float, bool, *T or a value type"
                ));
            }
        };
        Ok(Self { native, conversion })
    }

    /// `value`, of this param's native type, as a xur value.
    pub(crate) fn to_xur(&self, cx: &dyn ConvertCx, value: &Value) -> XurValue {
        match (self.conversion, value) {
            (Conversion::Unit, _) => XurValue::Unit,
            (Conversion::Int, value) => int_value(value)
                .map(XurValue::Int)
                .unwrap_or(XurValue::int(0)),
            (Conversion::Bool, value) => {
                XurValue::Bool(int_value(value).is_some_and(|n| n.to_i128() != 0))
            }
            (Conversion::Float, Value::F32(x)) => XurValue::Float(FloatValue::F32(*x)),
            (Conversion::Float, Value::F64(x)) => XurValue::Float(FloatValue::F64(*x)),
            (Conversion::Pointer(pointee), Value::Ptr(p)) => {
                XurValue::Ptr(Pointer::untyped(*p as usize as u64).typed(pointee))
            }
            (Conversion::Value(value_type), value) => {
                let mut bytes = vec![0u8; self.native.size()];
                // SAFETY: `bytes` has room for the param's native type, which
                // is `value`'s.
                unsafe { value.write_to(bytes.as_mut_ptr().cast()) };
                (value_type.read)(cx, bytes.as_ptr().cast())
            }
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            (Conversion::Opaque, _) => XurValue::Unit,
            #[cfg(feature = "il2cpp-runtime")]
            (Conversion::Bytes, value) => {
                let mut bytes = vec![0u8; self.native.size()];
                // SAFETY: `bytes` has room for the param's native type, which
                // is `value`'s.
                unsafe { value.write_to(bytes.as_mut_ptr().cast()) };
                XurValue::bytes(bytes)
            }
            (Conversion::Float | Conversion::Pointer(_), _) => XurValue::Unit,
        }
    }

    /// `value` as a native value of this param's type, or `None` if it isn't
    /// one of the declared type.
    pub(crate) fn to_native(&self, cx: &dyn ConvertCx, value: &XurValue) -> Option<Value> {
        Some(match (self.conversion, value) {
            (Conversion::Unit, _) => Value::Void,
            (Conversion::Int, XurValue::Int(n)) => Value::from_int(&self.native, n.to_i128())?,
            (Conversion::Bool, XurValue::Bool(b)) => Value::from_int(&self.native, i128::from(*b))?,
            (Conversion::Float, XurValue::Float(x)) => match self.native {
                Type::F32 => Value::F32(x.as_f32()),
                _ => Value::F64(x.as_f64()),
            },
            (Conversion::Float, XurValue::Int(n)) => match self.native {
                Type::F32 => Value::F32(n.to_i128() as f32),
                _ => Value::F64(n.to_i128() as f64),
            },
            (Conversion::Pointer(_), XurValue::Ptr(p)) => {
                Value::Ptr(p.address as usize as *mut c_void)
            }
            (Conversion::Pointer(_), XurValue::Int(n)) => {
                Value::Ptr(n.to_i128() as usize as *mut c_void)
            }
            (Conversion::Value(value_type), value) => {
                let mut bytes = vec![0u8; self.native.size()];
                if !(value_type.write)(cx, value, bytes.as_mut_ptr().cast()) {
                    return None;
                }
                // SAFETY: `bytes` now holds a value of the param's native type.
                unsafe { Value::read(&self.native, bytes.as_ptr().cast()) }
            }
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            (Conversion::Opaque, _) => return None,
            #[cfg(feature = "il2cpp-runtime")]
            (Conversion::Bytes, XurValue::Bytes(bytes)) => {
                let bytes = xur_runtime::lock(bytes);
                if bytes.len() != self.native.size() {
                    return None;
                }
                // SAFETY: `bytes` is as long as the param's native type.
                unsafe { Value::read(&self.native, bytes.as_ptr().cast()) }
            }
            #[cfg(feature = "il2cpp-runtime")]
            (Conversion::Bytes, _) => return None,
            (
                Conversion::Int | Conversion::Bool | Conversion::Float | Conversion::Pointer(_),
                _,
            ) => {
                return None;
            }
        })
    }
}

#[cfg(any(feature = "hao-runtime", feature = "mono"))]
impl Param {
    /// The param for an argument (or return) of the native type `native`,
    /// which the callback declared as `declared` (if it did): the declared
    /// type must be one a value of `native` converts to.
    fn from_native(
        cx: &dyn ConvertCx,
        native: &Type,
        declared: Option<&RtType>,
    ) -> Result<Self, String> {
        let conversion = match declared {
            None | Some(RtType::Any) => match native {
                Type::Void => Conversion::Unit,
                Type::F32 | Type::F64 => Conversion::Float,
                Type::Struct(_) => match value_types::find_native(cx, native) {
                    Some(value_type) => Conversion::Value(value_type),
                    None => {
                        return Err(format!(
                            "a struct of {} bytes: declare its type in the callback (types passed by value: {})",
                            native.size(),
                            value_types::names()
                        ));
                    }
                },
                _ if is_integer(native) => Conversion::Int,
                _ => return Err(format!("`{native:?}` has no xur type")),
            },
            Some(declared) => {
                return Param::from_declared(cx, declared)?
                    .passed_as(native)
                    .ok_or_else(|| {
                        format!("it is `{native:?}` in the method's signature, not a `{declared}`")
                    });
            }
        };
        Ok(Self {
            native: native.clone(),
            conversion,
        })
    }

    /// This param for a value the method passes as `native`, if its type is
    /// one a value of `native` converts to.
    fn passed_as(&self, native: &Type) -> Option<Self> {
        // A struct of one integer has a xur type only as that integer.
        let as_integer = struct_of_one_integer(native);
        let compatible = match self.conversion {
            Conversion::Unit => *native == Type::Void,
            Conversion::Int | Conversion::Bool | Conversion::Pointer(_) => {
                is_integer(as_integer.as_ref().unwrap_or(native))
            }
            Conversion::Float => matches!(native, Type::F32 | Type::F64),
            // The value type reads and writes the argument's bytes.
            Conversion::Value(_) => self.native.size() == native.size(),
            Conversion::Opaque => false,
            #[cfg(feature = "il2cpp-runtime")]
            Conversion::Bytes => false,
        };
        let native = match (self.conversion, as_integer) {
            (Conversion::Int | Conversion::Bool | Conversion::Pointer(_), Some(integer)) => integer,
            (_, _) => native.clone(),
        };
        compatible.then_some(Self {
            native,
            conversion: self.conversion,
        })
    }

    /// The param for a value of the native type `native` a script can do
    /// without: a struct of no value type xur knows is `()` to it. A detour
    /// can't return one (`Some(v)` runs the original instead) and a `Call`
    /// can't replace one, but the method can still be hooked.
    fn known_or_opaque(cx: &dyn ConvertCx, native: &Type) -> Self {
        Self::from_native(cx, native, None).unwrap_or_else(|_| Self {
            native: native.clone(),
            conversion: Conversion::Opaque,
        })
    }
}

#[cfg(any(feature = "hao-runtime", feature = "mono"))]
fn is_integer(native: &Type) -> bool {
    matches!(
        native,
        Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::U8
            | Type::U16
            | Type::U32
            | Type::U64
            | Type::Pointer
    )
}

/// The integer a struct of nothing else is passed as: managed code passes
/// and returns it where it does the integer.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn struct_of_one_integer(native: &Type) -> Option<Type> {
    let Type::Struct(fields) = native else {
        return None;
    };
    match fields
        .scalars(hooking::native::DataModel::host())
        .as_slice()
    {
        [(0, integer)]
            if !matches!(integer, Type::F32 | Type::F64) && integer.size() == native.size() =>
        {
            Some(integer.clone())
        }
        _ => None,
    }
}

/// The native integer type of a xur integer kind.
pub(super) fn int_type(kind: IntKind) -> Type {
    match kind {
        IntKind::I8 => Type::I8,
        IntKind::I16 => Type::I16,
        IntKind::I32 => Type::I32,
        IntKind::I64 => Type::I64,
        IntKind::Isize => Type::isize(),
        IntKind::U8 => Type::U8,
        IntKind::U16 => Type::U16,
        IntKind::U32 => Type::U32,
        IntKind::U64 => Type::U64,
        IntKind::Usize => Type::usize(),
    }
}

/// A native integer as a xur integer.
pub(crate) fn int_value(value: &Value) -> Option<IntValue> {
    Some(match *value {
        Value::I8(n) => IntValue::from(i64::from(n)),
        Value::I16(n) => IntValue::from(i64::from(n)),
        Value::I32(n) => IntValue::from(i64::from(n)),
        Value::I64(n) => IntValue::from(n),
        Value::U8(n) => IntValue::from(u64::from(n)),
        Value::U16(n) => IntValue::from(u64::from(n)),
        Value::U32(n) => IntValue::from(u64::from(n)),
        Value::U64(n) => IntValue::from(n),
        Value::Ptr(p) => IntValue::from(p as usize as u64),
        Value::Void | Value::F32(_) | Value::F64(_) | Value::Struct(_) => return None,
        ref other => {
            crate::log_error(format_args!(
                "native value {other:?} is of no known kind, so not an integer"
            ));
            return None;
        }
    })
}

/// Whether a callback parameter declared `callback_type` takes a value of
/// `signature_type`. A native type is the same type however it was named.
fn same_type(callback_type: &RtType, signature_type: &RtType) -> bool {
    match (callback_type, signature_type) {
        (RtType::Any, _) => true,
        (
            RtType::Native {
                id: callback_id, ..
            },
            RtType::Native {
                id: signature_id, ..
            },
        ) => callback_id == signature_id,
        (callback_type, signature_type) => callback_type == signature_type,
    }
}

/// What a hooked function returns, as far as its hook knows.
#[derive(Clone)]
pub(super) enum Returned {
    /// A value of this type: the function's signature was declared, or
    /// given by the runtime.
    Declared(Param),
    /// What the hook's callback says of it, by the return type it declares:
    /// the `R` of `-> Option<R>`, or nothing.
    ///
    /// While every argument is in a register the hook doesn't need to know:
    /// it reads the saved registers and never calls the original itself.
    /// Only for an argument that isn't does it take the callback's word,
    /// and a callback that gives none can't be a hook.
    SaidByCallback(Option<Param>),
}

/// A hook on a function of a known signature.
pub(crate) struct DeclaredHook {
    pub(super) callback: XurCallback,
    pub(super) mode: Mode,
    pub(super) params: Vec<Param>,
    pub(super) ret: Returned,
    pub(super) conv: CallConv,
    /// Whether a struct returned through a hidden pointer has that pointer
    /// after the first argument, as a managed method has it after `this`,
    /// and not before every argument, as a C function does.
    pub(super) this_before_hidden_return: bool,
    pub(super) entered_from: EnteredFrom,
    /// The hooked address, once the hook is installed.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(super) address: usize,
    /// What the calls of a [`Mode::CallObject`] hook share, once the hook
    /// is installed.
    pub(super) call_shape: Option<Arc<super::call_object::Shape>>,
    /// The method the hook is on, when a script found it by name.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(super) method: Option<&'static super::managed_method::ManagedMethod>,
}

impl DeclaredHook {
    /// A hook running `callback` for a function of the declared `params` and
    /// `ret` types, called with `conv`. Fails, naming the parameter, if a
    /// type can't be passed, or if `callback` declares a parameter of another
    /// type or a different number of them.
    pub(crate) fn new(
        callback: XurCallback,
        mode: Mode,
        params: &[RtType],
        ret: &RtType,
        conv: CallConv,
    ) -> Result<Self, String> {
        let cx = callback.cx();
        let declared = params
            .iter()
            .enumerate()
            .map(|(i, ty)| {
                Param::from_declared(cx, ty).map_err(|why| format!("parameter {i}: {why}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ret = Param::from_declared(cx, ret).map_err(|why| format!("return type: {why}"))?;
        let mode = mode_for(&callback, mode)?;
        if mode != Mode::CallObject
            && let Some(callback_types) = callback.param_types()
        {
            if callback_types.len() != params.len() {
                return Err(format!(
                    "the signature has {} parameters, the callback {}",
                    params.len(),
                    callback_types.len()
                ));
            }
            for (i, (signature_type, callback_type)) in
                params.iter().zip(&callback_types).enumerate()
            {
                if let Some(callback_type) = callback_type
                    && !same_type(callback_type, signature_type)
                {
                    return Err(format!(
                        "parameter {i} is `{signature_type}` in the signature but `{callback_type}` in the callback"
                    ));
                }
            }
        }
        Ok(Self {
            callback,
            mode,
            params: declared,
            ret: Returned::Declared(ret),
            conv,
            this_before_hidden_return: false,
            entered_from: EnteredFrom::Native,
            call_shape: None,
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            address: 0,
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            method: None,
        })
    }

    /// A hook running `callback` for a function of `signature` (what the
    /// runtime says a method's is). Each parameter the callback declares a type for
    /// must take a value of the signature's type: an integer for an integer
    /// or pointer, a float for a float, a value type of the struct's size.
    /// An undeclared struct parameter fails, naming it, except where the
    /// callback takes the `Call`, which has it as `()`.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(crate) fn from_signature(
        callback: XurCallback,
        mode: Mode,
        signature: &Signature,
    ) -> Result<Self, String> {
        let cx = callback.cx();
        let mode = mode_for(&callback, mode)?;
        // A callback that takes the call declares none of the arguments.
        let callback_types = match mode {
            Mode::CallObject => None,
            Mode::Detour | Mode::RewriteArgs => callback.param_types(),
        };
        if let Some(callback_types) = &callback_types
            && callback_types.len() != signature.args().len()
        {
            return Err(format!(
                "the method takes {} arguments ({}), the callback {}",
                signature.args().len(),
                "`this` counts as the first of an instance method's",
                callback_types.len()
            ));
        }
        let params = signature
            .args()
            .iter()
            .enumerate()
            .map(|(i, native)| {
                if mode == Mode::CallObject {
                    return Ok(Param::known_or_opaque(cx, native));
                }
                let declared = callback_types
                    .as_ref()
                    .and_then(|types| types.get(i))
                    .and_then(Option::as_ref);
                Param::from_native(cx, native, declared)
                    .map_err(|why| format!("parameter {i}: {why}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ret = Param::known_or_opaque(cx, signature.ret());
        Ok(Self {
            callback,
            mode,
            params,
            ret: Returned::Declared(ret),
            conv: signature.conv(),
            this_before_hidden_return: signature.this_before_hidden_return(),
            entered_from: EnteredFrom::Native,
            call_shape: None,
            address: 0,
            method: None,
        })
    }

    /// This hook, for a target whose code enters the detour as
    /// `entered_from` says (native code unless set).
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(crate) fn entered_from(mut self, entered_from: EnteredFrom) -> Self {
        self.entered_from = entered_from;
        self
    }

    /// This hook, for the managed method with compiled code at `code`, of
    /// types the script declared. They don't say where the method takes the
    /// pointer it returns a struct through: the runtime does, and when it
    /// can't, on Mono, a first argument that is an object.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(crate) fn returning_as_a_method(mut self, code: usize) -> Self {
        let (Returned::Declared(ret) | Returned::SaidByCallback(Some(ret))) = &self.ret else {
            return self;
        };
        let Some(first) = self.params.first() else {
            return self;
        };
        if !matches!(ret.native, Type::Struct(_)) {
            return self;
        }
        self.this_before_hidden_return = match super::managed_method::native_signature(code) {
            Ok(signature) => signature.this_before_hidden_return(),
            Err(_) => {
                super::managed_method::is_on_mono()
                    && matches!(
                        first.conversion,
                        Conversion::Value(value_type) if value_type.passed_by.is_some()
                    )
            }
        };
        self
    }

    /// This hook, on `method` (`None` for a hook on an address alone).
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    pub(crate) fn of_method(
        mut self,
        method: Option<&'static super::managed_method::ManagedMethod>,
    ) -> Self {
        self.method = method;
        self
    }

    /// Whether a parameter or the return is a managed runtime's object.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    fn passes_objects(&self, ret: &Param) -> bool {
        self.params.iter().chain([ret]).any(|param| {
            matches!(param.conversion, Conversion::Value(value_type) if value_type.passed_by.is_some())
        })
    }

    /// What the calls of this hook share, when its callback takes the call
    /// and the hooked function returns `ret`.
    fn shape_of_calls(&self, ret: &Param) -> Arc<super::call_object::Shape> {
        #[cfg(any(feature = "hao-runtime", feature = "mono"))]
        let is_managed = self.method.is_some()
            || self.entered_from != EnteredFrom::Native
            || self.passes_objects(ret);
        Arc::new(super::call_object::Shape {
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            managed: is_managed.then(|| super::call_object::ManagedOriginal {
                method: self.method,
                route: hooked_original::route(self.method, &self.params, ret),
            }),
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            address: self.address,
            params: self.params.clone(),
            ret: ret.clone(),
        })
    }

    /// [`shape_of_calls`](Self::shape_of_calls) for a method hooked through a
    /// [managed detour](super::managed_detour), which calls the original
    /// itself.
    #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
    pub(super) fn shape_of_managed_calls(&self, ret: &Param) -> Arc<super::call_object::Shape> {
        Arc::new(super::call_object::Shape {
            managed: None,
            address: self.address,
            params: self.params.clone(),
            ret: ret.clone(),
        })
    }

    /// Gives each param and the return the type the runtime passes it as,
    /// which `signature` is, and gives the return's. Fails, naming the
    /// parameter, when the hook's type isn't one for it.
    #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
    fn passed_as_in(&mut self, signature: &Signature) -> Result<Param, String> {
        if self.params.len() != signature.args().len() {
            return Err(format!(
                "the method takes {} arguments (`this` counts as the first of an instance \
                 method's), the hook {}",
                signature.args().len(),
                self.params.len()
            ));
        }
        let mismatch = |native: &Type, param: &Param| {
            format!(
                "it is `{native:?}` in the method's signature, not `{:?}`",
                param.native
            )
        };
        for (index, (param, native)) in self.params.iter_mut().zip(signature.args()).enumerate() {
            // One from the runtime's signature already.
            if param.native != *native {
                *param = param
                    .passed_as(native)
                    .ok_or_else(|| format!("parameter {index}: {}", mismatch(native, param)))?;
            }
        }
        let native = signature.ret();
        match &self.ret {
            Returned::Declared(ret) if ret.native == *native => Ok(ret.clone()),
            Returned::Declared(ret) => ret
                .passed_as(native)
                .ok_or_else(|| format!("return type: {}", mismatch(native, ret))),
            Returned::SaidByCallback(said) => {
                let ret = match said {
                    Some(said) if !matches!(said.conversion, Conversion::Unit) => said
                        .passed_as(native)
                        .ok_or_else(|| format!("return type: {}", mismatch(native, said)))?,
                    Some(_) | None => Param::known_or_opaque(self.callback.cx(), native),
                };
                Ok(ret)
            }
        }
    }

    /// Whether this entry of the hook is a callback's call of the original,
    /// made by a hook beneath this one, to be let through to it. (This
    /// hook's own callback calls none: one that does takes the call, and
    /// has a [`Shape`](super::call_object::Shape).)
    pub(super) fn is_the_original_called(&self) -> bool {
        #[cfg(any(feature = "hao-runtime", feature = "mono"))]
        {
            hooked_original::pass_through(self.address, None)
        }
        #[cfg(not(any(feature = "hao-runtime", feature = "mono")))]
        {
            false
        }
    }

    /// Prepares the managed runtime for this hook, if it passes the
    /// runtime's objects: its detour roots each one on the hooked function's
    /// own thread, through helpers that can only be made ready off that
    /// thread, so they are made ready now. A function that takes such an
    /// object is that runtime's code, and the detour is entered as from it.
    /// Fails if the runtime can't be prepared.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    fn prepare_for_objects(&mut self) -> Result<(), String> {
        let returned = match &self.ret {
            Returned::Declared(ret) => Some(ret),
            Returned::SaidByCallback(said) => said.as_ref(),
        };
        let passed_by =
            self.params
                .iter()
                .chain(returned)
                .find_map(|param| match param.conversion {
                    Conversion::Value(value_type) => value_type.passed_by,
                    Conversion::Unit
                    | Conversion::Int
                    | Conversion::Bool
                    | Conversion::Float
                    | Conversion::Pointer(_)
                    | Conversion::Opaque => None,
                    #[cfg(feature = "il2cpp-runtime")]
                    Conversion::Bytes => None,
                });
        let Some(passed_by) = passed_by else {
            return Ok(());
        };
        crate::stub::managed::warm_try_call().map_err(|error| {
            format!("the runtime can't be prepared for a hook that passes its objects: {error}")
        })?;
        if self.entered_from == EnteredFrom::Native {
            self.entered_from = passed_by();
        }
        Ok(())
    }

    /// The native signature of the hooked function, returning `ret`.
    pub(super) fn signature(&self, ret: &Param) -> Result<Signature, String> {
        let mut signature = Signature::builder()
            .conv(self.conv)
            .args(self.params.iter().map(|param| param.native.clone()))
            .ret(ret.native.clone());
        if self.this_before_hidden_return {
            signature = signature.this_before_hidden_return();
        }
        signature.build().map_err(|e| e.to_string())
    }

    /// Runs the callback for one call of a function returning `ret`, and
    /// says what becomes of the call. The original, when it runs, runs
    /// after the hook is off the stack (where the hook is frameless), with
    /// the caller's arguments or the rewritten ones.
    fn dispatch(&self, ret: &Param, call: &NativeCall<'_>) -> NativeOutcome {
        if self.is_the_original_called() {
            return NativeOutcome::Resume;
        }
        let cx = self.callback.cx();
        let args = call.args();
        let inputs: Vec<XurValue> = self
            .params
            .iter()
            .enumerate()
            .map(|(i, param)| param.to_xur(cx, &args.value(i)))
            .collect();
        let result = match self.callback.call(&inputs) {
            Ok(result) => result,
            Err(e) => {
                crate::log_error(format_args!("hook callback error: {}", e.message()));
                return NativeOutcome::Resume;
            }
        };
        match self.mode {
            // Not reached: a hook whose callback takes the call is
            // dispatched with its call shape.
            Mode::Detour | Mode::CallObject => match returned(ret, cx, result) {
                Some(value) => NativeOutcome::Return(value),
                None => NativeOutcome::Resume,
            },
            Mode::RewriteArgs => {
                // The callback returns a tuple of the arguments, or the one
                // argument itself.
                let outputs: &[XurValue] = match &result {
                    XurValue::Tuple(items) => items,
                    other => std::slice::from_ref(other),
                };
                // An argument returned unchanged keeps its native value, bit for
                // bit; one of another type than declared is left as it was.
                // Either way each value is of its argument's type, which the
                // hook needs of them to resume with them.
                let rewritten: Vec<Value> = (0..self.params.len())
                    .map(|i| {
                        let unchanged = args.value(i);
                        match outputs.get(i) {
                            Some(output) if inputs.get(i) != Some(output) => self.params[i]
                                .to_native(cx, output)
                                .filter(|value| value.ty() == self.params[i].native)
                                .unwrap_or(unchanged),
                            Some(_) | None => unchanged,
                        }
                    })
                    .collect();
                NativeOutcome::ResumeWith(rewritten)
            }
        }
    }
}

/// The return value, of type `ret`, a detour's `Option` result asks for:
/// `None` (and a value not of the return type) runs the original.
pub(super) fn returned(ret: &Param, cx: &dyn ConvertCx, result: XurValue) -> Option<Value> {
    let native = ret.to_native(cx, &overriding(cx, result)?);
    if native.is_none() {
        crate::log_error(format_args!(
            "hook callback returned a value not of the declared return type"
        ));
    }
    native
}

/// The value a detour's `Option` result gives for the function's: that of
/// `Some`.
pub(super) fn overriding(cx: &dyn ConvertCx, result: XurValue) -> Option<XurValue> {
    let XurValue::Adt(adt) = result else {
        return None;
    };
    if adt.ctor != cx.lang().some {
        return None;
    }
    adt.fields.first().cloned()
}

/// An installed hook, by how it reads each call.
pub(crate) enum InstalledHook {
    /// Through the hooked function's whole native signature.
    Native(NativeHook<'static>),
    /// Through the saved argument registers: the hook of a function whose
    /// return type nobody stated.
    #[cfg(target_arch = "x86_64")]
    Registers(hooking::SavedRegisterHook<'static>),
    /// Through a managed method made for the hook: the hook of a method
    /// CoreCLR compiled.
    #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
    Managed(hooking::Hook<'static>),
}

impl InstalledHook {
    /// This hook, as one of any kind.
    pub(crate) fn into_kind(self) -> Box<dyn hooking::HookKind> {
        match self {
            InstalledHook::Native(hook) => Box::new(hook),
            #[cfg(target_arch = "x86_64")]
            InstalledHook::Registers(hook) => Box::new(hook),
            #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
            InstalledHook::Managed(hook) => Box::new(hook),
        }
    }
}

impl std::ops::Deref for InstalledHook {
    type Target = dyn hooking::HookKind;

    fn deref(&self) -> &Self::Target {
        match self {
            InstalledHook::Native(hook) => hook,
            #[cfg(target_arch = "x86_64")]
            InstalledHook::Registers(hook) => hook,
            #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
            InstalledHook::Managed(hook) => hook,
        }
    }
}

impl std::ops::DerefMut for InstalledHook {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            InstalledHook::Native(hook) => hook,
            #[cfg(target_arch = "x86_64")]
            InstalledHook::Registers(hook) => hook,
            #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
            InstalledHook::Managed(hook) => hook,
        }
    }
}

/// Installs `hook` on `target`. The returned hook owns it; it must be
/// applied, and kept alive (or leaked, to keep it for good).
pub(crate) fn install(
    target: impl Into<HookTarget>,
    #[cfg_attr(not(any(feature = "hao-runtime", feature = "mono")), allow(unused_mut))]
    mut hook: DeclaredHook,
) -> Result<InstalledHook, String> {
    let target = target.into();
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    {
        hook.address = target.address();
        hook.prepare_for_objects()?;
    }
    #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
    match super::managed_detour::signature_at(hook.address) {
        Some(Ok(signature)) => {
            let ret = hook.passed_as_in(&signature)?;
            return super::managed_detour::install(target, hook, ret).map(InstalledHook::Managed);
        }
        Some(Err(why)) => {
            let what = match hook.method {
                Some(method) => format!("`{method}`"),
                None => format!("the method at {:#x}", hook.address),
            };
            super::managed_detour::warn_of_unseen_frames(&what, &why);
        }
        None => {}
    }
    let builder = hooking::HookBuilder::at(target).with_writer(super::hook_writer());
    let ret = match &hook.ret {
        Returned::Declared(ret) => {
            // A function whose arguments and return are all in registers is
            // hooked through them: its detour resumes the original instead
            // of calling it, so no frame of the hook is under the original
            // when it throws or unwinds.
            #[cfg(target_arch = "x86_64")]
            if hook.mode != Mode::CallObject
                && hook.conv == CallConv::default()
                && let Ok(signature) = super::registers::signature(&hook.params, Some(ret))
            {
                return super::registers::install(builder, signature, hook)
                    .map(InstalledHook::Registers);
            }
            ret.clone()
        }
        Returned::SaidByCallback(said) => {
            #[cfg(target_arch = "x86_64")]
            let in_registers = match super::registers::signature(&hook.params, said.as_ref()) {
                Ok(signature) => {
                    return super::registers::install(builder, signature, hook)
                        .map(InstalledHook::Registers);
                }
                Err(why) => why,
            };
            #[cfg(not(target_arch = "x86_64"))]
            let in_registers =
                "a hook with no declared return type is only supported on x86_64".to_owned();
            match said {
                Some(ret) => ret.clone(),
                // A hook that resumes the original needs no word on what
                // it returns: an integer is assumed, which only a callback
                // that overrides the return value relies on.
                None => {
                    let assumed = Param {
                        native: Type::U64,
                        conversion: Conversion::Int,
                    };
                    let frameless = hook
                        .signature(&assumed)
                        .is_ok_and(|signature| hooking::NativeHook::is_frameless_for(&signature));
                    if !frameless {
                        return Err(in_registers);
                    }
                    assumed
                }
            }
        }
    };
    let signature = hook.signature(&ret)?;
    if hook.mode == Mode::CallObject {
        let shape = hook.shape_of_calls(&ret);
        super::call_object::warn_if_refused(&shape);
        hook.call_shape = Some(shape);
    }
    // SAFETY: the target's signature, convention included, was declared by
    // the script (beside the callback or in its own types) or given by the
    // runtime, whose method it is.
    unsafe {
        builder.detour_native_resumable(signature, move |call| {
            hook.entered_from.run(|| match &hook.call_shape {
                Some(shape) => super::call_object::dispatch(shape, &hook.callback, call),
                None => hook.dispatch(&ret, call),
            })
        })
    }
    .map(InstalledHook::Native)
    .map_err(|e| e.to_string())
}

/// Installs and applies a hook on the managed method at `method`, of the
/// signature `signature` in the host's convention: what a method pointer's
/// `hook_as` and `hook_args_as` do. `entered_from` is the kind of code the
/// method is, and `found_as` the method, if a script found it by name.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn hook_method(
    method: *mut u8,
    callback: XurCallback,
    mode: Mode,
    signature: &xur_std::native::FnSig,
    entered_from: EnteredFrom,
    found_as: Option<&'static super::managed_method::ManagedMethod>,
) -> Result<InstalledHook, String> {
    let hook = DeclaredHook::new(
        callback,
        mode,
        &signature.params,
        &signature.ret,
        CallConv::default(),
    )?
    .returning_as_a_method(method as usize)
    .entered_from(entered_from)
    .of_method(found_as);
    apply(method, hook)
}

/// Installs `hook` at `method` and applies it. The hook stays applied, and
/// its code allocated, when the returned handle is dropped.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn apply(method: *mut u8, hook: DeclaredHook) -> Result<InstalledHook, String> {
    let mut hook = install(super::code_address(method)?, hook)?;
    // SAFETY: the hook's signature is the method's: declared, what the
    // runtime says it is, or the callback's own, which the script vouches for.
    unsafe { applied::apply(&mut *hook) }.map_err(|error| error.to_string())?;
    super::note_managed_original(hook.original_function().as_ptr() as usize);
    Ok(hook)
}

#[cfg(test)]
mod tests;
