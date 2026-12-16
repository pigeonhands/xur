//! `std::stub::il2cpp_runtime` — the IL2CPP runtime's reflected types.
//!
//! Registers every type reachable from `hao_il2cpp_runtime`'s facet shapes as a
//! Xur type (previously `std::stub::re::il2cpp_runtime`). Distinct from the
//! hand-written binding at `std::stub::il2cpp`.

use xur_runtime::Registry;

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::il2cpp_runtime", |m| {
        let registry = m.registry();
        xur_std::reflect::walk::register(
            registry,
            m,
            hao_il2cpp_runtime::reflect::roots(),
            |shape| {
                let path = shape.module_path?;
                if path.starts_with("hao_il2cpp_runtime") {
                    Some("")
                } else {
                    None
                }
            },
            &[],
        );
    });
}
