//! The managed-object script type both managed frontends register
//! (`coreclr::ManagedObject`, `mono::Object`): a GC handle to an object, and
//! reads and writes at offsets from the object's address of the moment.
//!
//! A handle keeps its object alive but doesn't pin it, so an address read out
//! of a handle is only good where nothing can move the object. A value field
//! is read or written while the runtime holds the object in place; a
//! reference field, the elements of a collection and whether two objects are
//! the same are left to the runtime, which roots each object it hands out.

use facet::Facet;
use hao_runtime::{ObjectHandle, SharedObjectHandle, free_pending_handles};
use xur_runtime::registry::{ModuleBuilder, TypeBuilder};
use xur_runtime::{Raise, RuntimeError};

use super::Error;

/// The most elements `enumerate` returns: each is a GC handle of its own.
const MAX_ELEMENTS: usize = 1_000_000;

/// A frontend's script object: a null object, or a managed object in a GC
/// handle its copies share, which is freed after the last is dropped.
pub(crate) trait ObjectValue: Facet<'static> + Clone + Send + Sync + 'static {
    /// The handle, `None` for a null object.
    fn handle(&self) -> Option<&SharedObjectHandle>;

    /// The script object for `handle` (null for `None`), which is not the
    /// handle for `null`.
    fn from_handle(handle: Option<SharedObjectHandle>) -> Self;
}

