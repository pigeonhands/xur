//! Running Xur programs.

pub mod convert;
pub mod doc;
mod error;
pub mod marshal;
pub mod reflect;
pub mod registry;
mod value;

pub use error::{RunResult, RuntimeError};
pub use marshal::{
    FromArg, FromValue, IntoXurValue, OneOf, OneOfVariants, Opt, OptionalArg, Raise, Res, TypeDesc,
    XurBytes, XurList, XurPtr, XurStr,
};
pub use reflect::{AdtInfo, FieldInfo, FnInfo, TypeRef};
pub use registry::{Context, Registry};
pub use value::{
    Adt, BuiltinType, Closure, FloatValue, IntValue, MapKey, NativeObject, Range, Record, Value,
    ValueIter, lock, with_pair,
};
pub use xur_resolve::LangItems;

#[cfg(any(test, feature = "testing"))]
pub mod testing;
