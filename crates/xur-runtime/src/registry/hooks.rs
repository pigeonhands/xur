//! Operations on registered native types.
//!
//! Field reads, display, equality, cloning and building are all driven by the
//! value's facet [`Shape`] through a [`Peek`], so none of them needs the
//! concrete Rust type: the opaque path (`ty::<T>`) and the reflected path (the
//! walk) share one implementation. The only per-type knowledge left is whether
//! a type's values *borrow* kept-alive memory and so must never be cloned out
//! or rebuilt — that lives in [`TypeHooks`].

use facet::Peek;

use crate::convert::{ConvertCx, peek_to_value};
use crate::{RunResult, Value};

/// The per-type facts that a value's shape cannot supply on its own. A type
/// registered with its Rust value has `Some`; a type kept as a materialized
/// record has `None`.
#[derive(Clone, Copy)]
pub(super) struct TypeHooks {
    /// Whether values of this type borrow memory kept alive beside them
    /// (`ty_borrowing`). Such values can be read but never cloned out of the
    /// object or moved into another value, since the clone would outlive the
    /// borrowed memory.
    pub(super) borrowing: bool,
}

impl TypeHooks {
    /// Hooks for a type registered with its Rust value, cloned and rebuilt
    /// freely.
    pub(super) fn owned() -> Self {
        Self { borrowing: false }
    }

    /// Hooks for a type whose values borrow kept-alive memory: readable, but
    /// never cloned out or rebuilt.
    pub(super) fn borrowing() -> Self {
        Self { borrowing: true }
    }
}

/// Reads field `name` of the struct behind `peek`.
pub(super) fn field_from_peek(
    cx: &dyn ConvertCx,
    peek: Peek<'_, 'static>,
    name: &str,
) -> Option<RunResult<Value>> {
    let field = peek.into_struct().ok()?.field_by_name(name).ok()?;
    Some(peek_to_value(cx, field))
}

/// The value's `Display`, or its `Debug`, or `None` when the type has
/// neither (an opaque type), so the caller can fall back to its Xur name
/// rather than facet's `⟨Type⟩` placeholder.
pub(super) fn display_from_peek(peek: Peek<'_, 'static>) -> Option<String> {
    let placeholder = format!("⟨{}⟩", peek.shape());
    // Without a `Display`, a peek's `Display` is the `⟨Type⟩` placeholder.
    let displayed = peek.to_string();
    if displayed != placeholder {
        return Some(displayed);
    }
    // Fall back to `Debug`, which is the same placeholder when absent.
    let debugged = format!("{peek:?}");
    (debugged != placeholder).then_some(debugged)
}
