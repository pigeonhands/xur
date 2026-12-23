//! JIT compilation events: a debugging view of what the JIT compiled and what
//! it left for the interpreter.
//!
//! The VM builds a [`JitEvent`] (resolving the function's name) and hands it to
//! the [`JitEmitter`], which forwards it to an optional sink installed once
//! before the run. Keeping the plumbing here means the VM only holds one field
//! and makes one call, rather than carrying the whole event machinery.

/// What the JIT decided for a function, recorded in a [`JitEvent`].
#[derive(Debug, Clone)]
pub enum JitOutcome {
    /// Compiled to native code; subsequent calls run native.
    Compiled,
    /// Left to the interpreter; `reason` says why it wasn't compiled.
    Fallback { reason: String },
}

/// A single JIT compilation event.
#[derive(Debug, Clone)]
pub struct JitEvent {
    /// The function's resolved path, e.g. `mymod::fib`.
    pub name: String,
    /// Its definition id as a raw number (stable within one run); `None` for a
    /// closure body, which has none.
    pub def: Option<u32>,
    /// What the JIT decided for it.
    pub outcome: JitOutcome,
    /// How long the compile attempt took for the whole group this function
    /// was compiled in: the functions compiled together share one time. For
    /// a compile on the calling thread, this is how long the call paused.
    pub group_compile_time: std::time::Duration,
}

/// A callback that receives [`JitEvent`]s as the JIT makes its decisions.
pub type JitEventSink = Box<dyn Fn(&JitEvent) + Send + Sync>;

/// Forwards [`JitEvent`]s to an optional sink. Lives on the [`Jit`](crate::Jit),
/// which the VM already guards, so it needs no sync of its own.
/// [`is_enabled`](Self::is_enabled) lets the JIT skip building events (and
/// resolving names) when nothing is listening.
#[derive(Default)]
pub struct JitEmitter {
    sink: Option<JitEventSink>,
}

impl JitEmitter {
    /// Installs the sink, replacing any previous one. Meant to be set once
    /// before the program runs.
    pub fn install(&mut self, sink: JitEventSink) {
        self.sink = Some(sink);
    }

    /// Whether a sink is installed. Callers skip event construction when not.
    pub fn is_enabled(&self) -> bool {
        self.sink.is_some()
    }

    /// Forwards `event` to the sink, if one is installed.
    pub fn emit(&self, event: &JitEvent) {
        if let Some(sink) = &self.sink {
            sink(event);
        }
    }
}
