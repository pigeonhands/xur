//! Raw pointers.

use std::cmp::Ordering;

use xur_resolve::{DefId, PrimTy};

/// A raw pointer: an address, and what is known of the value there. Two
/// pointers to the same address are equal whatever each points at.
#[derive(Debug, Clone, Copy)]
pub struct Pointer {
    pub address: u64,
    pub pointee: Pointee,
}

/// What a [`Pointer`] points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pointee {
    /// Not known: only the address can be used.
    #[default]
    Unknown,
    Prim(PrimTy),
    /// A struct defined in Xur.
    Struct(DefId),
    /// Another pointer, itself to something unknown.
    Pointer,
}

impl Pointer {
    /// The pointer to `address`, with nothing known of what is there.
    pub fn untyped(address: u64) -> Self {
        Self {
            address,
            pointee: Pointee::Unknown,
        }
    }

    /// This pointer moved to `address`, still to the same type.
    pub fn at(self, address: u64) -> Self {
        Self { address, ..self }
    }
}

impl PartialEq for Pointer {
    fn eq(&self, other: &Self) -> bool {
        self.address == other.address
    }
}

impl Eq for Pointer {}

impl PartialOrd for Pointer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Pointer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.address.cmp(&other.address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointers_compare_by_address() {
        let typed = Pointer {
            address: 16,
            pointee: Pointee::Pointer,
        };
        assert_eq!(typed, Pointer::untyped(16));
        assert!(typed < Pointer::untyped(17));
        assert_eq!(typed.at(8).pointee, Pointee::Pointer);
    }
}
