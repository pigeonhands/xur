//! Main-thread dispatch — queue or synchronously call closures on the game thread.

use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{RunResult, Value};

use crate::stub::main_thread::{self, MainThread};
use crate::stub::queue_watch::QueueWatch;

/// Godot's main thread, which runs the queue once a frame.
struct GodotMainThread;

impl MainThread for GodotMainThread {
    const ENGINE: &'static str = "godot";
    type Error = hao_runtime::Error;

    fn watch() -> &'static QueueWatch {
        static WATCH: QueueWatch = QueueWatch::new(
            "godot",
            "It runs from the method hook_scene_tree() or intercept_process() put the per-frame \
             pump in: has the game called that method, and did the log say the pump ran its first \
             frame?",
        );
        &WATCH
    }

    fn queue(job: impl FnOnce() + Send + 'static) -> Result<(), Self::Error> {
        hao_godot::dispatch::queue(job)
    }

    fn call(
        job: impl FnOnce() -> RunResult<Value> + Send + 'static,
    ) -> Result<RunResult<Value>, Self::Error> {
        hao_godot::dispatch::call(job)
    }
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    main_thread::register::<GodotMainThread>(m);
}
