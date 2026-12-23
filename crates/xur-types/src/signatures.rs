//! What the type checker asks about the native functions and types a
//! program can name.
//!
//! The checker knows native code only through [`NativeSignatures`]: the
//! signature of a function by its [`NativeFnId`], and the fields and
//! methods of a type by its [`NativeTypeId`]. Types in the answers are
//! [`NativeTy`]s, descriptions the checker turns into its own
//! [`Ty`](crate::Ty) where the signature is used, as some of them depend
//! on the call: the receiver's element type, or a name looked up in the
//! program.
//!
//! The runtime's registry implements the trait; anything else that can
//! describe its functions may, so a program can be checked without one.

use std::sync::Arc;

use xur_resolve::{NativeFnId, NativeTypeId, PrimTy};

/// The native functions and types of a program, as the type checker sees
/// them. The ids are those the program's
/// [`NativeProvider`](xur_resolve::NativeProvider) declared.
pub trait NativeSignatures {
    /// The parameters and return type of the native function `function`.
    fn function(&self, function: NativeFnId) -> NativeSignature;

    /// Whether `function`, a function of the native type `ty`, takes a
    /// value of that type as its first parameter, so that
    /// `value.function(..)` passes the value there.
    fn is_method_of(&self, function: NativeFnId, ty: NativeTypeId) -> bool {
        match self.function(function).parameters {
            NativeParameters::Typed { params, .. } => params.first() == Some(&NativeTy::Native(ty)),
            NativeParameters::Declared { .. } | NativeParameters::Unknown => false,
        }
    }

    /// The name of the native type `ty`, for messages.
    fn type_name(&self, ty: NativeTypeId) -> String;

    /// The native type a signature means by the bare name `name`, when the
    /// module of the signature's function has no type of that name.
    fn type_named(&self, name: &str) -> Option<NativeTypeId>;

    /// The names of the fields of the native type `ty`, in order; `None`
    /// if it is not a struct.
    fn type_fields(&self, ty: NativeTypeId) -> Option<Vec<String>>;

    /// The type of the field `name` of the native type `ty`; `None` if it
    /// is not a struct or has no such field.
    fn type_field(&self, ty: NativeTypeId, name: &str) -> Option<NativeTy>;

    /// The names of the functions of the native type `ty` that may be
    /// called as methods of a value.
    fn type_methods(&self, ty: NativeTypeId) -> Vec<String>;

    /// The function `name` of the native type `ty`.
    fn type_function(&self, ty: NativeTypeId, name: &str) -> Option<NativeFnId>;

    /// The method `name` every value of the built-in kind `receiver` has.
    fn builtin_method(&self, receiver: BuiltinReceiver, name: &str) -> Option<NativeFnId>;

    /// The names of the methods every value of the built-in kind
    /// `receiver` has, sorted.
    fn builtin_methods(&self, receiver: BuiltinReceiver) -> Vec<String>;
}

impl<Signatures: NativeSignatures + ?Sized> NativeSignatures for Arc<Signatures> {
    fn function(&self, function: NativeFnId) -> NativeSignature {
        (**self).function(function)
    }

    fn is_method_of(&self, function: NativeFnId, ty: NativeTypeId) -> bool {
        (**self).is_method_of(function, ty)
    }

    fn type_name(&self, ty: NativeTypeId) -> String {
        (**self).type_name(ty)
    }

    fn type_named(&self, name: &str) -> Option<NativeTypeId> {
        (**self).type_named(name)
    }

    fn type_fields(&self, ty: NativeTypeId) -> Option<Vec<String>> {
        (**self).type_fields(ty)
    }

    fn type_field(&self, ty: NativeTypeId, name: &str) -> Option<NativeTy> {
        (**self).type_field(ty, name)
    }

    fn type_methods(&self, ty: NativeTypeId) -> Vec<String> {
        (**self).type_methods(ty)
    }

    fn type_function(&self, ty: NativeTypeId, name: &str) -> Option<NativeFnId> {
        (**self).type_function(ty, name)
    }

    fn builtin_method(&self, receiver: BuiltinReceiver, name: &str) -> Option<NativeFnId> {
        (**self).builtin_method(receiver, name)
    }

    fn builtin_methods(&self, receiver: BuiltinReceiver) -> Vec<String> {
        (**self).builtin_methods(receiver)
    }
}

/// The kinds of built-in value that have methods of their own, like
/// `list.push(x)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinReceiver {
    Bool,
    Int,
    Float,
    Str,
    Tuple,
    List,
    Map,
    Bytes,
    Ptr,
    Range,
    Record,
    /// Every struct and enum variant defined in Xur, for the methods they
    /// all have. Their own `impl` functions come first.
    Struct,
}

