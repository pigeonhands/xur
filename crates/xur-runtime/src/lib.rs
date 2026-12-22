//! Running Xur programs.

#![warn(missing_debug_implementations)]

pub mod attrs;
pub mod convert;
pub mod doc;
pub(crate) mod erased;
mod error;
pub mod marshal;
pub mod reflect;
pub mod registry;
mod value;

pub use attrs::{DisableAutoJit, DisableJit, JitLevel};
pub use convert::{CallHandle, ConvertCx};
pub use error::{RunResult, RuntimeError, RuntimeErrorKind};
pub use marshal::{
    Describe, Dyn, FromArg, FromValue, IntoXurValue, Nested, OneOf, OneOfVariants, Opt,
    OptionalArg, Raise, RaiseExt, Res, TypeDesc, XurBytes, XurCallback, XurFn, XurList, XurPtr,
    XurStr, desc,
};
pub use reflect::{AdtInfo, FieldInfo, FnInfo, TypeRef};
pub use registry::{
    BuiltinBuilder, Context, ElemHint, ModuleBuilder, NativeFn, RawParam, RawSig, RecordCtor,
    Registry, ReturnHint, Signature, TypeBuilder, XurType,
};
pub use value::{
    Adt, BuiltinType, Closure, FloatValue, IntValue, ListData, ListElem, MapKey, NativeObject,
    Range, Record, Value, ValueIter, lock, with_pair,
};
pub use xur_resolve::LangItems;

#[cfg(any(test, feature = "testing"))]
pub mod testing;
