#[cfg(feature = "hao-runtime")]
mod coreclr;
#[cfg(any(feature = "overlay", feature = "egui"))]
mod frame_bridge;
#[cfg(feature = "godot")]
mod godot;
#[cfg(feature = "hooking")]
pub(crate) mod hooking;
#[cfg(feature = "il2cpp-runtime")]
pub(crate) mod il2cpp;
#[cfg(any(feature = "godot", feature = "il2cpp-unity"))]
mod main_thread;
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
mod managed;
#[cfg(feature = "mono")]
mod mono;
#[cfg(feature = "hooking")]
pub(crate) mod native_hook;
#[cfg(feature = "overlay")]
mod overlay;
#[cfg(any(feature = "overlay", feature = "egui"))]
mod panel_settings;
#[cfg(any(feature = "godot", feature = "il2cpp-unity", feature = "mono"))]
mod queue_watch;
#[cfg(feature = "unreal")]
mod unreal;

use xur_runtime::Registry;

/// The cargo feature of xur-stub that provides each `std::stub` module, by
/// path prefix (the longest match wins), for generated docs.
pub const MODULE_FEATURES: &[(&str, &str)] = &[
    ("std::stub::coreclr", "hao-runtime"),
    ("std::stub::godot", "godot"),
    ("std::stub::hooking", "hooking"),
    ("std::stub::il2cpp", "il2cpp-runtime"),
    ("std::stub::il2cpp::unity", "il2cpp-unity"),
    ("std::stub::il2cpp::unity::egui", "egui"),
    ("std::stub::il2cpp::unity::time", "il2cpp-unity"),
    ("std::stub::il2cpp_runtime", "il2cpp-runtime"),
    ("std::stub::mono", "mono"),
    ("std::stub::overlay", "overlay"),
    ("std::stub::unreal", "unreal"),
];

/// What the stub does in its host from its constructor, where nothing may
/// wait for another thread.
#[cfg_attr(not(feature = "init"), allow(dead_code))]
pub(crate) fn at_load() {
    #[cfg(feature = "il2cpp-runtime")]
    il2cpp::started::watch_before_the_binary_is_loaded();
}

/// What the stub does in its host before it compiles scripts, on the thread
/// that will.
#[cfg_attr(not(feature = "init"), allow(dead_code))]
pub(crate) fn before_scripts_are_compiled() {
    #[cfg(feature = "il2cpp-runtime")]
    il2cpp::started::watch_in_a_game();
}

/// What the stub does in its host once the scripts are compiled, which says
/// what they use, and before any of them runs.
#[cfg_attr(not(feature = "init"), allow(dead_code))]
pub(crate) fn before_scripts_run() {
    #[cfg(feature = "il2cpp-runtime")]
    il2cpp::started::watch_if_used();
}

/// Registers the stub-only `std::stub` modules in `registry`.
// With no frontend feature on there is nothing to register.
#[allow(unused_variables)]
pub fn register(registry: &Registry) {
    #[cfg(feature = "hooking")]
    hooking::register(registry);
    #[cfg(feature = "hao-runtime")]
    coreclr::register(registry);
    #[cfg(feature = "mono")]
    mono::register(registry);
    #[cfg(feature = "il2cpp-runtime")]
    il2cpp::register(registry);
    #[cfg(feature = "godot")]
    godot::register(registry);
    #[cfg(feature = "unreal")]
    unreal::register(registry);
    #[cfg(feature = "overlay")]
    overlay::register(registry);
}
