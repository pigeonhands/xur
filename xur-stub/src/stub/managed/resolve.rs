//! From a method's entry point to its code, past the stubs CoreCLR puts in
//! front of it and not past a script's own hooks.
//!
//! A hooked method's code starts with the hook's jump, which reads as one
//! more stub: followed, it leads into the hook. So following ends at an
//! address a script hooked, which is the method's code. (Once the runtime
//! has compiled the method again, its stubs lead to the new code, and don't
//! come past the hooked one.)

use hao_runtime::jit;

use crate::stub::native_hook::applied;

/// Where the stub at `address` leads, or `address` itself where the code is
/// not a stub or is hooked.
///
/// # Safety
/// As for [`jit::resolve_jit`].
pub(crate) unsafe fn one_stub(address: usize) -> usize {
    if applied::is_hooked(address) {
        return address;
    }
    // SAFETY: the caller's contract.
    behind_a_slot_hook(unsafe { jit::resolve_jit(address) })
}

/// The method's code, past every stub; `None` when more stubs follow than a
/// method has.
///
/// # Safety
/// As for [`jit::resolve_jit_body`].
pub(crate) unsafe fn body(entry: usize) -> Option<usize> {
    let mut code = entry;
    for _ in 0..=jit::MAX_STUBS_FOLLOWED {
        if applied::is_hooked(code) {
            return Some(code);
        }
        // SAFETY: the caller's contract, for each stub `entry` leads to.
        match unsafe { jit::stub_target(code) } {
            Some(next) => code = behind_a_slot_hook(next),
            None => return Some(code),
        }
    }
    None
}

/// `target`, which a stub's slot holds; if a script's hook put it there, what
/// the slot held before.
fn behind_a_slot_hook(target: usize) -> usize {
    applied::swapped_out_for(target).unwrap_or(target)
}
