//! The per-frame pump `hook_scene_tree` asks for.
//!
//! Godot's .NET module calls one managed method every frame on the main
//! thread, in every game: `Godot.Bridge.ScriptManagerBridge.FrameCallback`,
//! which runs the tasks awaiting the next frame. The pump runs from there.
//! (The methods of `SceneTree` are no place for it: the engine runs its own
//! tree natively, and reaches the managed class only for a game whose C#
//! derives from it.)
//!
//! Where `GodotSharp` is loaded after the stub, the method is rewritten to
//! call the pump as the assembly is loaded. Where it was loaded before (an
//! injected stub), or can't be rewritten, its compiled code is hooked.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hao_godot::lifecycle::{hao_godot_tick, is_pump_active};
use hao_runtime::Runtime;

const ASSEMBLY: &str = "GodotSharp";
const TYPE: &str = "Godot.Bridge.ScriptManagerBridge";
const METHOD: &str = "FrameCallback";

/// Whether a script asked for this pump.
static REQUESTED: AtomicBool = AtomicBool::new(false);
/// Whether a per-frame pump of any kind has run.
static HAS_RUN: AtomicBool = AtomicBool::new(false);
/// The hooked method's own code.
static ORIGINAL: hooking::Original<extern "C" fn()> = hooking::Original::new();

/// Asks for the pump: `GodotSharp`, if it is yet to be loaded, is rewritten.
pub(super) fn request() {
    if REQUESTED.swap(true, Ordering::SeqCst) {
        return;
    }
    note_the_first_frame();
    #[cfg(unix)]
    hao_godot::lifecycle::intercept_process(
        &format!("{ASSEMBLY}.dll"),
        TYPE,
        METHOD,
        &super::detect_lib_name(),
    );
    crate::log(format_args!(
        "godot: the per-frame pump goes in {TYPE}.{METHOD}"
    ));
}

/// Logs the first frame of whichever pump is set up, once.
pub(super) fn note_the_first_frame() {
    static WATCHED: AtomicBool = AtomicBool::new(false);
    if WATCHED.swap(true, Ordering::SeqCst) {
        return;
    }
    hao_godot::lifecycle::on_process(|| {
        if !HAS_RUN.swap(true, Ordering::SeqCst) {
            crate::log(format_args!(
                "godot: the per-frame pump ran its first frame, on {:?}",
                std::thread::current().id()
            ));
        }
    });
}

/// Hooks the compiled method if the pump was asked for and the assembly was
/// not rewritten, now or, in a thread of its own, once the assembly is
/// there. Called once the runtime is attached.
pub(super) fn ensure(runtime: &Runtime) {
    if !REQUESTED.load(Ordering::SeqCst) {
        return;
    }
    match hook_compiled(runtime) {
        Pump::InPlace => {}
        Pump::Hooked => {
            // The queue takes work from the first frame on. Wait for it, so
            // that a script can dispatch as soon as `init` returns.
            let hooked = Instant::now();
            while !HAS_RUN.load(Ordering::SeqCst) && hooked.elapsed() < Duration::from_secs(1) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Pump::AssemblyNotLoaded => hook_once_loaded(runtime.clone()),
    }
}

/// How an attempt to set the pump up went.
enum Pump {
    /// The assembly was rewritten: the method calls the pump by itself.
    InPlace,
    /// Its compiled code was hooked just now, or can't be, which was logged.
    Hooked,
    AssemblyNotLoaded,
}

fn hook_compiled(runtime: &Runtime) -> Pump {
    if is_pump_active() {
        return Pump::InPlace;
    }
    let Ok(entry) = runtime.method_pointer_from_loaded(ASSEMBLY, TYPE, METHOD) else {
        return Pump::AssemblyNotLoaded;
    };
    // An assembly that is rewritten says so before it is loaded.
    if is_pump_active() {
        return Pump::InPlace;
    }
    static HOOKED: AtomicBool = AtomicBool::new(false);
    if HOOKED.swap(true, Ordering::SeqCst) {
        return Pump::Hooked;
    }
    match hook(entry) {
        Ok(()) => crate::log(format_args!(
            "godot: hooked {TYPE}.{METHOD} at {entry:p} for the pump"
        )),
        Err(why) => crate::log_error(format_args!(
            "godot: no per-frame pump: {TYPE}.{METHOD} could not be hooked at {entry:p}: {why}"
        )),
    }
    Pump::Hooked
}

fn hook(entry: *const c_void) -> Result<(), String> {
    let target = NonNull::new(entry.cast_mut()).ok_or("its address is null")?;
    let detour = NonNull::new(frame as *const () as *mut c_void)
        .expect("a function's address is never null");
    // SAFETY: the address is the native entry of a static
    // `[UnmanagedCallersOnly] void FrameCallback()`, which `frame` has the
    // signature of.
    let hook = unsafe { hooking::detour_raw(target, detour, Some(&ORIGINAL)) }
        .map_err(|error| error.to_string())?;
    // In place for as long as the game runs.
    hook.leak();
    Ok(())
}

/// Runs in place of `FrameCallback`. The engine calls that as a native
/// function, so the thread is outside managed code here, as the pump's
/// callbacks expect.
extern "C" fn frame() {
    hao_godot_tick();
    // SAFETY: set before the hook is applied.
    (unsafe { ORIGINAL.get() })();
}

/// Tries again until the assembly is loaded, for a rewrite that failed or,
/// off unix, never was to be.
fn hook_once_loaded(runtime: Runtime) {
    const BETWEEN: Duration = Duration::from_millis(250);
    const PATIENCE: Duration = Duration::from_secs(120);
    let waiter = std::thread::Builder::new()
        .name("godot pump".to_owned())
        .spawn(move || {
            let started = Instant::now();
            while started.elapsed() < PATIENCE {
                std::thread::sleep(BETWEEN);
                match hook_compiled(&runtime) {
                    Pump::InPlace | Pump::Hooked => return,
                    Pump::AssemblyNotLoaded => {}
                }
            }
            crate::log_error(format_args!(
                "godot: no per-frame pump: {ASSEMBLY} was not loaded within {} seconds",
                PATIENCE.as_secs()
            ));
        });
    if let Err(error) = waiter {
        crate::log_error(format_args!(
            "godot: no thread to wait for {ASSEMBLY}: {error}"
        ));
    }
}
