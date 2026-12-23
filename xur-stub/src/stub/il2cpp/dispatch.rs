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

use std::sync::Once;

use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{RunResult, Value};

use crate::stub::il2cpp::started;
use crate::stub::main_thread::{self, MainThread};
use crate::stub::queue_watch;

/// What runs the queue, for a script whose closures nothing runs.
const RUN_BY: &str = "It runs when the game reads UnityEngine.Time.frameCount, which \
    a game that is loading, or never does, leaves waiting; and in each frame of the egui \
    overlay.";

/// Unity's main thread, which runs the queue once a frame.
struct UnityMainThread;

impl MainThread for UnityMainThread {
    const ENGINE: &'static str = "il2cpp";
    type Error = String;

    fn watch() {
        static WATCHED: Once = Once::new();
        WATCHED.call_once(|| {
            let queue = hao_il2cpp_unity::dispatch::main_thread_queue();
            queue_watch::watch(queue, Self::ENGINE, RUN_BY);
        });
    }

    fn queue(job: impl FnOnce() + Send + 'static) -> Result<(), Self::Error> {
        // The first closure looks the per-frame method to hook up.
        started::runtime()?;
        hao_il2cpp_unity::dispatch::queue(job).map_err(|error| error.to_string())
    }

    fn call(
        job: impl FnOnce() -> RunResult<Value> + Send + 'static,
    ) -> Result<RunResult<Value>, Self::Error> {
        started::runtime()?;
        hao_il2cpp_unity::dispatch::call(job).map_err(|error| error.to_string())
    }
}

/// Runs `job` on Unity's main thread and waits for its result.
pub(super) fn call(job: impl FnOnce() -> RunResult<Value> + Send + 'static) -> RunResult<Value> {
    main_thread::call::<UnityMainThread>(job)
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    main_thread::register::<UnityMainThread>(m);
}
