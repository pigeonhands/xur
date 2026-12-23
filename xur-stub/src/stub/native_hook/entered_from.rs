//! What a hook's detour must tell the managed runtime before it runs script
//! code, by the kind of code the detour is entered from.

/// The code a hook's detour is entered from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnteredFrom {
    /// Native code, or managed code of a runtime whose threads carry no GC
    /// mode to mark (Mono): the detour runs as it is.
    Native,
    /// JIT-compiled CoreCLR code, which jumps to the detour with no GC
    /// transition. The thread is in cooperative mode, so the runtime's calls
    /// made from the detour must take their direct path: entering one of
    /// its `[UnmanagedCallersOnly]` helpers from here ends the process. Only
    /// for a method the runtime gives no signature for: any other jumps to a
    /// managed detour, and its callback is run like native code.
    #[cfg(feature = "hao-runtime")]
    CoreClrManaged,
}

impl EnteredFrom {
    /// Runs `detour`, marking the thread for its duration as the managed
    /// runtime needs for a detour entered from this kind of code.
    pub(crate) fn run<T>(self, detour: impl FnOnce() -> T) -> T {
        match self {
            EnteredFrom::Native => detour(),
            #[cfg(feature = "hao-runtime")]
            EnteredFrom::CoreClrManaged => {
                // SAFETY: the hook is an inline patch of JIT-compiled CoreCLR
                // code, which only ever runs in cooperative mode, and nothing
                // between that code and here makes a GC transition; the scope
                // ends before the detour returns to it.
                let _cooperative = unsafe { hao_runtime::gc_mode::CooperativeScope::enter() };
                detour()
            }
        }
    }
}

#[cfg(all(test, feature = "hao-runtime"))]
mod tests {
    use super::*;
    use hao_runtime::gc_mode::is_cooperative;

    #[test]
    fn only_a_detour_entered_from_coreclr_code_runs_marked_cooperative() {
        assert!(!EnteredFrom::Native.run(is_cooperative));
        assert!(EnteredFrom::CoreClrManaged.run(is_cooperative));
        // The mark ends with the detour.
        assert!(!is_cooperative());
    }
}
