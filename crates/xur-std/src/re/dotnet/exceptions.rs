//! The constructors of BCL exception types by their shape, so a script
//! treats `new ArgumentException(message)` and `new IOException(message)`
//! alike.
//!
//! ```text
//! let made = dotnet::ExceptionConstructor::from_method(method)?;
//! made.exception;   // the WellKnown exception type
//! made.kind;        // ExceptionConstructorKind::NewMessage
//! made.method();    // back to the catalog method
//! ```

use hao::dotnet::entries::well_known::{ExceptionConstructor, ExceptionConstructorKind};
use xur_runtime::registry::ModuleBuilder;

use super::AnyWellKnownMethod;

/// Registered after the shape walk, which registers the `WellKnown` and
/// `WellKnownMethod` these refer to.
pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    // Which constructor of an exception type: `New`, `NewMessage`,
    // `NewInner`, and the parameter-name forms of the argument exceptions.
    dotnet.ty::<ExceptionConstructorKind>();
    dotnet
        .ty::<ExceptionConstructor>()
        // The exception constructor `method` is, whatever its exception
        // type; `none` for any other method.
        .named_function("from_method", &["method"], |method: AnyWellKnownMethod| {
            ExceptionConstructor::try_from(method.0).ok()
        })
        // The catalog method for this constructor; `none` when the catalog
        // has no such constructor for the exception type.
        .method("method", |constructor: &ExceptionConstructor| {
            constructor.method()
        });
}
