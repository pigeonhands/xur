//! The game's runtime, once it has started.
//!
//! The game binary is in the process a while before the game starts the
//! runtime in it (`il2cpp_init`), and the stub's scripts run from before
//! either. Until the start, looking up a class or attaching a thread makes
//! the runtime set its collector up early, and the game aborts when it then
//! starts the runtime itself. So everything here that asks the runtime for
//! something asks for it through [`runtime`].

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use hao_il2cpp_runtime::Il2Cpp;

/// Whether a script of this process looks inside an `il2cpp` module.
static USED: AtomicBool = AtomicBool::new(false);

/// Notes that a script uses IL2CPP, for [`watch_if_used`]. Called where the
/// modules are registered, which happens when a script first names one.
pub(super) fn note_used() {
    USED.store(true, Ordering::Relaxed);
}

/// Has the game's start of its runtime watched for, if a script uses it.
/// Called when the scripts are compiled and before any runs. (Registering
/// the modules is not the place: a tool that only checks or documents
/// scripts does that too, and is not to be hooked.)
#[cfg_attr(not(feature = "init"), allow(dead_code))]
pub(crate) fn watch_if_used() {
    if USED.load(Ordering::Relaxed) {
        watch();
    }
}

/// Has the return of `il2cpp_init` watched for. Without that, all that says
/// the runtime has started is that its core library is there, which it is
/// from part-way through the start.
fn watch() {
    static WATCHING: Once = Once::new();
    WATCHING.call_once(|| {
        #[cfg(feature = "il2cpp-unity")]
        hao_il2cpp_unity::on_init(|_| Ok(()));
        #[cfg(not(feature = "il2cpp-unity"))]
        hao_il2cpp_runtime::on_init(|_| Ok(()));
    });
}

/// The game's runtime, or why it can't be used yet.
pub(super) fn runtime() -> Result<&'static Il2Cpp, String> {
    watch();
    let il2cpp = Il2Cpp::loaded().map_err(|error| error.to_string())?;
    if !il2cpp.has_started() {
        return Err("the game has not started its IL2CPP runtime yet".to_owned());
    }
    Ok(il2cpp)
}

/// [`runtime`], with the calling thread attached to it, which running
/// managed code takes on a thread the game didn't start.
pub(super) fn attached_runtime() -> Result<&'static Il2Cpp, String> {
    thread_local! {
        static ATTACHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let il2cpp = runtime()?;
    ATTACHED.with(|attached| {
        if !attached.replace(true) {
            il2cpp.attach_thread();
        }
    });
    Ok(il2cpp)
}
