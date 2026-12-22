//! Analysing each function once while a group is compiled.
//!
//! Compiling a group analyses its members, and typing a call to a function
//! written without `-> T` analyses the callee too, which does the same for
//! its own callees. Without a memory of what was analysed, a function reached
//! along several call paths is analysed once per path: two functions that
//! each call two more, and so on down, cost twice as much per level.
//!
//! A [`Session`] is that memory, for the thread compiling: while one is open,
//! [`analyze_function`] keeps the analysis of each function it is asked for
//! and hands it back the next time. One is opened for each group and closed
//! with it, since what it keeps holds only for one view of the program (a
//! [`FnSource`](crate::FnSource)).
//!
//! An analysis is kept only when it is the same wherever it is asked for. One
//! made while a function it leads back to was still being analysed was cut
//! short at that function (see `call_types`), so it depends on where it was
//! asked from: [`note_cut`] marks those, and they are made again each time.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use xur_bytecode::Function;

use super::{Analysis, analyze};
use crate::FnSource;
use crate::reject::Reject;

/// A function as it is compiled, and what analysing it said.
#[derive(Clone)]
pub(crate) struct Analyzed {
    /// The function as the [`FnSource`] gave it.
    pub(crate) body: Arc<Function>,
    /// The function as analysed (see [`crate::devirtualize::prepare`]).
    pub(crate) function: Arc<Function>,
    pub(crate) analysis: Result<Arc<Analysis>, Reject>,
}

#[derive(Default)]
struct Kept {
    by_def: HashMap<u32, Analyzed>,
    /// How many analyses were cut short at a function being analysed.
    cuts: u64,
}

thread_local! {
    /// What the open session of this thread keeps; `None` with none open.
    static KEPT: RefCell<Option<Kept>> = const { RefCell::new(None) };
    /// How many analyses this thread has run, for tests to count.
    #[cfg(test)]
    pub(crate) static ANALYSES_RUN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Keeps analyses for the thread while it lives (see the module docs).
pub(crate) struct Session {
    /// Whether this is the session that opened, rather than one begun while
    /// another was open, which shares the first's memory.
    opened: bool,
}

impl Session {
    pub(crate) fn begin() -> Self {
        let opened = KEPT.with(|kept| {
            let mut kept = kept.borrow_mut();
            let opened = kept.is_none();
            if opened {
                *kept = Some(Kept::default());
            }
            opened
        });
        Self { opened }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.opened {
            KEPT.with(|kept| *kept.borrow_mut() = None);
        }
    }
}

/// Records that an analysis was cut short at a function still being
/// analysed, so the analyses under way are not kept.
pub(super) fn note_cut() {
    KEPT.with(|kept| {
        if let Some(kept) = kept.borrow_mut().as_mut() {
            kept.cuts += 1;
        }
    });
}

fn cuts() -> u64 {
    KEPT.with(|kept| kept.borrow().as_ref().map_or(0, |kept| kept.cuts))
}

/// The kept analysis of the function `def`, if it is of `body`.
pub(super) fn kept(def: u32, body: &Arc<Function>) -> Option<Analyzed> {
    KEPT.with(|kept| {
        kept.borrow()
            .as_ref()?
            .by_def
            .get(&def)
            .filter(|analyzed| Arc::ptr_eq(&analyzed.body, body))
            .cloned()
    })
}

/// Analyses `body`, the function `def` as `source` gives it, with no more
/// known of its inputs than their declared types; or hands back the analysis
/// the open session kept.
pub(crate) fn analyze_function(def: u32, body: &Arc<Function>, source: &dyn FnSource) -> Analyzed {
    if let Some(analyzed) = kept(def, body) {
        return analyzed;
    }
    let cuts_before = cuts();
    let function = crate::devirtualize::prepare(Arc::clone(body), source, &[]);
    let analysis = analyze(&function, source).map(Arc::new);
    let analyzed = Analyzed {
        body: Arc::clone(body),
        function,
        analysis,
    };
    if cuts() == cuts_before {
        KEPT.with(|kept| {
            if let Some(kept) = kept.borrow_mut().as_mut() {
                kept.by_def.insert(def, analyzed.clone());
            }
        });
    }
    analyzed
}
