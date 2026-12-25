//! The xur script VM as a shared library that runs inside another process.
//!
//! Loaded with `LD_PRELOAD` (or injected into a running process), the stub
//! compiles the scripts it finds, runs each one's `ctor()` and then its
//! `stub_main()` (or `main()`), all on threads of its own: loading it never
//! blocks the host. Scripts reach the host through the `std::stub` modules,
//! each behind a cargo feature ([`MODULE_FEATURES`]): hooks on native
//! functions, the CoreCLR, Mono and IL2CPP runtimes, the Godot, Unity and
//! Unreal engines, and an in-game overlay.
//!
//! # What is the stub's, and what is not
//!
//! The stub is the Xur side: it loads and runs scripts, and turns their
//! values, closures and errors into what the libraries it is built on take and
//! give. What a module does to the host is done there, for Rust code to use
//! without the stub:
//!
//! - `hooking` writes and removes the hooks of `std::stub::hooking`, and
//!   refuses one on code it wasn't made for, as when two hooks on a function
//!   are applied or removed out of order;
//! - `hao-runtime` attaches to CoreCLR and Mono, holds objects by handle, makes
//!   the calls that catch what a method throws, and keeps the code of a hooked
//!   method from being replaced when .NET compiles the method again;
//! - `hao-godot` runs work once a frame on the main thread of any Godot .NET
//!   game, and `hao-il2cpp-runtime`, `hao-il2cpp-unity` and `hao-mono-unity` do
//!   the same kind of work for Unity;
//! - `runga` draws the overlay, and `unrealkit` reads Unreal's objects.
//!
//! What is here is what a script sees: a Xur function as a detour, the call
//! object, the proxy attributes, and the log.
//!
//! # Where scripts come from
//!
//! In order: the file or directory named by `XUR_STUB_PATH`; the path in a
//! `xur-script` file next to the host's executable; an `xur` directory next
//! to it. An injector can instead hand a path to `xur_stub_run` once the stub
//! is loaded.
//!
//! # Where it does nothing
//!
//! A preloaded library is loaded into every program the host starts as well.
//! In the crash reporters games start ([`DEFAULT_SKIPPED_PROGRAMS`]) the stub
//! does nothing; `XUR_SKIP_LOAD` names other programs instead, separated by
//! commas, or none.
//!
//! # The log
//!
//! [`LOG_FILE_PATH`] (`/tmp/xur-stub.log`) is emptied once the stub has compiled
//! scripts to run, and gets a line for each step from the start (scripts
//! compiled, started, their errors), each also written to stderr. A process
//! the stub is loaded into but runs no script in, such as a launcher's wrapper
//! around the game, leaves the log of the one that does as it is. An error that has no caller to return to (a hook's, a queued
//! callback's, a script thread's that nothing joined) is written there too, and is a `tracing` error event for a
//! subscriber the script installed. A Rust panic is logged with its location
//! and a backtrace.
//!
//! On Unix a fatal signal (`SIGSEGV`, `SIGBUS`, `SIGABRT`) is logged with
//! its registers and the module it happened in, and then passed to whatever
//! handled it before the stub was loaded: the host's own handling of the
//! signal is kept.
//!
//! # As a library
//!
//! Nothing runs at load without the `init` feature, or when the crate is
//! linked into an executable rather than loaded as a shared library. A tool
//! that documents or checks scripts links the crate and calls
//! [`register_modules`] to get the same `std::stub` modules in its own
//! registry. The names the library is installed by ([`LOG_FILE_PATH`],
//! [`ELF_LIBRARY_FILE_NAME`], …) are exported for tools that load it.
//!
//! ```
//! use std::path::Path;
//!
//! use xur_resolve::Program;
//! use xur_span::MemoryFileLoader;
//!
//! let source = r#"
//!     use std::stub::hooking;
//!     fn stub_main() -> Result<()> {
//!         hooking::by_name("getenv", |name: i64| -> Option<i64> { None })?.apply()?;
//!         Ok(())
//!     }"#;
//!
//! let registry = xur_std::registry();
//! xur_stub::register_modules(&registry);
//! let (_program, diagnostics) = Program::load(
//!     Path::new("mod.xur"),
//!     Box::new(MemoryFileLoader::new([("mod.xur", source)])),
//!     Box::new(registry),
//!     Some(xur_std::PRELUDE),
//! )
//! .unwrap();
//! assert!(diagnostics.is_empty());
//! ```

