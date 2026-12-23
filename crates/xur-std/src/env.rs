use std::str::FromStr;

use facet::Facet;
use xur_runtime::{Raise, Registry, RunResult, RuntimeError, XurStr};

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

/// Whether the OS can hold a variable called `name`: not empty, and with no
/// `=` or NUL in it.
fn variable_name(name: &str) -> RunResult<()> {
    if name.is_empty() || name.contains(['=', '\0']) {
        return Err(RuntimeError::new(format!(
            "`{}` is not an environment variable name: it must not be empty or hold `=` or a NUL",
            name.escape_debug()
        )));
    }
    Ok(())
}

pub(crate) fn register(registry: &Registry) {
    let mut m = registry.module("std::env");
    m.ty::<Os>();
    m.ty::<Arch>();
    m.ty::<Family>();
    m.function("os", os)
        .function("arch", arch)
        .function("family", family)
        .named_function("get", &["name"], |name: XurStr| std::env::var(&*name).ok())
        .named_function(
            "set",
            &["name", "value"],
            |name: XurStr, value: XurStr| -> Raise<()> {
                Raise(variable_name(&name).and_then(|()| {
                    if value.contains('\0') {
                        return Err(RuntimeError::new(
                            "an environment variable's value cannot hold a NUL character",
                        ));
                    }
                    // SAFETY: changing the environment races with other
                    // threads reading it. Scripts control their own
                    // threading; this is the trade-off a scripting language
                    // makes for having `env::set` at all.
                    unsafe { std::env::set_var(&*name, &*value) };
                    Ok(())
                }))
            },
        )
        .named_function("remove", &["name"], |name: XurStr| -> Raise<()> {
            Raise(variable_name(&name).map(|()| {
                // SAFETY: as for `set`.
                unsafe { std::env::remove_var(&*name) };
            }))
        })
        // A name or value that is not Unicode is shown with replacement
        // characters rather than left out.
        .function("vars", || {
            std::env::vars_os()
                .map(|(name, value)| {
                    vec![
                        name.to_string_lossy().into_owned(),
                        value.to_string_lossy().into_owned(),
                    ]
                })
                .collect::<Vec<_>>()
        })
        .function("current_dir", || {
            std::env::current_dir()
                .map(|p| p.display().to_string())
                .map_err(crate::io::Error::from)
        })
        .function("home_dir", || {
            std::env::home_dir().and_then(|home| home.into_os_string().into_string().ok())
        })
        .function("exe_path", || {
            std::env::current_exe()
                .map(|p| p.display().to_string())
                .ok()
        });
}
