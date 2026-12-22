//! Reads and writes of a rooted object's memory, by its address of the
//! moment.
//!
//! A handle keeps its object alive but doesn't pin it. On Mono an attached
//! thread that holds the address in a local keeps the object where it is.
//! On CoreCLR that is true of a thread in cooperative mode (a hook's
//! detour) only; on any other thread a collection can move the object
//! between the moment its address is read from the handle and the moment
//! the address is used. There the address is read again afterwards: a read
//! made at an address the object has since left is made again, and a
//! reference read out of the object is kept only once the object is seen to
//! still hold it.

use std::sync::Arc;

use hao_runtime::{Backend, ObjectHandle};

use super::rooted::Rooted;
use super::{Error, RUNTIME};

/// How many times an access is made again because the object moved.
pub(crate) const ATTEMPTS: usize = 8;

/// Whether a collection can move objects while the calling thread holds one
/// by address: on CoreCLR, on a thread that is not in cooperative mode.
pub(crate) fn collector_can_move_objects_under_this_thread() -> bool {
    RUNTIME
        .get()
        .is_some_and(|runtime| runtime.backend() == Backend::CoreClr)
        && !hao_runtime::gc_mode::is_cooperative()
}

fn kept_moving() -> Error {
    Error::Memory("the object kept moving while it was accessed".to_owned())
}

/// Reads from the object at its current address, with `read`. Where the
/// object can move under the thread, a read is made again if it did.
pub(crate) fn read<T>(
    rooted: &Rooted,
    read: impl Fn(usize) -> Result<T, Error>,
) -> Result<T, Error> {
    let can_move = collector_can_move_objects_under_this_thread();
    for _ in 0..ATTEMPTS {
        let address = rooted.address()?;
        let value = read(address);
        if !can_move || rooted.address()? == address {
            return value;
        }
    }
    Err(kept_moving())
}

/// Writes to the object at its current address, with `write`. Where the
/// object can move under the thread, the write is made again at the
/// object's new address if it moved; the write at the address it left can't
/// be taken back.
pub(crate) fn write(
    rooted: &Rooted,
    write: impl Fn(usize) -> Result<(), Error>,
) -> Result<(), Error> {
    read(rooted, write)
}

/// The object the reference at `offset` in `rooted`'s object names, rooted
/// in a handle of its own; `None` for a null reference.
pub(crate) fn object_at_offset(rooted: &Rooted, offset: i64) -> Result<Option<Arc<Rooted>>, Error> {
    let runtime = RUNTIME.get().ok_or(Error::NotInitialized)?;
    let reference_at = |base: usize| super::deref_at(base, offset);
    let can_move = collector_can_move_objects_under_this_thread();
    for _ in 0..ATTEMPTS {
        let base = rooted.address()?;
        let reference = match reference_at(base) {
            Ok(reference) => reference,
            // The object may have moved off a page that is now unmapped.
            Err(_) if can_move && rooted.address()? != base => continue,
            Err(error) => return Err(error),
        };
        if reference == 0 {
            if !can_move || rooted.address()? == base {
                return Ok(None);
            }
            continue;
        }
        // SAFETY: the reference was just read out of a live object. On Mono
        // it has been in a local of this attached thread since; on a CoreCLR
        // thread in cooperative mode no collection has run since. On any
        // other CoreCLR thread one may have, which is checked below.
        let handle = unsafe { ObjectHandle::from_object_address(runtime, reference) }
            .map_err(|error| Error::Clr(error.to_string()))?;
        if !can_move {
            return Ok(Rooted::from_handle(handle));
        }
        // A collection that moved the referenced object rewrote the field,
        // so the field still holding the address means the handle was made
        // on the object. Otherwise the handle may name freed memory: it is
        // freed here, at once, before a collection can come across it.
        if matches!(rooted.address().and_then(reference_at), Ok(now) if now == reference) {
            return Ok(Rooted::from_handle(handle));
        }
        drop(handle);
    }
    Err(kept_moving())
}

/// The elements of the managed `IEnumerable` in `rooted`, each rooted in a
/// handle of its own.
pub(crate) fn elements(rooted: &Rooted) -> Result<Vec<Option<Arc<Rooted>>>, Error> {
    let runtime = RUNTIME.get().ok_or(Error::NotInitialized)?;
    let enumerate = || -> Result<Vec<usize>, Error> {
        let address = rooted.address()?;
        // SAFETY: the handle keeps the object, which the script vouches is
        // an `IEnumerable`, alive; its address was read just now.
        unsafe { runtime.enumerate(address) }.map_err(|error| Error::Clr(error.to_string()))
    };
    let root_all = |addresses: &[usize]| -> Result<Vec<ObjectHandle>, Error> {
        addresses
            .iter()
            .map(|&address| {
                // SAFETY: the address is an element the runtime just listed.
                // On Mono and in cooperative mode nothing has moved it; on
                // any other CoreCLR thread that is checked by the caller.
                unsafe { ObjectHandle::from_object_address(runtime, address) }
                    .map_err(|error| Error::Clr(error.to_string()))
            })
            .collect()
    };
    let rooted_elements =
        |handles: Vec<ObjectHandle>| Ok(handles.into_iter().map(Rooted::from_handle).collect());
    if !collector_can_move_objects_under_this_thread() {
        return rooted_elements(root_all(&enumerate()?)?);
    }
    // Enumerating again and getting the same addresses means no element
    // moved while the handles were made. An enumerable that makes its
    // elements anew each time never repeats them: its last handles are
    // kept as they are.
    let mut addresses = enumerate()?;
    for attempt in 1..=ATTEMPTS {
        let handles = root_all(&addresses)?;
        let again = enumerate()?;
        if again == addresses || attempt == ATTEMPTS {
            return rooted_elements(handles);
        }
        drop(handles);
        addresses = again;
    }
    Err(kept_moving())
}
