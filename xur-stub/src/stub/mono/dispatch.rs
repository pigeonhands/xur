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

use std::sync::Mutex;

use xur_runtime::marshal::XurFn;
use xur_runtime::registry::ModuleBuilder;

/// Closures queued by `dispatch`, run and cleared by `drain`. `FnOnce + Send`
/// so a render-thread caller can hand work to the main thread.
static QUEUE: Mutex<Vec<Box<dyn FnOnce() + Send>>> = Mutex::new(Vec::new());

/// Queues `callback` for the next `drain`. An error it raises is logged.
fn dispatch(callback: XurFn<fn()>) {
    QUEUE.lock().unwrap().push(Box::new(move || {
        if let Err(e) = callback.call() {
            tracing::error!("mono dispatch callback error: {}", e.message());
        }
    }));
}

/// Runs everything queued so far on the calling thread.
fn drain() {
    // Take the queue under the lock, then release it before running the
    // callbacks so a callback that enqueues more work (for the next drain)
    // doesn't deadlock.
    let pending: Vec<Box<dyn FnOnce() + Send>> = std::mem::take(&mut *QUEUE.lock().unwrap());
    for cb in pending {
        cb();
    }
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.named_function("dispatch", &["callback"], dispatch);
    m.named_function("drain", &[], drain);
}
