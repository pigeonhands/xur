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

use xur_runtime::TypeDesc;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{RuntimeError, Value};

/// Closures queued by `dispatch`, run and cleared by `drain`. `FnOnce + Send`
/// so a render-thread caller can hand work to the main thread.
static QUEUE: Mutex<Vec<Box<dyn FnOnce() + Send>>> = Mutex::new(Vec::new());

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    let dispatch = RawSig::new().param("callback", TypeDesc::func([], TypeDesc::UNIT));
    m.raw_function_sig("dispatch", dispatch, |cx, args| {
        let [callback] = args else {
            return Err(RuntimeError::new("`dispatch` takes a callback"));
        };
        let callback = callback.clone();
        let handle: Box<xur_vm::SharedHandle> = cx
            .shared_handle()
            .and_then(|h| h.downcast().ok())
            .ok_or_else(|| RuntimeError::new("dispatch requires VM support"))?;
        let handle = *handle;

        QUEUE.lock().unwrap().push(Box::new(move || {
            if let Err(e) = handle.call_closure(&callback, &[]) {
                tracing::error!("mono dispatch callback error: {}", e.message());
            }
        }));
        Ok(Value::Unit)
    });

    m.raw_function_sig("drain", RawSig::new(), |_cx, _args| {
        // Take the queue under the lock, then release it before running the
        // callbacks so a callback that enqueues more work (for the next drain)
        // doesn't deadlock.
        let pending: Vec<Box<dyn FnOnce() + Send>> = std::mem::take(&mut *QUEUE.lock().unwrap());
        for cb in pending {
            cb();
        }
        Ok(Value::Unit)
    });
}