use std::ffi::{CStr, c_void};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use xur_resolve::Program;
use xur_runtime::Registry;
use xur_span::RealFileLoader;
use xur_vm::Vm;

mod crash;
mod jit_events;
mod loaded_library;
mod log_file;
mod skipped_program;
mod stub;

pub use stub::{MODULE_FEATURES, register as register_modules};

/// The names this library is installed and found by, shared with the tools
/// that load it: defined in [`xur_std::stub_install`], which a tool can read
/// without linking the stub.
pub use xur_std::stub_install::{
    DEFAULT_SKIPPED_PROGRAMS, ELF_LIBRARY_FILE_NAME, LOG_FILE_PATH, LOG_FILE_PATH_C,
    PE_LIBRARY_FILE_NAME, RUN_SCRIPT_SYMBOL, SCRIPT_PATH_VARIABLE, SKIPPED_PROGRAMS_VARIABLE,
    SYSTEM_LIBRARY_DIRECTORIES,
};

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;

const STACK_SIZE: usize = 256 << 20;

/// The log file. A process that turns out to run no script leaves it as it is.
static LOG_FILE: log_file::LogFile = log_file::LogFile::new(LOG_FILE_PATH);

/// Writes one line to the log file and to stderr.
fn log(msg: std::fmt::Arguments<'_>) {
    eprintln!("[xur-stub] {msg}");
    LOG_FILE.write_line(format_args!("[xur-stub] {msg}"));
}

/// Says in the log, which may be another process's, why this one runs no
/// script.
fn log_nothing_to_run(msg: std::fmt::Arguments<'_>) {
    eprintln!("[xur-stub] {msg}");
    LOG_FILE.add_line(format_args!("[xur-stub] {msg}"));
}

/// Reports an error nothing can return to its caller (a hook's, a queued
/// callback's, a script thread's that nothing joined): a line in the stub log, which needs no set-up to be seen, and
/// a `tracing` error event for a subscriber the script installed.
pub(crate) fn log_error(msg: std::fmt::Arguments<'_>) {
    log(format_args!("error: {msg}"));
    tracing::error!("{msg}");
}

/// Logs something that is wrong only if a script goes on to do what the
/// message names. Used by the hooks a script has a `Call` of.
#[cfg(any(feature = "hao-runtime", feature = "mono"))]
pub(crate) fn log_warning(msg: std::fmt::Arguments<'_>) {
    log(format_args!("warning: {msg}"));
    tracing::warn!("{msg}");
}

/// Compiled script ready to run.
struct Script {
    vm: Vm,
    path: PathBuf,
}

#[cfg_attr(feature = "init", ctor::ctor(unsafe))]
#[cfg_attr(not(feature = "init"), allow(dead_code))]
fn init() {
    // Linked into a tool's own executable, this constructor is not the start
    // of a stub: the tool's output, panics and signals are its own.
    if !loaded_library::loaded_as_a_library() {
        return;
    }
    // Before anything else: the log is the game's.
    if skipped_program::is_skipped() {
        return;
    }
    xur_std::set_invoked_by("stub");
    LOG_FILE.hold();
    crash::install_crash_handler();
    // Log Rust panics (message, location, backtrace) to the log file. A panic that
    // crosses the FFI boundary (or panic=abort) ends in abort() → SIGABRT, where
    // the signal handler only has registers; this captures *what* panicked.
    std::panic::set_hook(Box::new(|info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".into());
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<non-string panic>");
        let bt = std::backtrace::Backtrace::force_capture();
        log(format_args!("PANIC at {loc}: {msg}\n{bt}"));
        // The process may be about to end.
        LOG_FILE.release();
    }));
    log(format_args!("init"));
    stub::at_load();

    // Only auto-run scripts when a source is configured here: the LD_PRELOAD
    // path, via XUR_STUB_PATH, a `xur-script` pointer file, or an `xur` dir
    // next to the host. When injected at attach-time there is no source — the
    // script is handed over later through xur_stub_run — so return promptly
    // and let the host keep running.
    let dir = match script_dir() {
        Ok(d) => d,
        Err(e) => {
            log_nothing_to_run(format_args!("{e}"));
            return;
        }
    };

    spawn_pipeline("xur-stub", dir);
}

