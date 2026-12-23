//! The hooks scripts have applied, by the address each changed.
//!
//! A hook starts with a jump, which is also how a runtime's stubs start: code
//! that follows stubs to a method's code would follow the hook's jump out of
//! the method and into the hook. And a second hook on a hooked address would
//! be made of the first one's jump, and break when that one is removed. So
//! every hook a script holds is applied and removed through here, and
//! [`is_hooked`] and [`check_free`] tell what is where.
//!
//! A hook that only watches and is never removed ([`apply_for_good`]) is the
//! exception: one made over it resumes into it, and can't outlive it.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;

use hooking::HookKind;

/// What applying a hook changed at one address.
// Only the managed runtimes' stubs and code are compared with it.
#[cfg_attr(not(any(feature = "hao-runtime", feature = "mono")), allow(dead_code))]
struct AppliedPatch {
    /// What the hook wrote: a jump, or for a slot a function's address.
    patch: Vec<u8>,
    /// What was there.
    original: Vec<u8>,
    /// Whether the hook is never removed, so that others can go over it.
    for_good: bool,
    /// The hook this one went over.
    beneath: Option<Box<AppliedPatch>>,
}

static APPLIED: Mutex<BTreeMap<usize, AppliedPatch>> = Mutex::new(BTreeMap::new());

/// The address is hooked already, by a hook that is still applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AlreadyHooked(pub(crate) usize);

impl fmt::Display for AlreadyHooked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:#x} is hooked already: remove that hook before making another there",
            self.0
        )
    }
}

/// Why a hook was not applied, or not made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HookFailure {
    AlreadyHooked(AlreadyHooked),
    Other(String),
}

impl fmt::Display for HookFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HookFailure::AlreadyHooked(hooked) => hooked.fmt(f),
            HookFailure::Other(why) => f.write_str(why),
        }
    }
}

impl From<AlreadyHooked> for HookFailure {
    fn from(hooked: AlreadyHooked) -> Self {
        HookFailure::AlreadyHooked(hooked)
    }
}

impl From<String> for HookFailure {
    fn from(why: String) -> Self {
        HookFailure::Other(why)
    }
}

impl AppliedPatch {
    /// Whether a hook that takes `original` for what is at the address can
    /// go over this one: this one stays, and `original` is its patch.
    fn takes_over(&self, original: &[u8]) -> bool {
        self.for_good
            && self
                .patch
                .iter()
                .zip(original)
                .all(|(patched, read)| patched == read)
    }

    /// What was at the address before any hook.
    #[cfg(any(feature = "hao-runtime", feature = "mono"))]
    fn unhooked(&self) -> &[u8] {
        match &self.beneath {
            Some(beneath) => beneath.unhooked(),
            None => &self.original,
        }
    }

    /// Whether the patch is still what is at `address`. A runtime frees the
    /// code of a method it compiled again, a module can be unloaded, and
    /// what comes to that address later was never hooked.
    fn is_at(&self, address: usize) -> bool {
        #[cfg(any(feature = "hao-runtime", feature = "mono"))]
        {
            // SAFETY: the read checks that the address is mapped.
            unsafe { hao_runtime::memory::read_bytes_at(address, 0, self.patch.len()) }
                .is_ok_and(|there| there == self.patch)
        }
        // Only native code is hooked, which stays for as long as its module.
        #[cfg(not(any(feature = "hao-runtime", feature = "mono")))]
        {
            let _ = address;
            true
        }
    }
}

/// Runs `with` on the patch at `address`, if one is applied there; forgets
/// one whose code is gone.
fn patch_at<R>(
    applied: &mut BTreeMap<usize, AppliedPatch>,
    address: usize,
    with: impl FnOnce(&AppliedPatch) -> R,
) -> Option<R> {
    let patch = applied.get(&address)?;
    if patch.is_at(address) {
        return Some(with(patch));
    }
    applied.remove(&address);
    None
}

/// Whether a script's hook is applied at `address`.
#[cfg(feature = "hao-runtime")]
pub(crate) fn is_hooked(address: usize) -> bool {
    patch_at(&mut xur_runtime::lock(&APPLIED), address, |_| ()).is_some()
}

