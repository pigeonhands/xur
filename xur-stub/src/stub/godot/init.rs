//! CLR initialization — waits for Godot to load CoreCLR, then attaches.

use xur_runtime::registry::ModuleBuilder;

use super::GodotError;
use crate::stub::coreclr::{CoreClrRuntime, RUNTIME};

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.named_function(
        "init",
        &["major"],
        |major: i64| -> Result<CoreClrRuntime, GodotError> {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let major = u16::try_from(major)
                .map_err(|_| GodotError::Failed(format!("{major} is not a .NET major version")))?;
            hao_godot::on_clr_init(move |host| {
                tracing::info!("godot: attaching to CoreCLR (major={major})");
                let result = host.attach(major);
                match &result {
                    Ok(_) => tracing::info!("godot: CoreCLR attach succeeded"),
                    Err(e) => crate::log_error(format_args!("godot: CoreCLR attach failed: {e}")),
                }
                tx.send(result).ok();
            });
            let rt = rx
                .recv()
                .map_err(|_| GodotError::Failed("CLR init callback was dropped".into()))?
                .map_err(|e| GodotError::Failed(format!("CLR attach failed: {e}")))?;
            // A runtime stored by an earlier `init` stays the shared one.
            hao_godot::set_runtime(rt.clone()).ok();

            #[cfg(target_arch = "x86_64")]
            if let Err(e) = hao_godot::lifecycle::ensure_scene_tree_pump(&rt) {
                tracing::debug!("scene tree pump deferred (IL rewrite pending): {e}");
            }

            // The per-frame pump reaches its callbacks through a P/Invoke,
            // so they run in preemptive mode and their managed calls catch
            // exceptions without this. A hook on a method's compiled code
            // runs in cooperative mode, where a call can only catch one
            // through the invoke helpers compiled here, now, on this
            // (preemptive) init thread. Best-effort: without them such a
            // call is refused rather than made uncaught.
            RUNTIME.set(rt).ok();
            if let Err(e) = crate::stub::managed::warm_try_call() {
                tracing::debug!("warm_try_call deferred: {e}");
            }
            // Handles of objects scripts dropped are freed on the game's
            // main thread, by the per-frame pump.
            crate::stub::managed::release::free_on(|job| hao_godot::dispatch::queue(job).is_ok());

            Ok(CoreClrRuntime)
        },
    );
}
