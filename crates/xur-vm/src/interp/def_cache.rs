//! A small per-interpreter cache keyed by definition.
//!
//! Hot calls look up a callee's lowered code and its decorated value on every
//! call. A one-entry cache hits only while one function is called over and
//! over; a loop calling `add`, then `twice`, then `norm` missed every time and
//! paid for a shared lock and a hash lookup. This cache has a few slots, chosen
//! by the definition's index, so a handful of alternating callees all stay hot.

use xur_resolve::DefId;

/// How many definitions the cache holds; a power of two.
const SLOTS: usize = 16;

/// A direct-mapped cache from a definition to a `T`: each definition has one
/// slot, which a later definition sharing it replaces.
pub(super) struct DefCache<T> {
    slots: [Option<(DefId, T)>; SLOTS],
}

impl<T> DefCache<T> {
    pub(super) fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| None),
        }
    }

    /// The value cached for `def`, if its slot holds it.
    pub(super) fn get(&self, def: DefId) -> Option<&T> {
        match &self.slots[slot(def)] {
            Some((cached, value)) if *cached == def => Some(value),
            _ => None,
        }
    }

    /// Caches `value` for `def`, replacing whatever shared its slot.
    pub(super) fn insert(&mut self, def: DefId, value: T) {
        self.slots[slot(def)] = Some((def, value));
    }
}

fn slot(def: DefId) -> usize {
    def.as_u32() as usize & (SLOTS - 1)
}
