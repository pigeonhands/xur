//! The hooks scripts have applied, by the address each changed.
//!
//! A hook starts with a jump, which is also how a runtime's stubs start: code
//! that follows stubs to a method's code would follow the hook's jump out of
//! the method and into the hook. So every hook a script holds is applied and
//! removed through here, and [`is_hooked`] tells where to stop.
//!
//! One address can hold several hooks, each made over the one before: the
//! last one's bytes are what is there, and it is the only one that can be
//! removed. What is there now decides, not this list alone: a runtime frees
//! the code of a method it compiled again, a module can be unloaded, and what
//! comes to that address later was never hooked.

#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use std::collections::BTreeMap;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
use std::sync::Mutex;

use hooking::HookKind;

/// What applying a hook changed at one address.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
struct AppliedPatch {
    /// What the hook wrote: a jump, or for a slot a function's address.
    patch: Vec<u8>,
    /// What was there: the hooked code, or the patch of the hook beneath.
    original: Vec<u8>,
    /// Keeps the managed method the hook is on from getting other code while
    /// the hook is applied.
    _kept: Option<hao_runtime::hook::KeptCode>,
}

/// The patches at each address, in the order they were applied.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
static APPLIED: Mutex<BTreeMap<usize, Vec<AppliedPatch>>> = Mutex::new(BTreeMap::new());

#[cfg(any(feature = "hao-runtime", feature = "mono"))]
impl AppliedPatch {
    /// Whether the patch is what is at `address` now.
    fn is_at(&self, address: usize) -> bool {
        // SAFETY: the read checks that the address is mapped.
        unsafe { hao_runtime::memory::read_bytes_at(address, 0, self.patch.len()) }
            .is_ok_and(|there| there == self.patch)
    }
}

/// The patches at `address`, the one that is there now last. Forgets those
/// that are gone.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
fn patches_at(
    applied: &mut BTreeMap<usize, Vec<AppliedPatch>>,
    address: usize,
) -> Option<&[AppliedPatch]> {
    let patches = applied.get_mut(&address)?;
    let there = patches.iter().rposition(|patch| patch.is_at(address));
    patches.truncate(there.map_or(0, |top| top + 1));
    if patches.is_empty() {
        applied.remove(&address);
        return None;
    }
    applied.get(&address).map(Vec::as_slice)
}

/// Whether a script's hook is applied at `address`.
#[cfg(feature = "hao-runtime")]
pub(crate) fn is_hooked(address: usize) -> bool {
    patches_at(&mut xur_runtime::lock(&APPLIED), address).is_some()
}

/// The first byte at `address` before any hook, if one is applied there.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn original_first_byte(address: usize) -> Option<u8> {
    patches_at(&mut xur_runtime::lock(&APPLIED), address)?
        .first()?
        .original
        .first()
        .copied()
}

/// The function's address that was in the slot a script's hook put `detour`
/// in, before any hook, if one did.
#[cfg(feature = "hao-runtime")]
pub(crate) fn swapped_out_for(detour: usize) -> Option<usize> {
    let detour = detour.to_ne_bytes();
    let applied = xur_runtime::lock(&APPLIED);
    applied
        .iter()
        .filter(|(slot, patches)| {
            patches
                .iter()
                .any(|patch| patch.patch == detour && patch.is_at(**slot))
        })
        .find_map(|(_, patches)| {
            Some(usize::from_ne_bytes(
                patches.first()?.original[..].try_into().ok()?,
            ))
        })
}

/// Applies `hook`. Does nothing if it is applied.
///
/// # Safety
/// As for [`HookKind::apply_hook`].
pub(crate) unsafe fn apply(hook: &mut (impl HookKind + ?Sized)) -> hooking::Result<()> {
    if hook.is_applied() {
        return Ok(());
    }
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    {
        let address = hook.target().as_ptr() as usize;
        let patch = AppliedPatch {
            patch: hook.patch_bytes().into_owned(),
            original: hook.original_bytes().into_owned(),
            // Before the lock: it can wait for a compilation to end.
            _kept: crate::stub::managed::kept_code::keep(address),
        };
        let mut applied = xur_runtime::lock(&APPLIED);
        patches_at(&mut applied, address);
        // Noted first: from the moment the hook is applied, what is called
        // here may be what it hooks.
        applied.entry(address).or_default().push(patch);
        // SAFETY: the caller's contract.
        let result = unsafe { hook.apply_hook() };
        if result.is_err() {
            forget_last(&mut applied, address);
        }
        result
    }
    // SAFETY: the caller's contract.
    #[cfg(not(any(feature = "hao-runtime", feature = "mono")))]
    unsafe {
        hook.apply_hook()
    }
}

/// Removes `hook`. Does nothing if it isn't applied. Fails, and leaves it
/// applied, if another hook was applied over it.
///
/// # Safety
/// As for [`HookKind::remove_hook`].
pub(crate) unsafe fn remove(hook: &mut (impl HookKind + ?Sized)) -> hooking::Result<()> {
    if !hook.is_applied() {
        return Ok(());
    }
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    let mut applied = xur_runtime::lock(&APPLIED);
    // SAFETY: the caller's contract.
    unsafe { hook.remove_hook() }?;
    // Its bytes were the ones there, so it was the last.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    forget_last(&mut applied, hook.target().as_ptr() as usize);
    Ok(())
}

/// Forgets the hook applied last at `address`.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
fn forget_last(applied: &mut BTreeMap<usize, Vec<AppliedPatch>>, address: usize) {
    if let Some(patches) = applied.get_mut(&address) {
        patches.pop();
        if patches.is_empty() {
            applied.remove(&address);
        }
    }
}
