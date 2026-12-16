#[cfg(feature = "hao-runtime")]
mod coreclr;
#[cfg(feature = "godot")]
mod godot;
#[cfg(feature = "hooking")]
pub(crate) mod hooking;
#[cfg(feature = "il2cpp-runtime")]
pub(crate) mod il2cpp;
#[cfg(feature = "il2cpp-runtime")]
mod il2cpp_proxy;
#[cfg(feature = "il2cpp-runtime")]
mod il2cpp_runtime;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
mod managed;
#[cfg(feature = "mono")]
mod mono;
#[cfg(feature = "mono")]
mod mono_proxy;
#[cfg(feature = "hooking")]
mod native_hook;
#[cfg(feature = "overlay")]
mod overlay;
#[cfg(any(feature = "egui", feature = "il2cpp-unity"))]
mod unity;
#[cfg(feature = "unreal")]
mod unreal;

use xur_runtime::registry::Context;
use xur_runtime::{Registry, RuntimeError};

/// Formats a `RuntimeError` raised inside a native callback (an egui draw fn, a
/// hook, a dispatch) with its script source location and any `?`-trace notes,
/// so the log points at the offending line instead of just the message.
#[allow(dead_code)]
pub(crate) fn script_error(cx: &dyn Context, e: &RuntimeError) -> String {
    let mut s = e.message().to_owned();
    if let Some(span) = e.span() {
        let loc = cx.describe_span(span);
        if !loc.is_empty() {
            s.push_str(&format!(" (at {loc})"));
        }
    }
    for note in e.notes() {
        s.push_str("\n  ");
        s.push_str(note);
    }
    s
}

/// The cargo feature of xur-stub that provides each `std::stub` module, by
/// path prefix (the longest match wins), for generated docs.
pub const MODULE_FEATURES: &[(&str, &str)] = &[
    ("std::stub::coreclr", "hao-runtime"),
    ("std::stub::godot", "godot"),
    ("std::stub::hooking", "hooking"),
    ("std::stub::il2cpp", "il2cpp-runtime"),
    ("std::stub::il2cpp_runtime", "il2cpp-runtime"),
    ("std::stub::mono", "mono"),
    ("std::stub::overlay", "overlay"),
    ("std::stub::unity", "il2cpp-unity"),
    ("std::stub::unity::egui", "egui"),
    ("std::stub::unity::time", "il2cpp-unity"),
    ("std::stub::unreal", "unreal"),
];

/// Registers the stub-only `std::stub` modules in `registry`.
pub fn register(registry: &Registry) {
    #[cfg(feature = "hooking")]
    hooking::register(registry);
    #[cfg(feature = "hao-runtime")]
    coreclr::register(registry);
    #[cfg(feature = "mono")]
    mono::register(registry);
    #[cfg(feature = "il2cpp-runtime")]
    il2cpp::register(registry);
    #[cfg(feature = "il2cpp-runtime")]
    il2cpp_runtime::register(registry);
    #[cfg(feature = "godot")]
    godot::register(registry);
    #[cfg(feature = "unreal")]
    unreal::register(registry);
    #[cfg(any(feature = "egui", feature = "il2cpp-unity"))]
    unity::register(registry);
    #[cfg(feature = "overlay")]
    overlay::register(registry);
}
