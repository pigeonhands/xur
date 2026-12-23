//! `Runtime.string(text)`: a managed string made from script text, for a
//! script to keep. Where a call takes text itself, a string is made for that
//! call (see [`call`](super::call)).

use xur_runtime::registry::TypeBuilder;
use xur_runtime::{Raise, RuntimeError, XurStr};

use super::Error;
use super::object::{self, ObjectValue};

/// Registers `Runtime.string(text)` on a frontend's runtime type `R`, whose
/// objects are `O`.
pub(crate) fn register_string<R, O: ObjectValue>(ty: &mut TypeBuilder<'_, R>)
where
    R: facet::Facet<'static> + Clone + Send + Sync + 'static,
{
    // A managed string holding `text`, for a script to make once and pass
    // to many calls: passing a `str` itself makes a new string each time.
    ty.named_method("string", &["text"], |_this: &R, text: XurStr| -> Raise<O> {
        hao_runtime::free_pending_handles();
        let made = super::runtime()
            .and_then(|runtime| runtime.new_string_handle(&text).map_err(Error::from));
        Raise(
            made.map(object::in_handle)
                .map_err(|error| RuntimeError::new(format!("string: {error}"))),
        )
    });
}
