//! The managed-object script type both managed frontends register
//! (`coreclr::ManagedObject`, `mono::Object`): a GC handle to an object, and
//! reads and writes at offsets from the object's address of the moment.

use std::sync::Arc;

use facet::Facet;
use xur_runtime::registry::{ModuleBuilder, TypeBuilder};
use xur_runtime::{Raise, RuntimeError};

use super::rooted::{self, Rooted};
use super::{Error, RUNTIME, access, release};

/// A frontend's script object: a null object, or a managed object rooted in
/// a handle its copies share.
pub(crate) trait ObjectValue: Facet<'static> + Clone + Send + Sync + 'static {
    /// The handle, `None` for a null object.
    fn rooted(&self) -> Option<&Arc<Rooted>>;

    /// The script object for `rooted` (null for `None`).
    fn from_rooted(rooted: Option<Arc<Rooted>>) -> Self;
}

/// Declares a frontend's script object type `$name`, shown as `$shown`.
macro_rules! object_value {
    ($(#[$attribute:meta])* $visibility:vis struct $name:ident, shown as $shown:literal) => {
        $(#[$attribute])*
        #[derive(facet::Facet, Clone)]
        #[facet(opaque)]
        $visibility struct $name(
            Option<std::sync::Arc<$crate::stub::managed::rooted::Rooted>>,
        );

        impl $crate::stub::managed::object::ObjectValue for $name {
            fn rooted(&self) -> Option<&std::sync::Arc<$crate::stub::managed::rooted::Rooted>> {
                self.0.as_ref()
            }

            fn from_rooted(
                rooted: Option<std::sync::Arc<$crate::stub::managed::rooted::Rooted>>,
            ) -> Self {
                Self(rooted)
            }
        }

        /// Two script objects are equal when they are the same object,
        /// whichever handles they hold it by.
        impl PartialEq for $name {
            fn eq(&self, other: &Self) -> bool {
                $crate::stub::managed::object::is_same(self.0.as_ref(), other.0.as_ref())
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

/// Whether two script objects are the same object: null is only null, and
/// two handles are compared by the runtime, wherever the object now is. A
/// comparison the runtime can't make is of two different objects.
pub(crate) fn is_same(first: Option<&Arc<Rooted>>, second: Option<&Arc<Rooted>>) -> bool {
    match (first, second) {
        (None, None) => true,
        (Some(first), Some(second)) => {
            Arc::ptr_eq(first, second)
                || first
                    .handle()
                    .is_same_object(second.handle())
                    .unwrap_or(false)
        }
        (None, Some(_)) | (Some(_), None) => false,
    }
}

/// Writes an object as `Name(null)` or `Name(0x<address>)`, the address
/// being where the object is right now.
pub(crate) fn show(
    f: &mut std::fmt::Formatter<'_>,
    name: &str,
    rooted: Option<&Arc<Rooted>>,
) -> std::fmt::Result {
    match rooted.map(|rooted| rooted.address()) {
        None => write!(f, "{name}(null)"),
        Some(Ok(address)) => write!(f, "{name}(0x{address:x})"),
        Some(Err(_)) => write!(f, "{name}(handle 0x{:x})", rooted.map_or(0, handle_bits)),
    }
}

fn handle_bits(rooted: &Arc<Rooted>) -> isize {
    rooted.handle().as_raw()
}

/// The null object of a frontend.
pub(crate) fn null<O: ObjectValue>() -> O {
    O::from_rooted(None)
}

/// The object at `address`, rooted now.
///
/// # Safety
/// As for [`Rooted::from_address`].
pub(crate) unsafe fn at_address<O: ObjectValue>(address: usize) -> Result<O, Error> {
    // SAFETY: the caller's contract is this function's.
    unsafe { Rooted::from_address(address) }.map(O::from_rooted)
}

/// The object's address right now, 0 for a null object.
pub(crate) fn address<O: ObjectValue>(object: &O) -> Result<usize, Error> {
    rooted::address_of(object.rooted())
}

/// The handle of an object a read or write is made on: a null object has no
/// memory.
fn non_null<O: ObjectValue>(object: &O) -> Result<&Rooted, Error> {
    object
        .rooted()
        .map(|rooted| &**rooted)
        .ok_or_else(|| Error::Memory("the object is null".to_owned()))
}

/// Reads from `object` at its address, held in place for the read (see
/// [`access::with_address`]).
pub(crate) fn read<O: ObjectValue, T>(
    object: &O,
    read: impl FnOnce(usize) -> Result<T, Error>,
) -> Result<T, Error> {
    access::with_address(non_null(object)?, read)
}

/// Writes to `object` at its address, held in place for the write (see
/// [`access::with_address`]).
pub(crate) fn write<O: ObjectValue>(
    object: &O,
    write: impl FnOnce(usize) -> Result<(), Error>,
) -> Result<(), Error> {
    access::with_address(non_null(object)?, write)
}

/// Runs `use_address` with `object`'s address (0 for a null object), held
/// in place meanwhile: for a call that takes its object by address.
#[cfg(feature = "godot")]
pub(crate) fn with_address<O: ObjectValue, T>(
    object: &O,
    use_address: impl FnOnce(usize) -> Result<T, Error>,
) -> Result<T, Error> {
    match object.rooted() {
        Some(rooted) => access::with_address(rooted, use_address),
        None => use_address(0),
    }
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
            release::free_pending_here();
            // SAFETY: the script vouches that the address is null or that of
            // a live object the collector has not been able to move since
            // the script got it: a hook's argument inside that hook's
            // callback, or an address it read on this thread just now.
            unsafe { at_address(address) }
                .map_err(|error| RuntimeError::new(format!("from_address: {error}")))
        }))
    });

    // Materializes any managed `IEnumerable` (lazy iterators, LINQ chains,
    // dictionary views — whose layout pointer math cannot read) into a list
    // of its elements, walked inside the runtime.
    m.named_function("enumerate", &["obj"], |obj: O| -> Result<Vec<O>, Error> {
        let Some(rooted) = obj.rooted() else {
            return Ok(Vec::new());
        };
        release::free_pending_here();
        let elements = access::elements(rooted)?;
        Ok(elements.into_iter().map(O::from_rooted).collect())
    });

    // Prepares `enumerate` for a hook's thread, which can't prepare it for
    // itself: on CoreCLR that is what `warm_try_call` compiles, on Mono the
    // enumerator's methods are looked up.
    m.named_function("warm_enumerate", &[], || -> Result<(), Error> {
        let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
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
    .method("is_null", |o: &O| -> bool { o.rooted().is_none() })
    // Null-safe accessor: `Some(obj)` when the object is non-null, `None`
    // otherwise. Prefer this over returning a null sentinel so callers get
    // a compiler-checked `Option` instead of an easy-to-forget
    // `.is_null()` check.
    .method("non_null", |o: &O| -> Option<O> {
        o.rooted().is_some().then(|| o.clone())
    })
    // Whether two values are one managed object (or both null), however
    // each was come by.
    .named_method(
        "same_object",
        &["other"],
        |o: &O, other: O| -> Raise<bool> {
            Raise(
                access::same_object(o.rooted(), other.rooted())
                    .map_err(|error| RuntimeError::new(format!("same_object: {error}"))),
            )
        },
    )
    .named_method(
        "read_i64",
        &["offset"],
        |o: &O, offset: i64| -> Result<i64, Error> {
            read(o, |base| super::read_i64_at(base, offset))
        },
    )
    // Bare object via `Raise`, not `Result`: pointer-chasing reads a
    // reference that may legitimately be null (the caller checks
    // `.is_null()`) and chains (`x.deref(8).deref(16)`); only genuinely
    // unreadable memory is a fault worth raising, which the draw-error
    // handler reports with its span.
    .named_method("deref", &["offset"], |o: &O, offset: i64| -> Raise<O> {
        Raise(
            non_null(o)
                .and_then(|rooted| access::object_at_offset(rooted, offset))
                .map(O::from_rooted)
                .map_err(|error| RuntimeError::new(format!("deref: {error}"))),
        )
    })
    .named_method(
        "read_u8",
        &["offset"],
        |o: &O, offset: i64| -> Result<i64, Error> {
            read(o, |base| super::read_u8_at(base, offset))
        },
    )
    .named_method(
        "read_i32",
        &["offset"],
        |o: &O, offset: i64| -> Result<i64, Error> {
            read(o, |base| super::read_i32_at(base, offset))
        },
    )
    .named_method(
        "write_i32",
        &["offset", "value"],
        |o: &O, offset: i64, value: i64| -> Result<(), Error> {
            write(o, |base| super::write_i32_at(base, offset, value))
        },
    )
    .named_method(
        "write_i64",
        &["offset", "value"],
        |o: &O, offset: i64, value: i64| -> Result<(), Error> {
            write(o, |base| super::write_i64_at(base, offset, value))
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
            release::free_pending_here();
            access::write_object_at_offset(non_null(o)?, offset, other.rooted())
        },
    )
    .named_method(
        "write_u8",
        &["offset", "value"],
        |o: &O, offset: i64, value: i64| -> Result<(), Error> {
            write(o, |base| super::write_u8_at(base, offset, value))
        },
    )
    .method("read_string", |o: &O| -> Result<String, Error> {
        read(o, |base| {
            super::read_managed_string(base).map_err(Error::Memory)
        })
    })
    .named_method(
        "read_bytes",
        &["offset", "count"],
        |o: &O, offset: i64, count: i64| -> Result<Vec<u8>, Error> {
            read(o, |base| super::read_bytes_at(base, offset, count))
        },
    );
}
