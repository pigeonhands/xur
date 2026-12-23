//! What is in a rooted object, reached without holding its address where
//! the collector could move the object away from it.
//!
//! A handle keeps its object alive but doesn't pin it, so an address read
//! out of a handle is only good where nothing can move the object. The
//! routes here don't depend on that:
//!
//! - a read or a write of a value field is made while the runtime holds the
//!   object in place ([`with_address`]);
//! - a reference field is read, and what it names rooted, inside the
//!   runtime ([`object_at_offset`]), and written there too, so the collector
//!   is told of the new reference ([`write_object_at_offset`]);
//! - a collection is walked inside the runtime, each element rooted as it is
//!   produced ([`elements`]);
//! - two handles are compared inside the runtime ([`same_object`]).

use std::sync::Arc;

use hao_runtime::ObjectHandle;

use super::rooted::Rooted;
use super::{Error, RUNTIME};

/// The most elements [`elements`] roots: each is a GC handle of its own.
pub(crate) const MAX_ELEMENTS: usize = 1_000_000;

/// Runs `use_address` with the object's address, which stays its address
/// for as long as `use_address` runs: the runtime holds the object in place
/// meanwhile, on any thread.
pub(crate) fn with_address<T>(
    rooted: &Rooted,
    use_address: impl FnOnce(usize) -> Result<T, Error>,
) -> Result<T, Error> {
    rooted
        .handle()
        .with_pinned_address(use_address)
        .map_err(Error::from)?
}

/// A script's offset as the offset of a field: not negative.
fn field_offset(offset: i64) -> Result<usize, Error> {
    usize::try_from(offset)
        .map_err(|_| Error::Memory(format!("offset {offset} is not the offset of a field")))
}

/// The object the reference at `offset` in `rooted`'s object names, rooted
/// in a handle of its own; `None` for a null reference.
pub(crate) fn object_at_offset(rooted: &Rooted, offset: i64) -> Result<Option<Arc<Rooted>>, Error> {
    let field = field_offset(offset)?;
    // The runtime reads the field unchecked: an offset that leaves mapped
    // memory is refused here, while the object is held where it was looked
    // at.
    with_address(rooted, |base| super::deref_at(base, offset).map(drop))?;
    // SAFETY: the script vouches that a reference field is at the offset;
    // the eight bytes there were just seen to be readable.
    let handle = unsafe { rooted.handle().read_object_field(field) }?;
    Ok(Rooted::from_handle(handle))
}

/// Stores `value` (`None` for `null`) in the reference field at `offset` of
/// `rooted`'s object, as the runtime stores a reference: the collector is
/// told of it.
pub(crate) fn write_object_at_offset(
    rooted: &Rooted,
    offset: i64,
    value: Option<&Arc<Rooted>>,
) -> Result<(), Error> {
    let field = field_offset(offset)?;
    let runtime = RUNTIME.get().ok_or(Error::NotInitialized)?;
    // As for a read: the store itself is unchecked.
    with_address(rooted, |base| super::deref_at(base, offset).map(drop))?;
    // SAFETY: 0 is the handle for `null`, which owns nothing.
    let null = unsafe { ObjectHandle::from_raw(runtime, 0) };
    let value = value.map_or(&null, |value| value.handle());
    // SAFETY: the script vouches that a reference field is at the offset
    // and that its type takes the object stored.
    unsafe { rooted.handle().write_object_field(field, value) }?;
    Ok(())
}

/// The elements of the managed `IEnumerable` in `rooted`, the first
/// [`MAX_ELEMENTS`] of them, each rooted in a handle of its own.
pub(crate) fn elements(rooted: &Rooted) -> Result<Vec<Option<Arc<Rooted>>>, Error> {
    let handles = rooted.handle().enumerate_objects(MAX_ELEMENTS)?;
    Ok(handles.into_iter().map(Rooted::from_handle).collect())
}

/// Whether two script objects are the same managed object: both null, or
/// handles to one object.
pub(crate) fn same_object(
    left: Option<&Arc<Rooted>>,
    right: Option<&Arc<Rooted>>,
) -> Result<bool, Error> {
    match (left, right) {
        (None, None) => Ok(true),
        (None, Some(_)) | (Some(_), None) => Ok(false),
        (Some(left), Some(right)) if Arc::ptr_eq(left, right) => Ok(true),
        (Some(left), Some(right)) => Ok(left.handle().is_same_object(right.handle())?),
    }
}
