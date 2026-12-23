//! The per-frame pump `hook_scene_tree` asks for: hao-godot's, on the method
//! the engine calls into C# with once a frame.
//!
//! It is asked for twice. [`request`], from a script's `ctor`, has the
//! assembly rewritten as it loads; [`ensure`], once the runtime is attached,
//! hooks the compiled method of an assembly that was loaded before.

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hao_godot::lifecycle;
use hao_runtime::Runtime;

/// Whether a script asked for this pump.
static REQUESTED: AtomicBool = AtomicBool::new(false);

/// How long [`ensure`] waits for a frame. A running game takes far less, and
/// one that is loading is not to hold the script up.
const FIRST_FRAME: Duration = Duration::from_secs(1);

/// Asks for the pump: `GodotSharp`, if it is yet to be loaded, is rewritten.
pub(super) fn request() {
    if REQUESTED.swap(true, Ordering::SeqCst) {
        return;
    }
    log_the_first_frame();
    #[cfg(unix)]
    lifecycle::hook_frame_callback(&super::detect_lib_name());
    crate::log(format_args!(
        "godot: the per-frame pump goes in Godot's frame callback"
    ));
}

/// Logs the first frame of whichever pump is set up, once.
pub(super) fn log_the_first_frame() {
    static ADDED: Once = Once::new();
    ADDED.call_once(|| {
        lifecycle::on_process(|| {
            static RAN: Once = Once::new();
            RAN.call_once(|| {
                crate::log(format_args!(
                    "godot: the per-frame pump ran its first frame, on {:?}",
                    std::thread::current().id()
                ));
            });
        });
    });
}

/// Hooks the compiled method if the pump was asked for and the assembly was
/// not rewritten, now or once it has loaded. Called once the runtime is
/// attached.
pub(super) fn ensure(runtime: &Runtime) {
    if !REQUESTED.load(Ordering::SeqCst) {
        return;
    }
    if let Err(error) = lifecycle::ensure_frame_pump(runtime) {
        crate::log_error(format_args!("godot: no per-frame pump: {error}"));
        return;
    }
    // From the first frame on the main thread is known, and `dispatch_call`
    // is no longer refused: a script can call it as soon as `init` returns.
    if lifecycle::is_pump_active() {
        lifecycle::wait_for_first_frame(FIRST_FRAME);
    }
}
