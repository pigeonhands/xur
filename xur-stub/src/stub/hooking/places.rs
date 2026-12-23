//! `hooking::at_pattern` and `hooking::at_offset`: a hook target found in a
//! loaded module, which `follow_call()` and `offset()` move on from, and
//! `hook()` or `hook_as::<fn(..)>()` hooks.

use facet::Facet;
use hooking::native::CallConv;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OneOf, OptionalArg, XurCallback};
use xur_std::native::FnSig;

use super::{Detour, HookError, XurHook, create_hook, declared_hook};
use crate::stub::native_hook::declared::DeclaredTarget;
use crate::stub::native_hook::place::Place;

/// A script's `Target`.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurTarget(Place);

impl std::fmt::Display for XurTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Target({})", self.0)
    }
}

/// `error`, naming the place it is of.
fn at(place: &Place, error: HookError) -> HookError {
    match error {
        HookError::CreateFailed(why) => HookError::CreateFailed(place.name(why)),
        other => other,
    }
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    // The one place `pattern` matches in the code of `module` ("" for the
    // main program): hex bytes separated by spaces, `??` for any byte.
    m.named_function(
        "at_pattern",
        &["module", "pattern"],
        |module: String, pattern: String| -> XurTarget {
            XurTarget(Place::pattern(&module, &pattern))
        },
    );
    // `offset` bytes from the base of `module` ("" for the main program).
    m.named_function(
        "at_offset",
        &["module", "offset"],
        |module: String, offset: usize| -> XurTarget {
            XurTarget(Place::offset_in(&module, offset))
        },
    );

    let mut ty = m.ty_named::<XurTarget>("Target");
    // Where the `call` (or `jmp`) at the target goes: the function called.
    ty.method("follow_call", |target: &XurTarget| -> XurTarget {
        XurTarget(target.0.follow_call())
    });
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
            let place = &target.0;
            create_hook(
                detour.0,
                |address| {
                    // SAFETY: the script vouches that the place is the
                    // start of a function and that the detour address is
                    // one of the same signature.
                    unsafe { place.builder()?.detour_raw(address) }.map_err(|e| e.to_string())
                },
                DeclaredTarget::Place(place),
            )
            .map_err(|error| at(place, error))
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
            let place = &target.0;
            declared_hook(DeclaredTarget::Place(place), signature, detour, conv.0)
                .map_err(|error| at(place, error))
        },
    );
}
