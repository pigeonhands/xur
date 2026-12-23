//! Per-interpreter caches for runtime dispatch.
//!
//! `receiver.method(args)` finds its target from the receiver's type each time
//! it runs. Resolving that from scratch means string lookups in the native
//! registry and scope lookups in the program, each behind a shared lock. The
//! answer only depends on the receiver's type and the method's name, so each
//! interpreter remembers it in a [`MethodCache`] keyed by
//! `(`[`TypeKey`]`, `[`Symbol`]`)`: after the first call, dispatch is one
//! lock-free probe on two small integers.
//!
//! The cache is dropped whenever the registry or the program changes (an
//! import, a REPL line, a lazily-expanded native module), which the two
//! epochs in [`Epochs`] detect.
//!
//! [`NativeFns`] does the same for the `NativeFnId` → function table, whose
//! entries never change once added.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use xur_resolve::{DefId, NativeFnId, NativeTypeId};
use xur_runtime::registry::NativeFn;
use xur_runtime::{BuiltinType, Registry, Value};
use xur_span::Symbol;

/// What a method name is looked up against: the part of a receiver's type
/// that decides which function `receiver.name(..)` runs.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TypeKey {
    /// A struct or enum variant defined in Xur, by its constructor.
    Ctor(DefId),
    /// A registered Rust type, held as an object or as a Rust enum.
    Native(NativeTypeId),
    /// A record, and the registered type it was reflected from, if any.
    Record(Option<NativeTypeId>),
    /// Any other built-in value: `list`, `str`, `int`, ...
    Builtin(BuiltinType),
    /// A module, whose "methods" are the functions it defines.
    Module(DefId),
}

impl TypeKey {
    /// The key for a receiver whose methods come from its type, or `None`
    /// for one that has none or is a module (whose functions are cached
    /// under [`TypeKey::Module`] by the code that calls them).
    pub(crate) fn of(receiver: &Value) -> Option<Self> {
        Some(match receiver {
            Value::Adt(adt) => Self::Ctor(adt.ctor),
            Value::Native(object) => Self::Native(object.ty),
            Value::NativeEnum(ne) => Self::Native(ne.object.ty),
            Value::Record(record) => Self::Record(record.ty),
            Value::Module(_) => return None,
            other => Self::Builtin(other.builtin_type()?),
        })
    }
}

/// The function a method call resolved to.
#[derive(Clone, Copy)]
pub(crate) enum Callee {
    Fn(DefId),
    Native(NativeFnId),
}

impl Callee {
    pub(crate) fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Fn(def) => Some(Self::Fn(*def)),
            Value::NativeFn(id) => Some(Self::Native(*id)),
            _ => None,
        }
    }

    pub(crate) fn to_value(self) -> Value {
        match self {
            Self::Fn(def) => Value::Fn(def),
            Self::Native(id) => Value::NativeFn(id),
        }
    }
}

/// The registry's and the program's change counters when a cache was filled.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Epochs {
    pub(crate) registry: u64,
    pub(crate) program: u64,
}

/// Resolved methods by receiver type and method name, valid for one pair of
/// [`Epochs`].
#[derive(Default)]
pub(crate) struct MethodCache {
    epochs: Epochs,
    entries: HashMap<(TypeKey, Symbol), Callee, BuildHasherDefault<WordHasher>>,
}

impl MethodCache {
    /// The cached target of `name` on `key`, if `current` still matches the
    /// epochs the cache was filled at. A mismatch empties the cache.
    #[inline]
    pub(crate) fn get(&mut self, current: Epochs, key: TypeKey, name: Symbol) -> Option<Callee> {
        if self.epochs != current {
            self.entries.clear();
            self.epochs = current;
            return None;
        }
        self.entries.get(&(key, name)).copied()
    }

    pub(crate) fn insert(&mut self, key: TypeKey, name: Symbol, callee: Callee) {
        self.entries.insert((key, name), callee);
    }
}

/// Native functions by id, fetched from the registry once each.
///
/// Registered functions are never replaced or removed, so an entry stays
/// valid for the life of the registry and needs no invalidation.
#[derive(Default)]
pub(crate) struct NativeFns {
    fns: Vec<Option<Arc<NativeFn>>>,
}

impl NativeFns {
    /// Takes the function `id` out, to call it without counting a reference
    /// while the interpreter it is kept in is borrowed by the call. Give it
    /// back with [`put_back`](Self::put_back); a call of the same function
    /// from inside this one fetches it from the registry again.
    #[inline]
    pub(crate) fn take(&mut self, registry: &Registry, id: NativeFnId) -> Arc<NativeFn> {
        match self.fns.get_mut(id.0 as usize).and_then(Option::take) {
            Some(function) => function,
            None => registry.function(id),
        }
    }

    /// Keeps the function `id`, for the next [`take`](Self::take).
    #[inline]
    pub(crate) fn put_back(&mut self, id: NativeFnId, function: Arc<NativeFn>) {
        let index = id.0 as usize;
        if self.fns.len() <= index {
            self.fns.resize(index + 1, None);
        }
        self.fns[index] = Some(function);
    }
}

/// A hasher for keys made of a few small integers (ids, enum tags), which
/// need mixing, not collision resistance against chosen input.
#[derive(Default)]
pub(crate) struct WordHasher(u64);

impl WordHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for WordHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.add(u64::from(byte));
        }
    }

    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.add(u64::from(n));
    }

    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.add(u64::from(n));
    }

    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }

    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    #[inline]
    fn write_isize(&mut self, n: isize) {
        self.add(n as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn epochs(registry: u64, program: u64) -> Epochs {
        Epochs { registry, program }
    }

    #[test]
    fn entries_are_kept_while_the_epochs_are_unchanged() {
        let mut cache = MethodCache::default();
        let key = TypeKey::Builtin(BuiltinType::List);
        let name = Symbol::intern("len");
        assert!(cache.get(epochs(0, 0), key, name).is_none());
        cache.insert(key, name, Callee::Native(NativeFnId(7)));
        assert!(matches!(
            cache.get(epochs(0, 0), key, name),
            Some(Callee::Native(NativeFnId(7)))
        ));
        let other = TypeKey::Builtin(BuiltinType::Str);
        assert!(cache.get(epochs(0, 0), other, name).is_none());
    }

    #[test]
    fn a_registry_or_program_change_empties_the_cache() {
        let mut cache = MethodCache::default();
        let key = TypeKey::Builtin(BuiltinType::List);
        let name = Symbol::intern("len");
        cache.get(epochs(0, 0), key, name);
        cache.insert(key, name, Callee::Native(NativeFnId(7)));
        assert!(cache.get(epochs(1, 0), key, name).is_none());

        cache.insert(key, name, Callee::Native(NativeFnId(7)));
        assert!(cache.get(epochs(1, 1), key, name).is_none());
        // Refilled at the new epochs, it hits again.
        cache.insert(key, name, Callee::Native(NativeFnId(8)));
        assert!(matches!(
            cache.get(epochs(1, 1), key, name),
            Some(Callee::Native(NativeFnId(8)))
        ));
    }
}
