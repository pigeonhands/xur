//! Main-thread dispatch for Mono.
//!
//! The overlay draws (and runs the script's per-frame logic) on the render
//! thread, but many managed operations are only safe on the engine's main
//! thread — e.g. `Inventory.GiveItem`, which synchronously loads the item's
//! display prefab through Unity Addressables (`WaitForCompletion`) and recurses
//! into a stack overflow when pumped off-thread.
//!
//! Unlike IL2CPP-Unity or Godot, the embedded-Mono backend has no
//! engine-provided pump, so dispatch is split in two:
//!   * [`dispatch(cb)`](register) enqueues a closure from any thread, and
//!   * [`drain()`](register) runs everything queued so far on the *calling*
//!     thread.
//!
//! The script is responsible for calling `drain()` from a point it knows runs
//! on the main thread — typically a hook on a method the game calls every
//! frame (the RoR2 trainer drains from its `GenericSkill.CanExecute` hook).

//!
//! A callback that raises is logged and one that panics is caught, and the
//! rest of the batch still runs.

use hao_runtime::dispatch::MainThreadQueue;
use xur_runtime::RuntimeError;
use xur_runtime::marshal::{Raise, XurFn};
use xur_runtime::registry::ModuleBuilder;

use crate::stub::queue_watch::QueueWatch;

/// Closures queued by `dispatch`, run by `drain`.
static QUEUE: MainThreadQueue = MainThreadQueue::new();

static WATCH: QueueWatch = QueueWatch::new(
    "mono",
    "It runs when the script calls mono::drain(), usually from a hook on a method the game calls \
     every frame: is that hook installed, and has the game called the method?",
);

/// Queues `callback` for the next `drain`. An error it raises is logged.
fn dispatch(callback: XurFn<fn()>) -> Raise<()> {
    // The script's own `drain` calls are what runs the queue, so work is
    // accepted before the first of them.
    QUEUE.mark_pump_installed();
    QUEUE
        .queue(WATCH.watched(move || {
            if let Err(e) = callback.call() {
                crate::log_error(format_args!(
                    "mono dispatch callback error: {}",
                    e.message()
                ));
            }
        }))
        .map(|()| WATCH.took_one())
        .map_err(|e| RuntimeError::new(e.to_string()))
        .into()
}

/// Queues `job` for the next `drain`, once the script has started queueing
/// work of its own (which is when it also drains); `false` before that.
pub(super) fn queue_on_main_thread(job: Box<dyn FnOnce() + Send>) -> bool {
    QUEUE.queue(job).is_ok()
}

/// Runs everything queued so far on the calling thread. A callback that
/// queues more work leaves it for the next drain.
fn drain() {
    QUEUE.run_pending();
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.named_function("dispatch", &["callback"], dispatch);
    m.named_function("drain", &[], drain);
}

#[cfg(test)]
mod tests {
    use crate::stub::native_hook::test_scripts::{load, run_main_text};

    #[test]
    fn a_callback_that_fails_does_not_lose_the_rest_of_the_batch() {
        let marker = format!("mono-dispatch-test-{}", std::process::id());
        let vm = load(&format!(
            r#"
use std::stub::mono;

fn main() -> str {{
    let seen = [];
    mono::dispatch(|| {{ seen.push("first"); }});
    mono::dispatch(|| {{
        let missing: Option<str> = None;
        seen.push(missing.expect("{marker}"));
    }});
    mono::dispatch(|| {{ seen.push("third"); }});
    mono::drain();
    // Work queued by a drained callback waits for the next drain.
    mono::dispatch(|| {{ mono::dispatch(|| {{ seen.push("nested"); }}); }});
    mono::drain();
    seen.push("drained");
    mono::drain();
    seen.join(" ")
}}
"#
        ));
        assert_eq!(run_main_text(&vm), "first third drained nested");
        // The failed callback's error is in the stub log.
        let log = std::fs::read_to_string(crate::LOG_FILE_PATH).unwrap();
        assert!(log.contains(&marker), "no {marker} in the log");
    }
}
