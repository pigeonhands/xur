//! Which cargo feature of xur-std provides each module, for generated docs.

/// The cargo feature that provides the module at `path` (`std::fs` →
/// `fs`), or `None` for modules that are always there.
pub fn module_feature(path: &str) -> Option<&'static str> {
    MODULE_FEATURES
        .iter()
        .filter(|(prefix, _)| path == *prefix || path.starts_with(&format!("{prefix}::")))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|&(_, feature)| feature)
}

/// Module path prefixes and their features; the longest match wins.
const MODULE_FEATURES: &[(&str, &str)] = &[
    ("std::cli", "cli"),
    ("std::datetime", "datetime"),
    ("std::decimal", "rust_decimal"),
    ("std::env", "env"),
    ("std::fs", "fs"),
    // The widgets; the `gui` feature adds the desktop window on top.
    ("std::gui", "egui-widgets"),
    ("std::hash", "hash"),
    ("std::http", "http-api"),
    ("std::json", "json"),
    ("std::log", "log"),
    ("std::native", "native"),
    ("std::net", "net"),
    ("std::process", "process"),
    ("std::ptr", "ptr"),
    ("std::random", "random"),
    ("std::regex", "regex"),
    ("std::thread", "thread"),
    ("std::time", "time"),
    ("std::re::asm", "re-asm"),
    ("std::re::dotnet", "re-dotnet"),
    ("std::re::dotnet::il2cpp", "re-dotnet-il2cpp"),
    ("std::re::dotnet::runtime", "re-dotnet-runtime"),
    ("std::re::dotnet::vm", "re-dotnet-vm"),
    ("std::re::dotnet::obf", "re-dotnet-obf"),
    ("std::re::dotnet::deob", "re-dotnet-deob"),
    ("std::re::dotnet::nuget", "re-dotnet-nuget"),
    ("std::re::elf", "re-image"),
    ("std::re::pe", "re-image"),
    ("std::re::proc", "re-proc"),
];

#[cfg(test)]
mod tests {
    use super::{MODULE_FEATURES, module_feature};

    #[test]
    fn every_listed_feature_is_one_the_crate_has() {
        let manifest = include_str!("../Cargo.toml");
        let features = manifest
            .split_once("[features]")
            .and_then(|(_, rest)| rest.split_once("[dependencies]"))
            .map(|(features, _)| features)
            .unwrap();
        for (module, feature) in MODULE_FEATURES {
            assert!(
                features
                    .lines()
                    .any(|line| line.split('=').next().map(str::trim) == Some(*feature)),
                "{module}: no feature `{feature}`"
            );
        }
    }

    #[test]
    fn the_longest_prefix_wins() {
        assert_eq!(module_feature("std::fs"), Some("fs"));
        assert_eq!(module_feature("std::re::dotnet::sig"), Some("re-dotnet"));
        assert_eq!(
            module_feature("std::re::dotnet::il2cpp::binary"),
            Some("re-dotnet-il2cpp")
        );
        assert_eq!(module_feature("std::re::dotnet::vm"), Some("re-dotnet-vm"));
        assert_eq!(
            module_feature("std::re::dotnet::obf"),
            Some("re-dotnet-obf")
        );
        assert_eq!(
            module_feature("std::re::dotnet::deob"),
            Some("re-dotnet-deob")
        );
        assert_eq!(module_feature("std::native"), Some("native"));
        assert_eq!(module_feature("std::gui"), Some("egui-widgets"));
        assert_eq!(module_feature("std::fmt"), None);
        assert_eq!(module_feature("std::fsx"), None);
    }
}