/// A type in a native signature, before the checker knows the call it is
/// used in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeTy {
    /// Nothing is known: any value.
    Unknown,
    /// The function does not return.
    Never,
    /// `()`
    Unit,
    /// A primitive: `str`, `i64`, `bytes`, `record`.
    Prim(PrimTy),
    /// A module value.
    Module,
    /// A registered native type.
    Native(NativeTypeId),
    /// `[T]`
    List(Box<NativeTy>),
    /// `map<K, V>`
    Map(Box<NativeTy>, Box<NativeTy>),
    /// `*T`
    Ptr(Box<NativeTy>),
    /// `(A, B)`, of at least one element.
    Tuple(Vec<NativeTy>),
    /// `fn(A, B) -> R`
    Fn {
        params: Vec<NativeTy>,
        ret: Box<NativeTy>,
    },
    /// Any one of several types.
    Union(Vec<NativeTy>),
    /// The prelude's `Option<T>`.
    Option(Box<NativeTy>),
    /// The prelude's `Result<T, E>`.
    Result(Box<NativeTy>, Box<NativeTy>),
    /// A type written by name, with its type arguments. The checker reads
    /// it as, in order: a built-in name (`str`, `int`, `list`, `Option`), a
    /// type parameter of the signature (`T`), a primitive, a native type of
    /// the function's own module, [`NativeSignatures::type_named`], and a
    /// type of the prelude.
    Named(String, Vec<NativeTy>),
    /// A type parameter of the signature, by name: `T` is the receiver's
    /// element, `K` and `V` a map's key and value, `U` one the call
    /// chooses.
    Param(String),
    /// The receiver's type argument at this position: `0` a list's
    /// element, `1` a map's value.
    ReceiverArg(u8),
}

impl NativeTy {
    /// `[elem]`
    pub fn list(elem: NativeTy) -> Self {
        Self::List(Box::new(elem))
    }

    /// `map<key, value>`
    pub fn map(key: NativeTy, value: NativeTy) -> Self {
        Self::Map(Box::new(key), Box::new(value))
    }

    /// `*target`
    pub fn ptr(target: NativeTy) -> Self {
        Self::Ptr(Box::new(target))
    }

    /// `Option<some>`
    pub fn option(some: NativeTy) -> Self {
        Self::Option(Box::new(some))
    }

    /// `Result<ok, err>`
    pub fn result(ok: NativeTy, err: NativeTy) -> Self {
        Self::Result(Box::new(ok), Box::new(err))
    }

    /// `fn(params) -> ret`
    pub fn func(params: Vec<NativeTy>, ret: NativeTy) -> Self {
        Self::Fn {
            params,
            ret: Box::new(ret),
        }
    }

    /// The type called `name`, with no type arguments.
    pub fn named(name: impl Into<String>) -> Self {
        Self::Named(name.into(), Vec::new())
    }
}

/// What a native function takes and returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSignature {
    /// The parameters' names, for display: one for every parameter, or one
    /// for each after the receiver.
    pub param_names: Vec<String>,
    pub parameters: NativeParameters,
    /// What the function returns, used where `parameters` gives no return
    /// type or an unknown one. Not read for
    /// [`NativeParameters::Declared`], which has its own.
    pub return_hint: Option<NativeTy>,
}

/// How much a native function says about its parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeParameters {
    /// A function with a fixed list of typed parameters, the last of which
    /// may be optional.
    Typed {
        params: Vec<NativeTy>,
        /// How many leading parameters must be given.
        required: usize,
        /// Whether `params` starts with the receiver of a built-in
        /// method. (A native type's method lists its receiver always; see
        /// [`NativeSignatures::is_method_of`].)
        receiver_first: bool,
        /// Whether the last of `params` stands for any number of arguments,
        /// each of its type.
        rest: bool,
        ret: NativeTy,
    },
    /// A function that reads its arguments itself and declares what it
    /// expects. The receiver of a method is not among `params`.
    Declared {
        params: Vec<NativeParam>,
        /// `None` for a function that returns `()`.
        ret: Option<NativeTy>,
        /// What is returned, used when `ret` is missing or unknown.
        inferred_ret: Option<NativeTy>,
    },
    /// A function that takes anything.
    Unknown,
}

/// A parameter of a [`NativeParameters::Declared`] function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeParam {
    pub name: String,
    pub ty: NativeTy,
    /// May be left out.
    pub optional: bool,
    /// Takes any number of further arguments.
    pub rest: bool,
}

impl NativeSignature {
    /// A function that takes exactly the named `params` and returns `ret`.
    pub fn typed<Name: Into<String>>(
        params: impl IntoIterator<Item = (Name, NativeTy)>,
        ret: NativeTy,
    ) -> Self {
        let (param_names, params): (Vec<String>, Vec<NativeTy>) = params
            .into_iter()
            .map(|(name, ty)| (name.into(), ty))
            .unzip();
        Self {
            param_names,
            parameters: NativeParameters::Typed {
                required: params.len(),
                params,
                receiver_first: false,
                rest: false,
                ret,
            },
            return_hint: None,
        }
    }

    /// A function that takes anything and returns an unknown type.
    pub fn unknown() -> Self {
        Self {
            param_names: Vec::new(),
            parameters: NativeParameters::Unknown,
            return_hint: None,
        }
    }
}
