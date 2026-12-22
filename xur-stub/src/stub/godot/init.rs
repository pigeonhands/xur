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

            // Warm the cooperative-mode try/catch invoke twins now, on this
            // (preemptive) init thread, so managed calls made later from the
            // _Process pump catch a thrown exception instead of aborting the
            // game. Best-effort: a miss just leaves those calls on the uncaught
            // direct path, as before.
            if let Err(e) = rt.warm_try_call() {
                tracing::debug!("warm_try_call deferred: {e}");
            }

            RUNTIME.set(rt).ok();

            Ok(CoreClrRuntime)
        },
    );
}
