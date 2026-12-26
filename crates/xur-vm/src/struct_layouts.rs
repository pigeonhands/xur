//! How each struct is laid out in memory, worked out once.
//!
//! A layout follows from the struct's definition alone, like the facts in
//! [`crate::ctor_facts`], and takes reading its attributes to work out. The
//! program's layouts are kept here for everything that asks: a pointer being
//! followed, the JIT, and native functions such as `mem::size_of`. That one
//! is here doesn't mean the program may reach memory.

use std::collections::HashMap;
use std::sync::RwLock;

use xur_resolve::DefId;
use xur_runtime::layout::Layout;
use xur_runtime::{Context, RunResult};

use crate::Shared;

/// The layouts worked out so far, by struct or variant.
#[derive(Default)]
pub(crate) struct StructLayouts {
    layouts: RwLock<HashMap<DefId, Layout>>,
    /// How many times one was worked out.
    #[cfg(test)]
    pub(crate) computed: std::sync::atomic::AtomicUsize,
}

impl Shared {
    /// The layout of the struct or variant `def`. `cx` is an interpreter of
    /// this program.
    pub(crate) fn struct_layout(&self, cx: &dyn Context, def: DefId) -> RunResult<Layout> {
        let StructLayouts { layouts, .. } = &self.struct_layouts;
        if let Some(layout) = crate::read(layouts).get(&def) {
            return Ok(layout.clone());
        }
        // Not while holding the lock: it takes the program's own.
        let layout = Layout::of_struct(cx, def)?;
        #[cfg(test)]
        self.struct_layouts
            .computed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(crate::write(layouts).entry(def).or_insert(layout).clone())
    }
}
