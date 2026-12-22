//! GC handles whose last script value was dropped, waiting to be freed.
//!
//! Freeing a handle calls into the managed runtime, and a script value is
//! dropped wherever its last copy happens to go: on a thread of the script's
//! own, in the middle of a hook, while a lock of the script VM is held. A
//! call into the runtime there can wait on a collection, which in turn waits
//! on every thread running managed code, one of which may be waiting for
//! that lock. So a drop only puts the handle on a list here. The list is
//! freed on the engine's main thread, through the queue the frontend
//! registered ([`free_on`]); while there is no such queue (or it isn't
//! taking work), it is freed by the next script operation that is about to
//! call the runtime anyway ([`free_pending_here`]).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use hao_runtime::ObjectHandle;

/// Hands a job to an engine's main thread; `false` if it wasn't taken.
pub(crate) type MainThreadQueue = fn(Box<dyn FnOnce() + Send>) -> bool;

/// Handles to free.
static PENDING: Mutex<Vec<ObjectHandle>> = Mutex::new(Vec::new());
/// The length of [`PENDING`], readable without its lock.
static PENDING_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Whether a job freeing the list is in the main thread's queue.
static QUEUED: AtomicBool = AtomicBool::new(false);
/// The main thread's queue, once a frontend has one.
static MAIN_THREAD: OnceLock<MainThreadQueue> = OnceLock::new();

/// Frees dropped handles on the main thread `queue` hands work to. The first
/// queue registered is kept.
#[cfg(any(feature = "godot", feature = "mono", test))]
pub(crate) fn free_on(queue: MainThreadQueue) {
    let _ = MAIN_THREAD.set(queue);
}

/// How many handles are waiting to be freed.
pub(crate) fn pending() -> usize {
    PENDING_COUNT.load(Ordering::Acquire)
}

/// Takes `handle` to be freed later. Makes no call into the runtime.
pub(crate) fn later(handle: ObjectHandle) {
    {
        let mut pending = xur_runtime::lock(&PENDING);
        pending.push(handle);
        PENDING_COUNT.store(pending.len(), Ordering::Release);
    }
    if QUEUED.swap(true, Ordering::AcqRel) {
        return;
    }
    let queued = MAIN_THREAD.get().is_some_and(|queue| {
        queue(Box::new(|| {
            QUEUED.store(false, Ordering::Release);
            free_pending();
        }))
    });
    if !queued {
        QUEUED.store(false, Ordering::Release);
    }
}

/// Frees every handle on the list, on the calling thread, and returns how
/// many there were.
pub(crate) fn free_pending() -> usize {
    let handles = {
        let mut pending = xur_runtime::lock(&PENDING);
        PENDING_COUNT.store(0, Ordering::Release);
        std::mem::take(&mut *pending)
    };
    let count = handles.len();
    // Dropped outside the lock: each drop is a call into the runtime.
    drop(handles);
    count
}

/// Frees the list on the calling thread, which is about to call the runtime
/// itself, unless a main-thread job is already going to. Returns how many
/// handles were freed.
pub(crate) fn free_pending_here() -> usize {
    if pending() == 0 || QUEUED.load(Ordering::Acquire) || !super::can_call_the_runtime_here() {
        return 0;
    }
    free_pending()
}
