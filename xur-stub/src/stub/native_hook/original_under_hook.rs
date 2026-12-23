//! Tells the crash report that a hook's original was running beneath the
//! hook's own frames when the process died.
//!
//! A hook that reads its arguments from the saved registers runs the
//! original by jumping to it, with nothing of the hook left on the stack. A
//! [native hook](super::declared) (one whose arguments are on the stack or
//! are structs, or that returns a struct) calls the original from inside its
//! detour instead, so the detour's native frames lie between the original
//! and its caller. A managed runtime can't take an exception across them.
//! CoreCLR unwinds compiled code by its own tables, expects a native caller
//! only where it made the transition itself, and faults looking for the
//! handler; Mono passes over the caller's handlers with the frames, and
//! ends the process with the exception unhandled. Nothing in the detour can
//! catch either, so the time the original runs is marked here, and the crash
//! handler names the cause when the end is a signal.
//!
//! The marks are a few thread ids in atomics, which the signal handler can
//! read: thread-local storage is not safe to touch there.

use std::sync::atomic::{AtomicI32, Ordering};

/// The threads running an original beneath a hook (0 for a free slot). A
/// thread nested deeper than there are slots goes unmarked.
static THREADS: [AtomicI32; 16] = [const { AtomicI32::new(0) }; 16];

#[cfg(target_os = "linux")]
fn thread_id() -> i32 {
    // SAFETY: `gettid` takes no arguments and cannot fail.
    unsafe { libc::gettid() }
}

/// There is no crash report to tell where there are no Linux thread ids.
#[cfg(not(target_os = "linux"))]
fn thread_id() -> i32 {
    0
}

/// Frees its slot when the original returns, or unwinds.
struct Mark(Option<&'static AtomicI32>);

impl Drop for Mark {
    fn drop(&mut self) {
        if let Some(slot) = self.0 {
            slot.store(0, Ordering::Release);
        }
    }
}

/// Runs `original`, a call of a hooked function from inside its hook's
/// detour, marked for the crash report.
pub(crate) fn run<T>(original: impl FnOnce() -> T) -> T {
    let thread = thread_id();
    let slot = (thread != 0)
        .then(|| {
            THREADS.iter().find(|slot| {
                slot.compare_exchange(0, thread, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            })
        })
        .flatten();
    let _mark = Mark(slot);
    original()
}

/// Whether this thread is inside [`run`]. Async-signal-safe.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn is_running_on_this_thread() -> bool {
    let thread = thread_id();
    thread != 0
        && THREADS
            .iter()
            .any(|slot| slot.load(Ordering::Acquire) == thread)
}

/// What the crash report says of a signal that came inside [`run`].
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) const CRASH_NOTE: &str = "[xur-stub]   a hooked function's original was running under \
     its hook's own frames (a hook that reads stack or struct arguments, or returns a struct, \
     calls the original from native code). If the function is managed code and it threw, \
     that is the cause: the runtime can't take an exception across those frames. See \
     xur.stub(7), HOOKS AND EXCEPTIONS.\n";

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_thread_is_marked_only_while_its_original_runs() {
        assert!(!is_running_on_this_thread());
        let inside = run(|| {
            // Another thread is not marked by this one's original.
            assert!(
                !std::thread::spawn(is_running_on_this_thread)
                    .join()
                    .unwrap()
            );
            run(is_running_on_this_thread) && is_running_on_this_thread()
        });
        assert!(inside);
        assert!(!is_running_on_this_thread());
    }
}
