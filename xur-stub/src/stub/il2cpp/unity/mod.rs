//! `std::stub::il2cpp::unity` — the IL2CPP Unity engine surface.
//!
//! `std::stub::il2cpp::unity` itself is the runtime's reflected types (registered by
//! walking `hao_il2cpp_unity`'s facet shapes); [`time`] exposes `Time.timeScale`
//! and friends at `std::stub::il2cpp::unity::time`; [`egui`] the in-game overlay at
//! `std::stub::il2cpp::unity::egui`.

#[cfg(feature = "egui")]
pub(crate) mod egui;
#[cfg(feature = "il2cpp-unity")]
mod time;

use xur_runtime::Registry;

pub(crate) fn register(registry: &Registry) {
    #[cfg(feature = "il2cpp-unity")]
    {
        registry.lazy_module("std::stub::il2cpp::unity", |m| {
            let registry = m.registry();
            xur_std::reflect::walk::register(
                registry,
                m,
                hao_il2cpp_unity::reflect::roots(),
                |shape| {
                    let path = shape.module_path?;
                    if path.starts_with("hao_il2cpp_unity") {
                        Some("")
                    } else {
                        None
                    }
                },
                &[],
            );
        });
        time::register(registry);
    }
    #[cfg(feature = "egui")]
    egui::register(registry);
}
