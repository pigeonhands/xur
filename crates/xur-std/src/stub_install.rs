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

/// The stub's log file: emptied when a process has compiled its scripts, then
/// appended to.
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

/// The environment variable saying whether the stub writes to
/// [`LOG_FILE_PATH`], whatever a config's `log` says: not if it is `0`.
pub const LOG_VARIABLE: &str = "XUR_STUB_LOG";

/// The environment variable naming the programs a preloaded stub does
/// nothing in: file names separated by commas, in any case, with or without
/// `.exe`. It takes the place of [`DEFAULT_SKIPPED_PROGRAMS`]; set to nothing,
/// it has the stub run in every program.
pub const SKIPPED_PROGRAMS_VARIABLE: &str = "XUR_SKIP_LOAD";

/// The programs a preloaded stub does nothing in where
/// [`SKIPPED_PROGRAMS_VARIABLE`] isn't set: the crash reporters games start.
pub const DEFAULT_SKIPPED_PROGRAMS: &str =
    "crashpad_handler,UnityCrashHandler64,UnityCrashHandler32,CrashReportClient";

/// The system directories an installed stub library is looked for in, after
/// the directory of the tool looking and before `LD_LIBRARY_PATH`.
pub const SYSTEM_LIBRARY_DIRECTORIES: &[&str] = &["/usr/lib", "/usr/local/lib", "/usr/lib/xur"];
