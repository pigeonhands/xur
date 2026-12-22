//! The managed-object script type both managed frontends register
//! (`coreclr::ManagedObject`, `mono::Object`): an object's address, and
//! reads and writes at offsets from it.

use facet::Facet;
use xur_runtime::registry::{ModuleBuilder, TypeBuilder};
use xur_runtime::{Raise, RuntimeError};

use super::{Error, ObjAddr, RUNTIME};

/// What a frontend's object type needs to be registered here.
pub(crate) trait ManagedObjectValue:
    ObjAddr + Facet<'static> + Clone + Send + Sync + 'static
{
}

impl<O: ObjAddr + Facet<'static> + Clone + Send + Sync + 'static> ManagedObjectValue for O {}

/// Registers the module functions that make objects: `null`,
/// `from_address`, `enumerate` and `warm_enumerate`.
pub(crate) fn register_object_functions<O: ManagedObjectValue>(m: &mut ModuleBuilder<'_>) {
    m.function("null", || -> O { O::at(0) });

    m.named_function("from_address", &["addr"], |addr: i64| -> Raise<O> {
        Raise(
            usize::try_from(addr)
                .map(O::at)
                .map_err(|_| RuntimeError::new(format!("{addr} is not an address"))),
        )
    });

    // Materializes any managed `IEnumerable` (lazy iterators, LINQ chains,
    // dictionary views — whose layout pointer math cannot read) into a list
    // of its elements. On CoreCLR it must run on the cooperative (game)
    // thread, and the runtime must have warmed its helper off that thread
    // first (see `warm_enumerate`).
    m.named_function("enumerate", &["obj"], |obj: O| -> Result<Vec<O>, Error> {
        if obj.addr() == 0 {
            return Ok(Vec::new());
        }
        let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
        // SAFETY: the script vouches that `obj` is a live managed
        // object implementing `IEnumerable`; null was handled above.
        let items = unsafe { rt.enumerate(obj.addr()) }.map_err(|e| Error::Clr(e.to_string()))?;
        Ok(items.into_iter().map(O::at).collect())
    });

    // JIT-compiles and caches the enumerate helper. Call once off the game
    // thread (at init) before any `enumerate` call on the game thread.
    m.named_function("warm_enumerate", &[], || -> Result<(), Error> {
        let rt = RUNTIME.get().ok_or(Error::NotInitialized)?;
        rt.warm_enumerate().map_err(|e| Error::Clr(e.to_string()))
    });
}

/// Registers the methods every frontend's object has: `address`, `is_null`,
/// `non_null`, the reads and writes at an offset, `read_string` and
/// `read_bytes`.
pub(crate) fn register_object<O: ManagedObjectValue>(ty: &mut TypeBuilder<'_, O>) {
    ty.method("address", |o: &O| -> i64 { o.addr() as i64 })
        .method("is_null", |o: &O| -> bool { o.addr() == 0 })
        // Null-safe accessor: `Some(obj)` when the pointer is non-null, `None`
        // otherwise. Prefer this over returning a null sentinel so callers get
        // a compiler-checked `Option` instead of an easy-to-forget
        // `.is_null()` check.
        .method("non_null", |o: &O| -> Option<O> {
            if o.addr() == 0 { None } else { Some(*o) }
        })
        .named_method(
            "read_i64",
            &["offset"],
            |o: &O, offset: i64| -> Result<i64, Error> { super::read_i64_at(o.addr(), offset) },
        )
        // Bare object via `Raise`, not `Result`: pointer-chasing reads a
        // pointer that may legitimately be null (the caller checks
        // `.is_null()`) and chains (`x.deref(8).deref(16)`); only genuinely
        // unreadable memory is a fault worth raising, which the draw-error
        // handler reports with its span.
        .named_method("deref", &["offset"], |o: &O, offset: i64| -> Raise<O> {
            Raise(super::deref_at(o.addr(), offset).map(O::at))
        })
        .named_method(
            "read_u8",
            &["offset"],
            |o: &O, offset: i64| -> Result<i64, Error> { super::read_u8_at(o.addr(), offset) },
        )
        .named_method(
            "read_i32",
            &["offset"],
            |o: &O, offset: i64| -> Result<i64, Error> { super::read_i32_at(o.addr(), offset) },
        )
        .named_method(
            "write_i32",
            &["offset", "value"],
            |o: &O, offset: i64, value: i64| -> Result<(), Error> {
                super::write_i32_at(o.addr(), offset, value)
            },
        )
        .method("read_string", |o: &O| -> Result<String, Error> {
            super::read_managed_string(o.addr()).map_err(Error::Memory)
        })
        .named_method(
            "read_bytes",
            &["offset", "count"],
            |o: &O, offset: i64, count: i64| -> Result<Vec<u8>, Error> {
                super::read_bytes_at(o.addr(), offset, count)
            },
        );
}
