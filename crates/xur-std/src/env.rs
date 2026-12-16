use std::str::FromStr;

use facet::Facet;
use xur_runtime::{Registry, XurStr};

/// The operating system xur was built for, as `std::env::os()` reports it.
#[derive(Facet, Clone, PartialEq, strum::EnumString, strum::Display)]
#[strum(serialize_all = "lowercase")]
#[repr(C)]
#[allow(dead_code)]
enum Os {
    Linux,
    Macos,
    Windows,
    Ios,
    Android,
    Freebsd,
    Openbsd,
    Netbsd,
    Dragonfly,
    Solaris,
    /// Any target `std::env::consts::OS` reports that is not listed above.
    #[strum(default)]
    Other(String),
}

/// The processor architecture xur was built for, as `std::env::arch()` reports.
#[derive(Facet, Clone, PartialEq, strum::EnumString, strum::Display)]
#[strum(serialize_all = "lowercase")]
#[repr(C)]
#[allow(dead_code, non_camel_case_types)]
enum Arch {
    X86,
    X86_64,
    Arm,
    Aarch64,
    Wasm32,
    Riscv64,
    Powerpc64,
    S390x,
    /// Any target `std::env::consts::ARCH` reports that is not listed above.
    #[strum(default)]
    Other(String),
}

/// The OS family xur was built for, as `std::env::family()` reports it.
#[derive(Facet, Clone, PartialEq, strum::EnumString, strum::Display)]
#[strum(serialize_all = "lowercase")]
#[repr(C)]
#[allow(dead_code)]
enum Family {
    Unix,
    Windows,
    Wasm,
    /// Any target `std::env::consts::FAMILY` reports that is not listed above.
    #[strum(default)]
    Other(String),
}

fn os() -> Os {
    Os::from_str(std::env::consts::OS)
        .unwrap_or_else(|_| Os::Other(std::env::consts::OS.to_owned()))
}

fn arch() -> Arch {
    Arch::from_str(std::env::consts::ARCH)
        .unwrap_or_else(|_| Arch::Other(std::env::consts::ARCH.to_owned()))
}

fn family() -> Family {
    Family::from_str(std::env::consts::FAMILY)
        .unwrap_or_else(|_| Family::Other(std::env::consts::FAMILY.to_owned()))
}

pub(crate) fn register(registry: &Registry) {
    registry
        .module("std::env")
        .shape_ty::<Os>()
        .shape_ty::<Arch>()
        .shape_ty::<Family>()
        .function("os", os)
        .function("arch", arch)
        .function("family", family)
        .named_function("get", &["name"], |name: XurStr| std::env::var(&*name).ok())
        .named_function("set", &["name", "value"], |name: XurStr, value: XurStr| {
            // Safety: xur scripts control their own threading; this is the
            // expected trade-off for a scripting language.
            unsafe { std::env::set_var(&*name, &*value) };
        })
        .named_function("remove", &["name"], |name: XurStr| {
            unsafe { std::env::remove_var(&*name) };
        })
        .function("vars", || {
            std::env::vars()
                .map(|(k, v)| vec![k, v])
                .collect::<Vec<_>>()
        })
        .function("current_dir", || {
            std::env::current_dir()
                .map(|p| p.display().to_string())
                .map_err(crate::io::Error::from)
        })
        .function("home_dir", || std::env::var("HOME").ok())
        .function("exe_path", || {
            std::env::current_exe()
                .map(|p| p.display().to_string())
                .ok()
        });
}
