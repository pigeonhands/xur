//! `hooking::at_pattern` and `hooking::at_offset`: a hook target found in a
//! loaded module, which `offset()` and `follow_call()` move on from, and
//! `hook()` or `hook_as::<fn(..)>()` hooks. The module is searched as the
//! target is made, so it must be loaded by then.

use facet::Facet;
use hooking::native::CallConv;
use hooking::{HookTarget, HookingError};
use stubbing::os::{Host, Os};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OneOf, OptionalArg, XurCallback};
use xur_std::native::FnSig;

use super::{Detour, HookError, XurHook, c_string, create_hook, declared_hook};

/// A script's `Target`: an address to hook.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurTarget(HookTarget);

impl std::fmt::Display for XurTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Target({})", self.0)
    }
}

/// The target `find` finds in `module`, `""` for the main program. An error
/// says what was looked for (`what`), and where.
fn found_in(
    module: &str,
    what: &str,
    find: impl FnOnce(Option<&std::ffi::CStr>) -> hooking::Result<HookTarget>,
) -> Result<XurTarget, HookError> {
    let place = match module {
        "" => "the main program",
        module => module,
    };
    let name = (!module.is_empty()).then(|| c_string(module)).transpose();
    name.and_then(|name| {
        find(name.as_deref()).map_err(|error| {
            HookError::CreateFailed(match error {
                // What was looked for, and where, is said below.
                HookingError::PatternNotFound { .. } => "not found".to_owned(),
                HookingError::OffsetOutsideModule { .. } => "past its end".to_owned(),
                error => error.to_string(),
            })
        })
    })
    .map(XurTarget)
    .map_err(|error| error.naming(&format!("{what} in {place}")))
}

/// How many bytes a `call` or `jmp` with a 32-bit operand has.
const CALL_LENGTH: usize = 5;

/// Whether every one of the `length` bytes at `address` can be read.
fn is_readable(address: usize, length: usize) -> bool {
    let Some(end) = address.checked_add(length) else {
        return false;
    };
    let Ok(regions) = Host::query_regions(std::slice::from_ref(&(address..end))) else {
        return false;
    };
    let readable_to = regions
        .iter()
        .take_while(|region| region.protection.is_readable())
        .fold(address, |reached, region| {
            if region.base <= reached {
                region.end().max(reached)
            } else {
                reached
            }
        });
    readable_to >= end
}

/// Where the `call` or `jmp` at `target` goes.
fn follow_call(target: HookTarget) -> Result<HookTarget, HookError> {
    if !is_readable(target.address(), CALL_LENGTH) {
        return Err(HookError::CreateFailed(format!(
            "{target}: no call to follow, the memory there can't be read"
        )));
    }
    // SAFETY: the instruction was readable just now, and the script vouches
    // that it is code of a module that stays loaded.
    Ok(unsafe { target.follow_call() })
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    // The first place `pattern` matches in the code of `module` ("" for the
    // main program): hex bytes separated by spaces, `??` for any byte.
    m.named_function(
        "at_pattern",
        &["module", "pattern"],
        |module: String, pattern: String| -> Result<XurTarget, HookError> {
            found_in(&module, &format!("pattern \"{pattern}\""), |module| {
                HookTarget::pattern(module, &pattern)
            })
        },
    );
    // `offset` bytes from the base of `module` ("" for the main program).
    m.named_function(
        "at_offset",
        &["module", "offset"],
        |module: String, offset: usize| -> Result<XurTarget, HookError> {
            found_in(&module, &format!("offset {offset:#x}"), |module| {
                HookTarget::module_offset(module, offset)
            })
        },
    );

    let mut ty = m.ty_named::<XurTarget>("Target");
    // Where the `call` (or `jmp`) at the target goes: the function called.
    ty.method(
        "follow_call",
        |target: &XurTarget| -> Result<XurTarget, HookError> {
            follow_call(target.0).map(XurTarget)
        },
    );
    // The target moved by `bytes`, forward or back.
    ty.named_method(
        "offset",
        &["bytes"],
        |target: &XurTarget, bytes: i64| -> XurTarget {
            XurTarget(target.0.offset(bytes as isize))
        },
    );
    // A hook there, as `hooking::create` makes one on an address.
    ty.named_method(
        "hook",
        &["detour"],
        |target: &XurTarget, detour: OneOf<Detour>| -> Result<XurHook, HookError> {
            create_hook(detour.0, target.0).map_err(|error| error.naming(&target.0.to_string()))
        },
    );
    // The same for a function of the declared signature, as
    // `hooking::create_as` makes one.
    ty.named_method(
        "hook_as",
        &["detour", "conv", "signature"],
        |target: &XurTarget,
         detour: XurCallback,
         conv: OptionalArg<CallConv>,
         signature: FnSig|
         -> Result<XurHook, HookError> {
            declared_hook(target.0, signature, detour, conv.0)
                .map_err(|error| error.naming(&target.0.to_string()))
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use hooking::mem::Protection;
    use std::ptr::NonNull;

    fn target_at(address: usize) -> HookTarget {
        NonNull::new(address as *mut std::ffi::c_void)
            .unwrap()
            .into()
    }

    #[test]
    fn a_call_is_followed_only_where_all_of_it_can_be_read() {
        let page = Host::page_size();
        // SAFETY: the pages are this test's own, and freed at its end.
        unsafe {
            let pages = Host::alloc(2 * page, Protection::ReadWrite, None).unwrap();
            Host::protect(pages.add(page), page, Protection::NoAccess).unwrap();
            let end = pages.as_ptr() as usize + page;

            // call +0x20, in the last bytes that can be read.
            let call = end - CALL_LENGTH;
            (call as *mut [u8; CALL_LENGTH]).write([0xe8, 0x20, 0, 0, 0]);
            let followed = follow_call(target_at(call)).ok().unwrap();
            assert_eq!(followed.address(), end + 0x20);

            // The operand's last byte is on the page that can't be read,
            // then all of it is.
            for beyond in [call + 1, end - 1, end] {
                let Err(HookError::CreateFailed(why)) = follow_call(target_at(beyond)) else {
                    panic!("a call at {beyond:#x} was followed");
                };
                assert!(why.contains(&format!("{beyond:#x}")), "{why}");
            }
            Host::free(pages, 2 * page);
        }
    }

    #[test]
    fn nothing_is_readable_at_no_address_and_past_the_last_one() {
        assert!(!is_readable(0, CALL_LENGTH));
        assert!(!is_readable(usize::MAX - 2, CALL_LENGTH));
        let here = [0u8; CALL_LENGTH];
        assert!(is_readable(here.as_ptr() as usize, here.len()));
    }

    fn failure(what: &str, error: HookingError) -> String {
        match found_in("game.so", what, |_| Err(error)) {
            Err(HookError::CreateFailed(why)) => why,
            _ => panic!("no failure to create the hook"),
        }
    }

    #[test]
    fn an_error_says_once_what_was_looked_for() {
        let not_found = failure(
            "pattern \"48 89\"",
            HookingError::PatternNotFound {
                module: "game.so".into(),
                pattern: "48 89".into(),
            },
        );
        assert_eq!(not_found, "pattern \"48 89\" in game.so: not found");
        let outside = failure(
            "offset 0x10",
            HookingError::OffsetOutsideModule {
                module: "game.so".into(),
                offset: 0x10,
            },
        );
        assert_eq!(outside, "offset 0x10 in game.so: past its end");
        // One that doesn't say is given it.
        let changed = failure("offset 0x10", HookingError::InvalidDestination(1));
        assert!(changed.contains("offset 0x10 in game.so: "), "{changed}");
    }
}
