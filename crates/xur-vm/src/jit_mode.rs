//! When a [`Vm`](crate::Vm) compiles functions, and the compiler it does so
//! with.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// When a [`Vm`](crate::Vm) compiles the functions it runs. Set with
/// [`Vm::set_jit_mode`](crate::Vm::set_jit_mode), before the program runs: a
/// function the VM has already decided on keeps that decision.
///
/// A VM starts in `Adaptive` mode with a threshold of 100 calls, or in
/// `ExplicitOnly` mode when the program's entry file has
/// `#![disable_auto_jit]` or the environment has `XUR_JIT=off`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum JitMode {
    /// Nothing is compiled, whatever a function's `#[jit]` attribute says.
    Off,
    /// Only functions marked `#[jit(always)]` or `#[jit(eager)]` are.
    ExplicitOnly,
    /// Those, and any other function or closure once it has been called
    /// `call_threshold` times (`#[jit(never)]` excepted). A function is also
    /// compiled once its loops have gone round about 64 times for each of
    /// those calls (6400 times at the default threshold; the rounds are
    /// counted roughly, 1024 at a time). The loop that is running then
    /// carries on in compiled code of its own, reported as a function named
    /// after the one it is in (`main::loop#0`), and the next call compiles
    /// the function.
    Adaptive { call_threshold: u32 },
}

impl JitMode {
    /// The calls after which an unmarked function is compiled by default.
    pub const DEFAULT_CALL_THRESHOLD: u32 = 100;
}

/// A VM's [`JitMode`], readable without a lock from the call path.
pub(crate) struct JitSwitches {
    off: AtomicBool,
    adaptive: AtomicBool,
    call_threshold: AtomicU32,
    /// Why this VM never compiles, if it cannot: no mode turns it on.
    never: Option<&'static str>,
}

impl JitSwitches {
    /// Switches in `mode`; `never` is why the VM cannot compile at all.
    pub(crate) fn new(mode: JitMode, never: Option<&'static str>) -> Self {
        let switches = Self {
            off: AtomicBool::new(false),
            adaptive: AtomicBool::new(false),
            call_threshold: AtomicU32::new(JitMode::DEFAULT_CALL_THRESHOLD),
            never,
        };
        switches.set(mode);
        switches
    }

    pub(crate) fn set(&self, mode: JitMode) {
        let (off, adaptive, call_threshold) = match mode {
            JitMode::Off => (true, false, None),
            JitMode::ExplicitOnly => (false, false, None),
            JitMode::Adaptive { call_threshold } => (false, true, Some(call_threshold.max(1))),
        };
        self.off
            .store(off || self.never.is_some(), Ordering::Relaxed);
        self.adaptive.store(adaptive, Ordering::Relaxed);
        if let Some(call_threshold) = call_threshold {
            self.call_threshold.store(call_threshold, Ordering::Relaxed);
        }
    }

    /// Why this VM never compiles, if it cannot.
    pub(crate) fn never(&self) -> Option<&'static str> {
        self.never
    }

    /// Whether nothing is compiled.
    #[inline]
    pub(crate) fn is_off(&self) -> bool {
        self.off.load(Ordering::Relaxed)
    }

    /// Whether unmarked functions are compiled once hot.
    #[inline]
    pub(crate) fn is_adaptive(&self) -> bool {
        !self.is_off() && self.adaptive.load(Ordering::Relaxed)
    }

    /// The calls after which an unmarked function is hot.
    #[inline]
    pub(crate) fn call_threshold(&self) -> u32 {
        self.call_threshold.load(Ordering::Relaxed)
    }
}

/// A VM's compiler, built the first time something is to be compiled: a VM
/// that compiles nothing never pays for one.
pub(crate) struct LazyJit {
    state: Mutex<JitState>,
}

enum JitState {
    /// Not asked for yet; holds the event sink to install when it is.
    NotBuilt(Option<xur_jit::JitEventSink>),
    Ready(Box<xur_jit::Jit>),
    /// It could not be built on this machine, and why.
    Failed(String),
}

impl Drop for LazyJit {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let JitState::Ready(jit) = std::mem::replace(state, JitState::NotBuilt(None)) {
            // SAFETY: the compiler is dropped with the VM's shared state,
            // which every interpreter of the VM borrows: none is running, so
            // no compiled function is, and the tables holding their entries
            // are that state's too, so no entry is called again.
            unsafe { jit.free() };
        }
    }
}

impl LazyJit {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(JitState::NotBuilt(None)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, JitState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `compile` with the compiler, building it first if need be;
    /// `Err` says why there is none.
    pub(crate) fn with<R>(
        &self,
        compile: impl FnOnce(&mut xur_jit::Jit) -> R,
    ) -> Result<R, String> {
        let mut state = self.lock();
        if let JitState::NotBuilt(sink) = &mut *state {
            let sink = sink.take();
            let mut options = xur_jit::JitOptions::default();
            options.interp_layout = Some(crate::interp::jit_abi::interp_layout());
            let built = xur_jit::Jit::with_options(
                &crate::interp::jit_abi::symbols(),
                xur_jit::ValueLayout::of::<
                    xur_runtime::Value,
                    xur_runtime::RunResult<xur_runtime::Value>,
                >(),
                options,
            );
            *state = match built {
                Ok(mut jit) => {
                    if let Some(sink) = sink {
                        jit.set_jit_events(sink);
                    }
                    JitState::Ready(Box::new(jit))
                }
                Err(error) => JitState::Failed(error.to_string()),
            };
        }
        match &mut *state {
            JitState::Ready(jit) => Ok(compile(jit)),
            JitState::Failed(why) => Err(why.clone()),
            JitState::NotBuilt(_) => unreachable!("built just above"),
        }
    }

    /// How much memory the compiler holds for what it compiled, if it has
    /// been built.
    #[cfg(test)]
    pub(crate) fn memory_use(&self) -> Option<xur_jit::MemoryUse> {
        match &*self.lock() {
            JitState::Ready(jit) => Some(jit.memory_use()),
            JitState::NotBuilt(_) | JitState::Failed(_) => None,
        }
    }

    /// Installs `sink` for the compiler's events, now or when it is built.
    pub(crate) fn set_events(&self, sink: xur_jit::JitEventSink) {
        match &mut *self.lock() {
            JitState::NotBuilt(waiting) => *waiting = Some(sink),
            JitState::Ready(jit) => jit.set_jit_events(sink),
            JitState::Failed(_) => {}
        }
    }
}
