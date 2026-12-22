//! Browser versions of the `std` modules that xur-std leaves out when built
//! without its host-OS features (`fs`, `time`, `log`). Registered after
//! `xur::std::register`, under the same names.

mod fs;
mod log;
mod time;

use xur::runtime::Registry;

use crate::vfs::SharedFs;

pub use log::LogLevel;

/// Registers the modules, returning the log level the session resets
/// before each run.
pub fn register(registry: &Registry, fs: &SharedFs) -> LogLevel {
    fs::register(registry, fs);
    time::register(registry);
    log::register(registry)
}
