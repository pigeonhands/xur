use xur_runtime::Registry;

pub(crate) fn register(registry: &Registry) {
    registry
        .module("std::re")
        .named_function("demangle", &["name"], |name: String| {
            rekit::demangle::demangle(&name)
        })
        .named_function("demangle_itanium", &["name"], |name: String| {
            rekit::demangle::demangle_itanium(&name)
        })
        .named_function("demangle_msvc", &["name"], |name: String| {
            rekit::demangle::demangle_msvc(&name)
        });
}
