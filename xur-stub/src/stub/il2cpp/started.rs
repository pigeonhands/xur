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

/// Has the start of the runtime watched for in a game that has yet to load
/// its binary. Called from the stub's constructor: compiling the scripts
/// takes longer than Unity takes to be inside `il2cpp_init`, and a hook that
/// goes in then misses its return.
///
/// All this installs is a hook on the system's loader, which is safe there,
/// also in a Windows `DllMain`: that holds the loader's lock, and the hook is
/// made of memory calls and look-ups in modules already loaded, starts no
/// thread and waits for none. With the binary loaded it would do more. The
/// runtime may have started, and attaching a thread to it can wait for one
/// that waits for that lock, so [`watch_in_a_game`] does that from a thread.
#[cfg_attr(not(feature = "init"), allow(dead_code))]
pub(crate) fn watch_before_the_binary_is_loaded() {
    if hao_il2cpp_runtime::loaded_game_assembly().is_none() {
        watch_in_a_game();
    }
}

/// Has the start of the runtime watched for if the process is an IL2CPP
/// game: its binary is beside the executable. Which modules the scripts use
/// isn't known until they are compiled. Called from the thread that compiles
/// them, before it does.
#[cfg_attr(not(feature = "init"), allow(dead_code))]
pub(crate) fn watch_in_a_game() {
    let beside_the_executable = std::env::current_exe()
        .ok()
        .and_then(|executable| hao_il2cpp_runtime::find_game_assembly(executable.parent()?));
    if beside_the_executable.is_some() {
        watch();
    }
}

/// Has the start of the runtime watched for if a script uses it, in a game
/// that keeps its binary somewhere else. Called when the scripts are
/// compiled and before any runs. (Registering the modules is not the place:
/// a tool that only checks or documents scripts does that too, and is not to
/// be hooked.)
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
        let has_started = |_: &'static Il2Cpp| {
            crate::log(format_args!("the game has started its IL2CPP runtime"));
            Ok(())
        };
        crate::log(format_args!("watching for the game's IL2CPP runtime"));
        // This one also tells the main-thread queue which thread it was.
        #[cfg(feature = "il2cpp-unity")]
        hao_il2cpp_unity::on_init(has_started);
        #[cfg(not(feature = "il2cpp-unity"))]
        hao_il2cpp_runtime::on_init(has_started);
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
