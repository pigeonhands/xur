use xur_runtime::Registry;

// Every registration below is gated on an engine feature; with none enabled
// (e.g. a minimal Windows build) `registry` goes unused, which is expected.
#[cfg_attr(
    not(any(
        feature = "il2cpp-runtime",
        feature = "il2cpp-unity",
        feature = "godot",
        feature = "hao-runtime",
        feature = "unreal"
    )),
    allow(unused_variables)
)]
pub(crate) fn register(registry: &Registry) {
    #[cfg(feature = "il2cpp-runtime")]
    registry.lazy_module("std::stub::re::il2cpp_runtime", |m| {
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

    #[cfg(feature = "il2cpp-unity")]
    registry.lazy_module("std::stub::re::unity", |m| {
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

    #[cfg(feature = "godot")]
    registry.lazy_module("std::stub::re::godot", |m| {
        let registry = m.registry();
        xur_std::reflect::walk::register(
            registry,
            m,
            &hao_godot::reflect::roots(),
            |shape| {
                let path = shape.module_path?;
                if path.starts_with("hao_runtime") {
                    Some("")
                } else {
                    None
                }
            },
            &[],
        );
    });
}
