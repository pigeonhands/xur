//! `std::stub::godot` — Godot engine init and lifecycle for LD_PRELOAD game mods.
//!
//! Hooks the game's CoreCLR initialization and exposes it as a
//! `coreclr::Runtime`. Provides lifecycle pump setup, main-thread dispatch,
//! and scene tree traversal for safely calling managed methods from other threads.
//!
//! ```text
//! use std::stub::godot;
//!
//! godot::hook_scene_tree();  // from `ctor`: runs the queue once a frame, in any game
//! let rt = godot::init(9)?;
//! godot::dispatch(|| { /* runs on game thread */ });
//! let root = godot::root();  // root Window node
//! ```

mod bindings;
mod dispatch;
#[cfg(target_arch = "x86_64")]
mod frame_pump;
mod image;
mod init;
mod lifecycle;
mod scene;

use facet::Facet;
use xur_runtime::Registry;

#[derive(Facet)]
#[repr(C)]
// A script reads what `Failed` carries, through reflection.
#[allow(dead_code)]
pub(super) enum GodotError {
    NullPointer,
    Failed(String),
}

pub(crate) fn register(registry: &Registry) {
    bindings::register(registry);
    registry.lazy_module("std::stub::godot", |m| {
        m.reflect_type::<GodotError>(GodotError::SHAPE.type_identifier);
        // `init` returns that module's runtime, and nodes are its objects: a
        // type nobody registered can't be given to a script that names only
        // this module.
        m.registry()
            .try_expand(&["std", "stub", "coreclr"].map(String::from));

        init::register(m);
        lifecycle::register(m);
        dispatch::register(m);
        scene::register(m);
        image::register(m);

        // The reflected hao_runtime/godot types, registered into this same
        // module (previously a separate `std::stub::re::godot`).
        let registry = m.registry();
        xur_std::reflect::walk::register(
            registry,
            m,
            &hao_godot::reflect::roots(),
            |shape| {
                let path = shape.module_path?;
                if path.starts_with("hao_runtime") || path.starts_with("hao_godot") {
                    Some("")
                } else {
                    None
                }
            },
            &[],
        );
    });
}

/// The name CoreCLR's P/Invoke resolver finds the stub's library by.
#[cfg(all(unix, target_arch = "x86_64"))]
fn detect_lib_name() -> String {
    // CoreCLR's P/Invoke resolver calls dlopen() with this name.
    // A path containing '/' is treated as a filesystem path (resolved
    // relative to cwd), which fails when the game's cwd differs from
    // where xur-stub was built.  A bare filename like "libxur_stub.so"
    // is searched by soname among already-loaded libraries — since
    // LD_PRELOAD already loaded us, dlopen finds us immediately.
    if let Ok(preload) = std::env::var("LD_PRELOAD")
        && let Some(path) = preload.split(':').find(|p| p.contains("xur_stub"))
    {
        if let Some(name) = path.rsplit('/').next()
            && !name.is_empty()
        {
            return name.to_string();
        }
        return path.to_string();
    }
    crate::ELF_LIBRARY_FILE_NAME.into()
}
