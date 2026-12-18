//! Main-thread dispatch: run script closures on Unity's main thread.
//!
//! `Method.invoke_on_main` sends one call to the main thread and waits for the
//! next frame's pump, so a loop of them pays one round trip per call.
//! `dispatch_call(|| ...)` sends the whole closure instead: everything in it
//! runs on the main thread in one go, and `invoke_on_main` calls made inside it
//! run inline (on the main thread `dispatch::call` doesn't queue).
//!
//! ```text
//! il2cpp::dispatch_call(|| {
//!     for i in 0..100 { add_weapon.invoke_on_main(inventory, data); }
//! });
//! ```

use xur_runtime::marshal::{Dyn, Raise, XurFn, desc};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{RunResult, RuntimeError};

/// Queues `callback` to run on Unity's main thread and returns at once. An
/// error the callback raises is logged.
fn dispatch(callback: XurFn<fn()>) -> Raise<()> {
    hao_il2cpp_unity::dispatch::queue(move || {
        if let Err(e) = callback.call() {
            tracing::error!("il2cpp dispatch callback error: {}", e.message());
        }
    })
    .map_err(|e| RuntimeError::new(e.to_string()))
    .into()
}

/// Runs `callback` on Unity's main thread, waits for it, and returns its result.
fn dispatch_call(callback: XurFn<fn() -> Dyn<desc::T>>) -> Raise<Dyn<desc::T>> {
    let result: RunResult<_> =
        hao_il2cpp_unity::dispatch::call(move || callback.call().map(|value| value.0))
            .map_err(|e| RuntimeError::new(e.to_string()))
            .and_then(|result| result);
    result.map(Dyn::new).into()
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.named_function("dispatch", &["callback"], dispatch);
    m.named_function("dispatch_call", &["callback"], dispatch_call);
}
