//! Ends a hooked managed call by throwing the exception its original threw.
//!
//! The runtime's rethrow entry throws a kept exception into whoever called
//! it, and has to be entered as the hooked method was: with nothing of the
//! hook on the stack. A resumable hook does that for any code it resumes at
//! ([`NativeOutcome::ResumeAt`]), but with the hooked call's own arguments
//! in the registers, and the entry takes the exception's handle in the
//! first of them. A method may have no first argument to put it in, so the
//! hook resumes at a few instructions of our own, which pick the handle up
//! from this thread's [`PENDING`] and jump on to the entry.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use hao_runtime::{CaughtException, Runtime};
use hooking::NativeOutcome;

/// The runtime's rethrow entry, once [`prepare`] has found it.
static ENTRY: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// The handle of the exception this thread is about to throw, from
    /// [`outcome`] until the hook has resumed.
    static PENDING: Cell<isize> = const { Cell::new(0) };
}

/// Makes [`outcome`] ready for `runtime`'s methods. On CoreCLR a thread
/// inside managed code can only do it after the runtime's calls were
/// prepared off one.
pub(crate) fn prepare(runtime: &Runtime) -> Result<(), hao_runtime::Error> {
    if ENTRY.load(Ordering::Acquire) == 0 {
        ENTRY.store(runtime.rethrow_entry()?, Ordering::Release);
    }
    Ok(())
}

/// What becomes of a hooked call whose original threw `caught`: its caller
/// catches that exception. The entry frees the handle. Only for a hook made
/// after [`prepare`] succeeded.
pub(crate) fn outcome(caught: CaughtException) -> NativeOutcome {
    PENDING.set(caught.into_rethrow_argument());
    NativeOutcome::ResumeAt(throw_pending as *const () as usize)
}

extern "C" fn take_pending() -> isize {
    PENDING.take()
}

/// Entered as the hooked method was. The method's arguments are of no more
/// use; the callee-saved registers are left alone.
#[cfg(not(windows))]
#[unsafe(naked)]
unsafe extern "C" fn throw_pending() {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "call {take_pending}",
        "add rsp, 8",
        "mov rdi, rax",
        "jmp qword ptr [rip + {entry}]",
        take_pending = sym take_pending,
        entry = sym ENTRY,
    );
}

/// Entered as the hooked method was. The method's arguments are of no more
/// use; the callee-saved registers are left alone.
#[cfg(windows)]
#[unsafe(naked)]
unsafe extern "C" fn throw_pending() {
    core::arch::naked_asm!(
        // The callee's shadow space, and the return address's alignment.
        "sub rsp, 40",
        "call {take_pending}",
        "add rsp, 40",
        "mov rcx, rax",
        "jmp qword ptr [rip + {entry}]",
        take_pending = sym take_pending,
        entry = sym ENTRY,
    );
}
