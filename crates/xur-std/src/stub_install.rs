//! The names an installed xur-stub goes by: its library file, the symbol an
//! injector calls, where its log is written and where its library is looked
//! for. The stub and the tools that load it (`xur stub`) both read them here,
//! so a tool need not link the stub to find it.
//!
//! ```
//! use xur_std::stub_install::{ELF_LIBRARY_FILE_NAME, LOG_FILE_PATH, RUN_SCRIPT_SYMBOL};
//!
//! assert_eq!(ELF_LIBRARY_FILE_NAME, "libxur_stub.so");
//! assert_eq!(RUN_SCRIPT_SYMBOL, "xur_stub_run");
//! assert!(LOG_FILE_PATH.ends_with("xur-stub.log"));
//! ```

use std::ffi::CStr;

/// The stub's log file, as a C string (for code that can only call `open`).
pub const LOG_FILE_PATH_C: &CStr = c"/tmp/xur-stub.log";

/// The stub's log file: emptied when the stub loads, then appended to.
pub const LOG_FILE_PATH: &str = match LOG_FILE_PATH_C.to_str() {
    Ok(path) => path,
    Err(_) => panic!("the log path is not UTF-8"),
};

/// The stub's library file name (and soname) on ELF platforms.
pub const ELF_LIBRARY_FILE_NAME: &str = "libxur_stub.so";

/// The stub's library file name on Windows.
pub const PE_LIBRARY_FILE_NAME: &str = "xur_stub.dll";

/// The symbol the stub exports for an injector: called with the address of a
/// NUL-terminated script path, it compiles and runs that script.
pub const RUN_SCRIPT_SYMBOL: &str = "xur_stub_run";

/// The environment variable naming the script file or directory a preloaded
/// stub runs.
pub const SCRIPT_PATH_VARIABLE: &str = "XUR_STUB_PATH";

/// The system directories an installed stub library is looked for in, after
/// the directory of the tool looking and before `LD_LIBRARY_PATH`.
pub const SYSTEM_LIBRARY_DIRECTORIES: &[&str] = &["/usr/lib", "/usr/local/lib", "/usr/lib/xur"];
