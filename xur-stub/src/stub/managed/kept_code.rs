//! Holding a CoreCLR method to the code a hook is on.
//!
//! .NET compiles a method that is called often again and moves its callers to
//! the new code: a hook on the old code then sees no more calls, without a
//! word. So a method's code is kept in use for as long as a hook is on it.
//! Each hook keeps it by itself, and the method is free again once the last
//! of them is gone, in whatever order they go.

use hao_runtime::hook::KeptCode;
use hao_runtime::{Backend, Error};

/// Keeps the method whose compiled code `address` is in from being compiled
/// again. `None` where nothing is to be kept: no CoreCLR is attached, or the
/// address is not in a method's code (it is native, or a stub in front of a
/// method). `None` too, with a line in the log, where the runtime can't be
/// kept from it.
pub(crate) fn keep(address: usize) -> Option<KeptCode> {
    let runtime = super::runtime().ok()?;
    if runtime.backend() != Backend::CoreClr {
        return None;
    }
    match runtime.keep_compiled_code(address) {
        Ok(kept) => Some(kept),
        Err(Error::NotFound(_)) => None,
        Err(error) => {
            crate::log_error(format_args!(
                "hook at {address:#x}: it stops seeing calls once .NET compiles the method \
                 again, which can't be prevented: {error}"
            ));
            None
        }
    }
}

/// Where to hook a method, and what keeps it there until the hook does.
pub(crate) struct CodeToHook {
    pub(crate) address: usize,
    /// Held until the hook is applied, which keeps the code by itself.
    pub(crate) _kept: Option<KeptCode>,
}

/// Where to hook the method that `entry` is the entry point of, for a script
/// that found its code at `address`: the code its calls run now, if it was
/// compiled again since. An `address` in front of the code, on a stub, stays
/// what it is.
pub(crate) fn code_to_hook(address: usize, entry: usize) -> CodeToHook {
    let kept = keep(address);
    // Looked up only now: from here on it stays.
    let address = match &kept {
        Some(_) => code_in_use(entry).unwrap_or(address),
        None => address,
    };
    CodeToHook {
        address,
        _kept: kept,
    }
}

/// The code that calls of the method with the entry point `entry` run.
pub(crate) fn code_in_use(entry: usize) -> Option<usize> {
    #[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
    {
        // SAFETY: a method's entry point, as the runtime gave it to the
        // script.
        unsafe { super::resolve::body(entry) }
    }
    #[cfg(not(all(feature = "hao-runtime", target_arch = "x86_64")))]
    {
        let _ = entry;
        None
    }
}