/// An error if a hook that can be removed is applied at `address`: another
/// can't be made there.
pub(crate) fn check_free(address: usize) -> Result<(), AlreadyHooked> {
    match patch_at(&mut xur_runtime::lock(&APPLIED), address, |patch| {
        patch.for_good
    }) {
        Some(false) => Err(AlreadyHooked(address)),
        Some(true) | None => Ok(()),
    }
}

/// The first byte a hook applied at `address` wrote over.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn original_first_byte(address: usize) -> Option<u8> {
    patch_at(&mut xur_runtime::lock(&APPLIED), address, |patch| {
        patch.unhooked().first().copied()
    })
    .flatten()
}

/// The function's address that was in the slot a script's hook put `detour`
/// in, if one did.
#[cfg(feature = "hao-runtime")]
pub(crate) fn swapped_out_for(detour: usize) -> Option<usize> {
    let applied = xur_runtime::lock(&APPLIED);
    let detour = detour.to_ne_bytes();
    applied
        .iter()
        .find(|(slot, patch)| patch.patch == detour && patch.is_at(**slot))
        .and_then(|(_, patch)| Some(usize::from_ne_bytes(patch.original[..].try_into().ok()?)))
}

/// Applies `hook`, which writes `patch` over `original`. Does nothing if it
/// is applied.
///
/// # Safety
/// As for [`HookKind::apply_hook`].
pub(crate) unsafe fn apply(
    hook: &mut (impl HookKind + ?Sized),
    patch: Vec<u8>,
    original: Vec<u8>,
) -> Result<(), HookFailure> {
    // SAFETY: the caller's contract.
    unsafe { apply_as(hook, patch, original, false) }
}

/// As [`apply`], for a hook that lets every call through and is never
/// removed: other hooks can then be made over it.
///
/// # Safety
/// As for [`HookKind::apply_hook`]; the hook must stay applied.
#[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
pub(crate) unsafe fn apply_for_good(
    hook: &mut (impl HookKind + ?Sized),
    patch: Vec<u8>,
    original: Vec<u8>,
) -> Result<(), HookFailure> {
    // SAFETY: the caller's contract.
    unsafe { apply_as(hook, patch, original, true) }
}

/// # Safety
/// As for [`apply`], and for [`apply_for_good`] if `for_good`.
unsafe fn apply_as(
    hook: &mut (impl HookKind + ?Sized),
    patch: Vec<u8>,
    original: Vec<u8>,
    for_good: bool,
) -> Result<(), HookFailure> {
    if hook.is_applied() {
        return Ok(());
    }
    let address = hook.target().as_ptr() as usize;
    let mut applied = xur_runtime::lock(&APPLIED);
    if patch_at(&mut applied, address, |there| there.takes_over(&original)) == Some(false) {
        return Err(AlreadyHooked(address).into());
    }
    // Noted first: from the moment the hook is applied, what is called here
    // may be what it hooks.
    let beneath = applied.remove(&address).map(Box::new);
    applied.insert(
        address,
        AppliedPatch {
            patch,
            original,
            for_good,
            beneath,
        },
    );
    // SAFETY: the caller's contract.
    unsafe { hook.apply_hook() }.map_err(|error| {
        forget_top(&mut applied, address);
        HookFailure::Other(error.to_string())
    })
}

/// Removes `hook`. Does nothing if it isn't applied.
///
/// # Safety
/// As for [`HookKind::remove_hook`].
pub(crate) unsafe fn remove(hook: &mut (impl HookKind + ?Sized)) -> hooking::Result<()> {
    if !hook.is_applied() {
        return Ok(());
    }
    let mut applied = xur_runtime::lock(&APPLIED);
    // SAFETY: the caller's contract.
    unsafe { hook.remove_hook() }?;
    forget_top(&mut applied, hook.target().as_ptr() as usize);
    Ok(())
}

/// Forgets the hook applied last at `address`, leaving the one it went over.
fn forget_top(applied: &mut BTreeMap<usize, AppliedPatch>, address: usize) {
    let top = applied.remove(&address);
    if let Some(beneath) = top.and_then(|top| top.beneath) {
        applied.insert(address, *beneath);
    }
}