/// Compile every script under `path`, run their `ctor()`s, then launch their
/// `main()`s — all on one big-stack background thread. Returns immediately and
/// never blocks the caller.
///
/// Blocking the caller is forbidden: `init` runs as the LD_PRELOAD startup
/// constructor and, on Windows, as the stub's DllMain holding the loader lock —
/// waiting there deadlocks the loader, since the thread we spawn can't start
/// (its DLL_THREAD_ATTACH needs that same lock) until we return, hanging the
/// game mid-load. Consequently `ctor()` is not guaranteed to finish before the
/// game's `main()`; that ordering can't be provided on Windows anyway, so no
/// cross-platform payload should rely on it. A payload that must act before a
/// specific game call should hook that call rather than depend on constructor
/// timing — `ctor()` runs a moment after we return, long before an overlay's
/// first present, which is early enough in practice.
fn spawn_pipeline(thread_name: &'static str, path: PathBuf) {
    let spawned = thread::Builder::new()
        .name(thread_name.to_owned())
        .stack_size(STACK_SIZE)
        .spawn(move || {
            stub::before_scripts_are_compiled();
            let compiled = compile_scripts_from(&path);
            // A launcher's wrapper has started the next program by now, and
            // most programs a game starts have ended: the log is this one's.
            LOG_FILE.start();
            let scripts = match compiled {
                Ok(s) => {
                    log(format_args!("compiled {} script(s)", s.len()));
                    s
                }
                Err(e) => {
                    log(format_args!("{e}"));
                    return;
                }
            };
            stub::before_scripts_run();
            run_ctors(&scripts);
            spawn_mains(scripts);
        });
    if let Err(e) = spawned {
        log(format_args!("failed to spawn {thread_name} thread: {e}"));
    }
}

/// Injection entry point, called via procodile's `execute_remote_detached`
/// (a remote `pthread_create`). `arg` points at a NUL-terminated `.xur` path
/// (a file or directory) written into this process by the injector. Spawns the
/// stub's big-stack worker — the VM needs far more stack than the injector's
/// pthread has — then returns immediately so the remote thread exits.
///
/// # Safety
/// `arg` must be null, or a valid pointer to a NUL-terminated UTF-8 path that
/// stays valid until this call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xur_stub_run(arg: *mut c_void) -> *mut c_void {
    if arg.is_null() {
        log(format_args!("xur_stub_run: null path"));
        return std::ptr::null_mut();
    }
    let path = match unsafe { CStr::from_ptr(arg as *const std::ffi::c_char) }.to_str() {
        Ok(s) => PathBuf::from(s),
        Err(e) => {
            log(format_args!("xur_stub_run: invalid path: {e}"));
            return std::ptr::null_mut();
        }
    };

    log(format_args!("inject: running {}", path.display()));
    spawn_pipeline("xur-inject", path);

    std::ptr::null_mut()
}

fn compile_scripts_from(path: &Path) -> Result<Vec<Script>, String> {
    let paths = find_scripts(path)?;
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut scripts = Vec::new();
    for path in paths {
        match compile_script(&path) {
            Ok(vm) => scripts.push(Script { vm, path }),
            Err(e) => log(format_args!("{}: {e}", path.display())),
        }
    }
    Ok(scripts)
}

/// Loads the script file `path` as a program of its own. Its project root,
/// where `use ::name;` looks for `name.xur`, is the directory the file is
/// in: the directory the stub was pointed at, or that of the file it was
/// pointed at.
fn compile_script(path: &Path) -> Result<Vm, String> {
    let registry = make_registry();
    let natives = Box::new(Arc::clone(&registry));
    let (program, diags) = Program::load(
        path,
        Box::new(RealFileLoader),
        natives,
        Some(xur_std::PRELUDE),
    )
    .map_err(|e| e.to_string())?;

    if !diags.is_empty() {
        for d in &diags {
            log(format_args!("{}: {d}", path.display()));
        }
        return Err(format!("{} compile error(s)", diags.len()));
    }

    let vm = Vm::new(program, registry, Box::new(io::stderr()));
    vm.set_unjoined_thread_errors(Box::new(|error| {
        log_error(format_args!("thread error: {error}"));
    }));
    jit_events::install(&vm, path);
    // Scripts run on the game's threads, where a call that waits for the
    // compiler is a hitch: hot code is compiled on a thread of its own
    // unless `XUR_JIT=sync` asks for the calling thread.
    #[cfg(feature = "jit-background")]
    vm.set_jit_thread(xur_vm::JitThread::from_env_or(
        xur_vm::JitThread::Background,
    ));
    Ok(vm)
}

