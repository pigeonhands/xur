//! A managed object as a script holds it: through a GC handle.
//!
//! The collector doesn't scan script memory, so an object only a script
//! refers to would be freed under it, and one the collector moves would be
//! left behind at its old address. A [`Rooted`] is a strong GC handle to the
//! object: it keeps the object alive and names it wherever it is moved to.
//! Script values share one by `Arc`, and the handle is freed when the last
//! of them is dropped (see [`release`](super::release)).

use std::mem::ManuallyDrop;
use std::sync::Arc;

use hao_runtime::ObjectHandle;

use super::{Error, RUNTIME, release};

/// A managed object kept alive by a GC handle. Never the handle for `null`:
/// a script's null object holds no `Rooted`.
pub(crate) struct Rooted {
    /// Taken out once, when the value is dropped.
    handle: ManuallyDrop<ObjectHandle>,
}

impl Rooted {
    /// The object behind `handle`, or `None` if it is the handle for `null`.
    pub(crate) fn from_handle(handle: ObjectHandle) -> Option<Arc<Self>> {
        if handle.is_null() {
            return None;
        }
        Some(Arc::new(Self {
            handle: ManuallyDrop::new(handle),
        }))
    }

    /// Roots the object at `address` (`None` for address 0).
    ///
    /// # Safety
    /// As for [`ObjectHandle::from_object_address`]: `address` is 0 or the
    /// address of a live object of the attached runtime, which the collector
    /// has not been able to move or free since the caller read the address.
    pub(crate) unsafe fn from_address(address: usize) -> Result<Option<Arc<Self>>, Error> {
        if address == 0 {
            return Ok(None);
        }
        let runtime = RUNTIME.get().ok_or(Error::NotInitialized)?;
        // SAFETY: the caller's contract is this function's.
        let handle = unsafe { ObjectHandle::from_object_address(runtime, address) }
            .map_err(|error| Error::Clr(error.to_string()))?;
        Ok(Self::from_handle(handle))
    }

    /// The handle, for a call that reads the object out of it inside managed
    /// code.
    pub(crate) fn handle(&self) -> &ObjectHandle {
        &self.handle
    }

    /// The object's address right now. Good for a read, a write or a raw
    /// call only under the conditions [`ObjectHandle::target_address`]
    /// lists; anywhere else an identity to compare or log.
    pub(crate) fn address(&self) -> Result<usize, Error> {
        self.handle
            .target_address()
            .map_err(|error| Error::Clr(error.to_string()))
    }
}

impl Drop for Rooted {
    fn drop(&mut self) {
        // SAFETY: the handle is taken here only, and never used again.
        let handle = unsafe { ManuallyDrop::take(&mut self.handle) };
        release::later(handle);
    }
}

/// The address of the object `rooted` holds, 0 for a null object.
pub(crate) fn address_of(rooted: Option<&Arc<Rooted>>) -> Result<usize, Error> {
    rooted.map_or(Ok(0), |rooted| rooted.address())
}

/// Whether two script objects are the same managed object: both null, or
/// handles to one object.
pub(crate) fn same_object(
    left: Option<&Arc<Rooted>>,
    right: Option<&Arc<Rooted>>,
) -> Result<bool, Error> {
    let (left, right) = match (left, right) {
        (None, None) => return Ok(true),
        (None, Some(_)) | (Some(_), None) => return Ok(false),
        (Some(left), Some(right)) => (left, right),
    };
    if Arc::ptr_eq(left, right) {
        return Ok(true);
    }
    // Two addresses read one after the other name one object only if the
    // collector moved nothing in between: read the first again to see that
    // it didn't.
    for _ in 0..super::access::ATTEMPTS {
        let first = left.address()?;
        let second = right.address()?;
        if !super::access::collector_can_move_objects_under_this_thread()
            || left.address()? == first
        {
            return Ok(first == second);
        }
    }
    Err(Error::Clr(
        "the objects kept moving while they were compared".to_owned(),
    ))
}