/// Declares a frontend's script object type `$name`, shown as `$shown`.
macro_rules! object_value {
    ($(#[$attribute:meta])* $visibility:vis struct $name:ident, shown as $shown:literal) => {
        $(#[$attribute])*
        #[derive(facet::Facet, Clone)]
        #[facet(opaque)]
        $visibility struct $name(
            Option<hao_runtime::SharedObjectHandle>,
        );

        impl $crate::stub::managed::object::ObjectValue for $name {
            fn handle(&self) -> Option<&hao_runtime::SharedObjectHandle> {
                self.0.as_ref()
            }

            fn from_handle(handle: Option<hao_runtime::SharedObjectHandle>) -> Self {
                Self(handle)
            }
        }

        /// Two script objects are equal when they are the same object,
        /// whichever handles they hold it by. A comparison the runtime can't
        /// make is of two different objects.
        impl PartialEq for $name {
            fn eq(&self, other: &Self) -> bool {
                $crate::stub::managed::object::is_same(self, other).unwrap_or(false)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                $crate::stub::managed::object::show(f, $shown, self.0.as_ref())
            }
        }
    };
}
pub(crate) use object_value;

/// Whether two script objects are the same managed object, wherever the
/// collector has it now. Null is only null.
pub(crate) fn is_same<O: ObjectValue>(first: &O, second: &O) -> Result<bool, Error> {
    match (first.handle(), second.handle()) {
        (None, None) => Ok(true),
        (Some(first), Some(second)) => first.is_same_object(second).map_err(Error::from),
        (None, Some(_)) | (Some(_), None) => Ok(false),
    }
}

/// Writes an object as `Name(null)` or `Name(0x<address>)`, the address
/// being where the object is right now.
pub(crate) fn show(
    f: &mut std::fmt::Formatter<'_>,
    name: &str,
    handle: Option<&SharedObjectHandle>,
) -> std::fmt::Result {
    let Some(handle) = handle else {
        return write!(f, "{name}(null)");
    };
    match handle.target_address() {
        Ok(address) => write!(f, "{name}(0x{address:x})"),
        Err(_) => write!(f, "{name}(handle 0x{:x})", handle.as_raw()),
    }
}

/// The null object of a frontend.
pub(crate) fn null<O: ObjectValue>() -> O {
    O::from_handle(None)
}

/// The object in `handle`, null for the handle of `null`.
pub(crate) fn in_handle<O: ObjectValue>(handle: ObjectHandle) -> O {
    O::from_handle(shared(handle))
}

/// `handle` for script values to share; `None` for the handle of `null`.
pub(crate) fn shared(handle: ObjectHandle) -> Option<SharedObjectHandle> {
    (!handle.is_null()).then(|| handle.into())
}

/// The object at `address` (null for 0), rooted now.
///
/// # Safety
/// As for [`ObjectHandle::from_object_address`]: `address` is 0 or the
/// address of a live object of the attached runtime, which the collector has
/// not been able to move or free since the caller read the address.
pub(crate) unsafe fn at_address<O: ObjectValue>(address: usize) -> Result<O, Error> {
    if address == 0 {
        return Ok(null());
    }
    // SAFETY: the caller's contract is this function's.
    let handle = unsafe { ObjectHandle::from_object_address(super::runtime()?, address) }?;
    Ok(in_handle(handle))
}

/// The object's address right now, 0 for a null object.
pub(crate) fn address<O: ObjectValue>(object: &O) -> Result<usize, Error> {
    let address = object
        .handle()
        .map_or(Ok(0), |handle| handle.target_address());
    address.map_err(Error::from)
}

/// The handle of an object a read or write is made on: a null object has no
/// memory.
fn non_null<O: ObjectValue>(object: &O) -> Result<&SharedObjectHandle, Error> {
    object
        .handle()
        .ok_or_else(|| Error::Memory("the object is null".to_owned()))
}

/// Runs `access`, a read or a write, with `object`'s address, which stays
/// its address meanwhile: the runtime holds the object in place, on any
/// thread.
pub(crate) fn at_its_address<O: ObjectValue, T>(
    object: &O,
    access: impl FnOnce(usize) -> Result<T, Error>,
) -> Result<T, Error> {
    non_null(object)?.with_pinned_address(access)?
}

/// Runs `use_address` with `object`'s address (0 for a null object), held
/// in place meanwhile: for a call that takes its object by address.
#[cfg(feature = "godot")]
pub(crate) fn with_address<O: ObjectValue, T>(
    object: &O,
    use_address: impl FnOnce(usize) -> Result<T, Error>,
) -> Result<T, Error> {
    match object.handle() {
        Some(handle) => handle.with_pinned_address(use_address)?,
        None => use_address(0),
    }
}

/// A script's offset as the offset of a field: not negative.
fn field_offset(offset: i64) -> Result<usize, Error> {
    usize::try_from(offset)
        .map_err(|_| Error::Memory(format!("offset {offset} is not the offset of a field")))
}

/// A failure to reach a reference field: of the memory it is in, or of the
/// runtime.
fn field_error(error: hao_runtime::Error) -> Error {
    match error {
        hao_runtime::Error::Memory(why) => Error::Memory(why),
        other => other.into(),
    }
}

/// The object the reference field at `offset` of `object` holds.
fn read_object<O: ObjectValue>(object: &O, offset: i64) -> Result<O, Error> {
    let (handle, offset) = (non_null(object)?, field_offset(offset)?);
    // SAFETY: the script vouches that a reference field is at the offset.
    let held = unsafe { handle.read_object_field_checked(offset) }.map_err(field_error)?;
    Ok(in_handle(held))
}

/// Stores `value` in the reference field at `offset` of `object`, as the
/// runtime stores a reference: the collector is told of it.
fn write_object<O: ObjectValue>(object: &O, offset: i64, value: &O) -> Result<(), Error> {
    let (handle, offset) = (non_null(object)?, field_offset(offset)?);
    let value = value.handle().map(|value| &**value);
    // SAFETY: the script vouches that a reference field is at the offset and
    // that its type takes the object stored.
    unsafe { handle.write_object_field_checked(offset, value) }.map_err(field_error)
}

/// Registers the module functions that make objects: `null`,
/// `from_address`, `enumerate` and `warm_enumerate`.
pub(crate) fn register_object_functions<O: ObjectValue>(m: &mut ModuleBuilder<'_>) {
    m.function("null", || -> O { null() });

    // Roots the object at an address the script got as a plain integer (a
    // hook argument it declared as an integer, a pointer it read). The
    // handle is made at once, so the address only has to be good now.
    m.named_function("from_address", &["addr"], |addr: i64| -> Raise<O> {
        let address = usize::try_from(addr)
            .map_err(|_| RuntimeError::new(format!("{addr} is not an address")));
        Raise(address.and_then(|address| {
            // SAFETY: the script vouches that the address is null or that of
            // a live object the collector has not been able to move since
            // the script got it: a hook's argument inside that hook's
            // callback, or an address it read on this thread just now.
            let object = unsafe { at_address(address) }
                .map_err(|error| RuntimeError::new(format!("from_address: {error}")));
            // Only now: freeing a handle can let a collection move the
            // object from the address the script gave.
            free_pending_handles();
            object
        }))
    });

    // Materializes any managed `IEnumerable` (lazy iterators, LINQ chains,
    // dictionary views — whose layout pointer math cannot read) into a list
    // of its elements, walked inside the runtime.
    m.named_function("enumerate", &["obj"], |obj: O| -> Result<Vec<O>, Error> {
        let Some(handle) = obj.handle() else {
            return Ok(Vec::new());
        };
        free_pending_handles();
        let elements = handle.enumerate_objects(MAX_ELEMENTS)?;
        Ok(elements.into_iter().map(in_handle).collect())
    });

    // Prepares `enumerate` for a hook's thread, which can't prepare it for
    // itself: on CoreCLR that is what `warm_try_call` compiles, on Mono the
    // enumerator's methods are looked up.
    m.named_function("warm_enumerate", &[], || -> Result<(), Error> {
        let rt = super::runtime()?;
        match rt.backend() {
            hao_runtime::Backend::CoreClr => super::warm_try_call(),
            hao_runtime::Backend::Mono => rt.warm_enumerate().map_err(Error::from),
        }
    });
}

/// Registers the methods every frontend's object has: `address`, `is_null`,
/// `non_null`, `same_object`, the reads and writes at an offset,
/// `write_object`, `read_string` and `read_bytes`.
pub(crate) fn register_object<O: ObjectValue>(ty: &mut TypeBuilder<'_, O>) {
    // Where the object is right now: an identity to compare or log. The
    // collector can move the object, so the address is not one to keep.
    ty.method("address", |o: &O| -> Raise<i64> {
        Raise(
            address(o)
                .map(|address| address as i64)
                .map_err(|error| RuntimeError::new(format!("address: {error}"))),
        )
    })
    .method("is_null", |o: &O| -> bool { o.handle().is_none() })
    // Null-safe accessor: `Some(obj)` when the object is non-null, `None`
    // otherwise. Prefer this over returning a null sentinel so callers get
    // a compiler-checked `Option` instead of an easy-to-forget
    // `.is_null()` check.
    .method("non_null", |o: &O| -> Option<O> {
        o.handle().is_some().then(|| o.clone())
    })
    // Whether two values are one managed object (or both null), however
    // each was come by.
    .named_method(
        "same_object",
        &["other"],
        |o: &O, other: O| -> Raise<bool> {
            Raise(
                is_same(o, &other)
                    .map_err(|error| RuntimeError::new(format!("same_object: {error}"))),
            )
        },
    )
    .named_method(
        "read_i64",
        &["offset"],
        |o: &O, offset: i64| -> Result<i64, Error> {
            at_its_address(o, |base| super::read_i64_at(base, offset))
        },
    )
    // Bare object via `Raise`, not `Result`: pointer-chasing reads a
    // reference that may legitimately be null (the caller checks
    // `.is_null()`) and chains (`x.deref(8).deref(16)`); only genuinely
    // unreadable memory is a fault worth raising, which the draw-error
    // handler reports with its span.
    .named_method("deref", &["offset"], |o: &O, offset: i64| -> Raise<O> {
        Raise(read_object(o, offset).map_err(|error| RuntimeError::new(format!("deref: {error}"))))
    })
    .named_method(
        "read_u8",
        &["offset"],
        |o: &O, offset: i64| -> Result<i64, Error> {
            at_its_address(o, |base| super::read_u8_at(base, offset))
        },
    )
    .named_method(
        "read_i32",
        &["offset"],
        |o: &O, offset: i64| -> Result<i64, Error> {
            at_its_address(o, |base| super::read_i32_at(base, offset))
        },
    )
    .named_method(
        "write_i32",
        &["offset", "value"],
        |o: &O, offset: i64, value: i64| -> Result<(), Error> {
            at_its_address(o, |base| super::write_i32_at(base, offset, value))
        },
    )
    .named_method(
        "write_i64",
        &["offset", "value"],
        |o: &O, offset: i64, value: i64| -> Result<(), Error> {
            at_its_address(o, |base| super::write_i64_at(base, offset, value))
        },
    )
    // Stores a reference (or null) in a reference field. The runtime makes
    // the store, which tells the collector of the new reference; a raw
    // write of the other object's address (what `write_i64` would do)
    // doesn't.
    .named_method(
        "write_object",
        &["offset", "other"],
        |o: &O, offset: i64, other: O| -> Result<(), Error> {
            free_pending_handles();
            write_object(o, offset, &other)
        },
    )
    .named_method(
        "write_u8",
        &["offset", "value"],
        |o: &O, offset: i64, value: i64| -> Result<(), Error> {
            at_its_address(o, |base| super::write_u8_at(base, offset, value))
        },
    )
    .method("read_string", |o: &O| -> Result<String, Error> {
        at_its_address(o, |base| {
            super::read_managed_string(base).map_err(Error::Memory)
        })
    })
    .named_method(
        "read_bytes",
        &["offset", "count"],
        |o: &O, offset: i64, count: i64| -> Result<Vec<u8>, Error> {
            at_its_address(o, |base| super::read_bytes_at(base, offset, count))
        },
    );
}
