//! Interned strings.
//!
//! Every distinct name is stored once in a global interner and referred to
//! by a small [`Symbol`] index, so names are `Copy` and cheap to compare and
//! hash. Interned strings are leaked: they live for the rest of the process.
//! That suits names, of which a program has a bounded set that it repeats;
//! text that is written once, such as the contents of string literals,
//! should not be interned.

use std::collections::HashMap;
use std::fmt;
use std::sync::{LazyLock, PoisonError, RwLock};

use strum::{AsRefStr, EnumIter, IntoEnumIterator};

use crate::Span;

/// The process-wide string table. It is created on first use already holding
/// every [`SpecialIdent`] (see [`Interner::new`]).
///
/// Reading a symbol's text is far more common than interning a new string,
/// and happens on every thread that compiles or runs a program, so readers
/// share the lock.
static INTERNER: LazyLock<RwLock<Interner>> = LazyLock::new(|| RwLock::new(Interner::new()));

/// Identifiers the compiler gives a special meaning. Unlike the parser's
/// keywords they lex as ordinary identifiers (`self` is a normal binding,
/// `Self` a normal path); this only gives them fixed, named symbols.
///
/// The interner is seeded with every variant, in declaration order, before any
/// other string is interned, so a variant's discriminant is the index of its
/// text. Add a variant by appending it with the next discriminant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, AsRefStr, EnumIter)]
#[repr(u32)]
pub enum SpecialIdent {
    /// `self`, the receiver parameter of a method.
    #[strum(serialize = "self")]
    SelfValue = 0,
    /// `Self`, the type an `impl` block is for.
    #[strum(serialize = "Self")]
    SelfType = 1,
}

impl SpecialIdent {
    /// This identifier's symbol: equal to `Symbol::intern(self.as_ref())`,
    /// without taking the interner lock.
    pub const fn symbol(self) -> Symbol {
        Symbol(self as u32)
    }
}

/// An interned string.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Symbol(u32);

impl Symbol {
    pub fn intern(string: &str) -> Self {
        // The interner is never left in an inconsistent state, so a panic
        // in another thread while holding the lock does not invalidate it.
        let known = INTERNER
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .symbols
            .get(string)
            .copied();
        known.unwrap_or_else(|| {
            INTERNER
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .intern(string)
        })
    }

    pub fn as_str(self) -> &'static str {
        INTERNER
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .strings[self.0 as usize]
    }

    /// The symbol's raw interned index. Pair with [`Symbol::from_u32`] to carry a
    /// symbol across an FFI boundary (e.g. the JIT) without re-interning.
    pub fn as_u32(self) -> u32 {
        self.0
    }

    /// Reconstructs a symbol from a raw index produced by [`Symbol::as_u32`].
    ///
    /// The index must be one a live `Symbol` returned from `as_u32` (every
    /// interned symbol's index stays valid for the process lifetime); any other
    /// value will mis-resolve or panic in [`Symbol::as_str`].
    pub fn from_u32(raw: u32) -> Self {
        Symbol(raw)
    }
}

impl fmt::Debug for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A name together with where it was written.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ident {
    pub name: Symbol,
    pub span: Span,
}

impl Ident {
    pub fn new(name: Symbol, span: Span) -> Self {
        Self { name, span }
    }

    /// The type name `Self` written at `span`, as in a method's `self: Self`.
    pub fn self_type(span: Span) -> Self {
        Self::new(SpecialIdent::SelfType.symbol(), span)
    }
}

impl fmt::Debug for Ident {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}@{:?}", self.name, self.span)
    }
}

impl fmt::Display for Ident {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.name, f)
    }
}

#[derive(Default)]
struct Interner {
    symbols: HashMap<&'static str, Symbol>,
    strings: Vec<&'static str>,
}

impl Interner {
    /// A table that already holds every [`SpecialIdent`], each at the index
    /// equal to its discriminant.
    fn new() -> Self {
        let mut interner = Self::default();
        for special in SpecialIdent::iter() {
            let symbol = interner.intern(special.as_ref());
            debug_assert_eq!(symbol, special.symbol(), "SpecialIdent out of order");
        }
        interner
    }

    fn intern(&mut self, string: &str) -> Symbol {
        if let Some(&symbol) = self.symbols.get(string) {
            return symbol;
        }
        let index = u32::try_from(self.strings.len()).expect("too many interned symbols");
        let symbol = Symbol(index);
        let string: &'static str = Box::leak(string.into());
        self.strings.push(string);
        self.symbols.insert(string, symbol);
        symbol
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn special_idents_have_their_seeded_symbols() {
        for special in SpecialIdent::iter() {
            assert_eq!(Symbol::intern(special.as_ref()), special.symbol());
            assert_eq!(special.symbol().as_str(), special.as_ref());
        }
    }

    #[test]
    fn interning_is_idempotent() {
        assert_eq!(Symbol::intern("foo"), Symbol::intern("foo"));
        assert_ne!(Symbol::intern("foo"), Symbol::intern("bar"));
    }

    #[test]
    fn threads_interning_the_same_strings_agree() {
        let names: Vec<String> = (0..200).map(|i| format!("shared_name_{i}")).collect();
        let per_thread: Vec<Vec<Symbol>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| names.iter().map(|name| Symbol::intern(name)).collect()))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for symbols in &per_thread {
            assert_eq!(symbols, &per_thread[0]);
        }
        for (symbol, name) in per_thread[0].iter().zip(&names) {
            assert_eq!(symbol.as_str(), name);
        }
    }

    #[test]
    fn round_trips() {
        assert_eq!(Symbol::intern("α_beta").as_str(), "α_beta");
    }

    #[test]
    fn formatting() {
        let ident = Ident::new(Symbol::intern("main"), Span::new(3, 7));
        assert_eq!(ident.to_string(), "main");
        assert_eq!(format!("{ident:?}"), r#""main"@3..7"#);
    }
}
