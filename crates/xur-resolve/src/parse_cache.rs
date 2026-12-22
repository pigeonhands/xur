//! Reusing parsed syntax trees between programs.

use std::sync::{Arc, Mutex, PoisonError};

use xur_ast::{Module, NodeIdGen};
use xur_errors::Diag;

/// Syntax trees that programs loaded one after another have in common.
///
/// Every program starts with the prelude, and a tool that reloads a program
/// on each edit parses the same prelude each time. Loading with
/// [`Program::load_with_cache`](crate::Program::load_with_cache) parses it
/// once: later programs given the same prelude text share its tree.
///
/// Only the prelude is kept. It is always the first file of a program, so
/// its positions and node ids are the same in each; any other file's depend
/// on what was loaded before it.
#[derive(Debug, Default)]
pub struct ParseCache {
    prelude: Mutex<Option<Arc<ParsedPrelude>>>,
}

/// A prelude as parsed at the start of a program.
#[derive(Debug)]
pub(crate) struct ParsedPrelude {
    /// The text that was parsed; the tree is for exactly this text.
    pub source: String,
    pub ast: Arc<Module>,
    /// The generator as parsing left it, for the next file to number on
    /// from.
    pub node_ids: NodeIdGen,
    /// What was wrong with the text, reported by each program that uses it.
    pub diags: Vec<Diag>,
}

impl ParseCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The parsed prelude, if it was parsed from `source`.
    pub(crate) fn prelude(&self, source: &str) -> Option<Arc<ParsedPrelude>> {
        let cached = self.prelude.lock().unwrap_or_else(PoisonError::into_inner);
        cached.as_ref().filter(|p| p.source == source).cloned()
    }

    /// Keeps `parsed` for programs loaded later, in place of any other.
    pub(crate) fn set_prelude(&self, parsed: ParsedPrelude) {
        let mut cached = self.prelude.lock().unwrap_or_else(PoisonError::into_inner);
        *cached = Some(Arc::new(parsed));
    }
}