/// Run each script's `ctor()` synchronously on the current thread.
fn run_ctors(scripts: &[Script]) {
    for script in scripts {
        if let Some(Err(e)) = script.vm.run_fn("ctor") {
            log(format_args!(
                "{}: ctor: {}",
                script.path.display(),
                e.message()
            ));
        }
    }
}

/// Spawn each script's main on its own big-stack thread. These can block
/// forever (e.g. egui overlays) without blocking the caller.
fn spawn_mains(scripts: Vec<Script>) {
    for script in scripts {
        log(format_args!("starting {}", script.path.display()));
        thread::Builder::new()
            .name(format!("xur:{}", script.path.display()))
            .stack_size(STACK_SIZE)
            .spawn(move || {
                if let Err(e) = run_main(&script) {
                    log(format_args!("{}: {e}", script.path.display()));
                }
            })
            .ok();
    }
}

fn run_main(script: &Script) -> Result<(), String> {
    log(format_args!("run_main: entering stub_main"));
    // Prefer stub_main() so a script can serve as both a CLI
    // program and a stub payload.
    let result = match script.vm.run_fn("stub_main") {
        Some(r) => r,
        None => script.vm.run_main(),
    };
    log(format_args!("run_main: stub_main returned"));
    result
        .map(|_| ())
        .map_err(|e| format!("runtime error: {}", e.message()))
}

fn script_dir() -> Result<PathBuf, String> {
    if let Ok(path) = std::env::var(SCRIPT_PATH_VARIABLE) {
        let p = PathBuf::from(path);
        if p.is_dir() || p.is_file() {
            return Ok(p);
        }
        return Err(format!("{SCRIPT_PATH_VARIABLE}={}: not found", p.display()));
    }
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dir = exe.parent().ok_or("cannot determine exe directory")?;
    resolve_from_dir(dir)
}

/// Resolve the script source from the stub's own directory, without consulting
/// `XUR_STUB_PATH`. In order:
///
/// 1. A `xur-script` pointer file — its (trimmed) contents is a path to the
///    real script or directory, absolute or relative to `dir`. This lets an
///    injected stub run a script elsewhere (e.g. a repo checkout) without
///    setting an environment variable, which is awkward through a launcher.
/// 2. A `xur/` directory next to the stub.
fn resolve_from_dir(dir: &Path) -> Result<PathBuf, String> {
    let pointer = dir.join("xur-script");
    if pointer.is_file() {
        let contents = std::fs::read_to_string(&pointer)
            .map_err(|e| format!("reading {}: {e}", pointer.display()))?;
        let target = contents.trim();
        if target.is_empty() {
            return Err(format!("{}: empty pointer file", pointer.display()));
        }
        let p = PathBuf::from(target);
        let p = if p.is_absolute() { p } else { dir.join(p) };
        if p.is_dir() || p.is_file() {
            return Ok(p);
        }
        return Err(format!(
            "{} points at {}: not found",
            pointer.display(),
            p.display()
        ));
    }

    let xur_dir = dir.join("xur");
    if xur_dir.is_dir() {
        Ok(xur_dir)
    } else {
        Err(format!(
            "no scripts: set {SCRIPT_PATH_VARIABLE}, add a `xur-script` file, or create {}",
            xur_dir.display()
        ))
    }
}

fn find_scripts(path: &Path) -> Result<Vec<PathBuf>, String> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }

    let main_script = path.join("main.xur");
    if main_script.is_file() {
        // if there is a main.xur, just load and run that.
        // else run every script in the dir
        return Ok(vec![main_script]);
    }

    let entries =
        std::fs::read_dir(path).map_err(|e| format!("read_dir {}: {e}", path.display()))?;
    let mut scripts: Vec<_> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "xur"))
        .collect();
    scripts.sort();
    Ok(scripts)
}

fn make_registry() -> Arc<Registry> {
    Arc::new({
        let r = xur_std::registry();
        stub::register(&r);
        r
    })
}

#[cfg(test)]
mod tests;
