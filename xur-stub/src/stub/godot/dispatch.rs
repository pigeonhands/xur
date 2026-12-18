//! Main-thread dispatch — queue or synchronously call closures on the game thread.

use xur_runtime::marshal::{Dyn, Raise, XurFn, desc};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{RunResult, RuntimeError};

/// Queues `callback` to run on Godot's main thread and returns at once. An
/// error the callback raises is logged.
fn dispatch(callback: XurFn<fn()>) -> Raise<()> {
    hao_godot::dispatch::queue(move || {
        if let Err(e) = callback.call() {
            tracing::error!("godot dispatch callback error: {}", e.message());
        }
    })
    .map_err(|e| RuntimeError::new(e.to_string()))
    .into()
}

/// Runs `callback` on Godot's main thread, waits for it, and returns its result.
fn dispatch_call(callback: XurFn<fn() -> Dyn<desc::T>>) -> Raise<Dyn<desc::T>> {
    let result: RunResult<_> =
        hao_godot::dispatch::call(move || callback.call().map(|value| value.0))
            .map_err(|e| RuntimeError::new(e.to_string()))
            .and_then(|result| result);
    result.map(Dyn::new).into()
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.named_function("dispatch", &["callback"], dispatch);
    m.named_function("dispatch_call", &["callback"], dispatch_call);
}
