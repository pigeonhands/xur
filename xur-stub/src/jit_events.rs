//! Logs the JIT's decisions for each script to the stub log.
//!
//! With the `jit` feature, every function the JIT compiles (or leaves to the
//! interpreter, and why) is written through [`log`](crate::log), tagged with the
//! script it belongs to — the stub's counterpart of `xur run --jit-events`.
//! Without the feature this is a no-op.

use std::path::Path;

use xur_vm::Vm;

/// Subscribes `vm`'s JIT events, logging each one against `script`.
#[cfg(feature = "jit")]
pub(crate) fn install(vm: &Vm, script: &Path) {
    use xur_vm::{JitEvent, JitOutcome};

    let script = script.display().to_string();
    vm.set_jit_events(Box::new(move |event: &JitEvent| match &event.outcome {
        JitOutcome::Compiled => crate::log(format_args!(
            "{script}: jit: compiled {} (group took {:.2?})",
            event.name, event.group_compile_time
        )),
        JitOutcome::Fallback { reason } => crate::log(format_args!(
            "{script}: jit: {} stays interpreted: {reason}",
            event.name
        )),
    }));
}

#[cfg(not(feature = "jit"))]
pub(crate) fn install(_vm: &Vm, _script: &Path) {}
