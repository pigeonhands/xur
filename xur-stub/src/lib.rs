use std::ffi::{CStr, c_void};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use xur_resolve::Program;
use xur_runtime::Registry;
use xur_span::RealFileLoader;
use xur_vm::Vm;

mod jit_events;
mod stub;

pub use stub::{MODULE_FEATURES, register as register_modules};

const STACK_SIZE: usize = 256 << 20;
const LOG_PATH: &str = "/tmp/xur-stub.log";

fn init_logging() {
    let _ = std::fs::write(LOG_PATH, b"");
}

#[cfg(unix)]
fn install_crash_handler() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = crash_signal_handler as *const () as usize;
        sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigaction(libc::SIGSEGV, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGBUS, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGABRT, &sa, std::ptr::null_mut());
    }
}

#[cfg(unix)]
unsafe extern "C" fn crash_signal_handler(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    _ctx: *mut libc::c_void,
) {
    use std::io::Write;

    let fault_addr = if info.is_null() {
        0u64
    } else {
        unsafe { (*info).si_addr() as u64 }
    };
    let sig_name = match sig {
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGBUS => "SIGBUS",
        libc::SIGABRT => "SIGABRT",
        _ => "SIGNAL",
    };

    // Extract rip and registers from platform-specific ucontext.
    #[cfg(target_os = "linux")]
    let (rip, reg_dump) = {
        if _ctx.is_null() {
            (0u64, String::new())
        } else {
            let uctx = _ctx as *const libc::ucontext_t;
            let regs = unsafe { &(*uctx).uc_mcontext.gregs };
            let rip = regs[libc::REG_RIP as usize] as u64;
            let dump = format!(
                "[xur-stub]   rdi=0x{:x} rsi=0x{:x} rdx=0x{:x} rcx=0x{:x}\n\
                 [xur-stub]   r8=0x{:x} r9=0x{:x} rax=0x{:x} rbx=0x{:x}\n\
                 [xur-stub]   rsp=0x{:x} rbp=0x{:x}\n",
                regs[libc::REG_RDI as usize] as u64,
                regs[libc::REG_RSI as usize] as u64,
                regs[libc::REG_RDX as usize] as u64,
                regs[libc::REG_RCX as usize] as u64,
                regs[libc::REG_R8 as usize] as u64,
                regs[libc::REG_R9 as usize] as u64,
                regs[libc::REG_RAX as usize] as u64,
                regs[libc::REG_RBX as usize] as u64,
                regs[libc::REG_RSP as usize] as u64,
                regs[libc::REG_RBP as usize] as u64,
            );
            (rip, dump)
        }
    };
    #[cfg(not(target_os = "linux"))]
    let (rip, reg_dump) = (0u64, String::new());

    let mut msg = format!(
        "\n[xur-stub] CRASH: {} at rip=0x{:x} fault_addr=0x{:x}\n",
        sig_name, rip, fault_addr,
    );
    msg.push_str(&reg_dump);

    if rip != 0
        && let Ok(handle) = procodile::ProcessHandle::open_current()
    {
        let addr: procodile::Address = (rip as usize).into();
        if let Ok(Some(region)) = handle.region_at(addr) {
            let path = region
                .path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<anonymous>".into());
            let base: usize = region.base.into();
            let offset = rip - base as u64;
            msg.push_str(&format!(
                "[xur-stub]   module: {} base=0x{:x} rip_offset=0x{:x}\n",
                path, base, offset,
            ));
        } else {
            msg.push_str("[xur-stub]   rip not in any mapped region (JIT code?)\n");
        }
    }

    // Walk the faulting thread's stack. In a SIGABRT handler the live stack is
    // abort -> raise -> <this handler>, so the frames below the handler are the
    // code that called abort() (the CLR's fatal path, a native assert, etc.).
    // The DWARF unwinder crosses the signal frame, so this reveals the real
    // culprit the register dump alone can't. Built with debuginfo, our own and
    // hao's frames resolve to name+file; stripped system libs show as addresses
    // that the module/base line above lets us map with addr2line.
    msg.push_str("[xur-stub]   --- backtrace (faulting thread) ---\n");
    let bt = std::backtrace::Backtrace::force_capture();
    for line in format!("{bt}").lines() {
        msg.push_str("[xur-stub]   ");
        msg.push_str(line);
        msg.push('\n');
    }

    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(LOG_PATH)
        .and_then(|mut f| f.write_all(msg.as_bytes()));
    unsafe {
        let _ = libc::write(2, msg.as_ptr() as *const _, msg.len());
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

#[cfg(not(unix))]
fn install_crash_handler() {}

fn log(msg: std::fmt::Arguments<'_>) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(LOG_PATH)
    {
        let _ = writeln!(f, "[xur-stub] {msg}");
    }
    tracing::info!("{msg}");
    eprintln!("[xur-stub] {msg}");
}

/// Compiled script ready to run.
struct Script {
    vm: Vm,
    path: PathBuf,
}

#[cfg_attr(feature = "init", ctor::ctor(unsafe))]
#[cfg_attr(not(feature = "init"), allow(dead_code))]
fn init() {
    xur_std::set_invoked_by("stub");
    init_logging();
    install_crash_handler();
    // Log Rust panics (message, location, backtrace) to LOG_PATH. A panic that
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
    }));
    log(format_args!("init"));

    // Only auto-run scripts when a source is configured here: the LD_PRELOAD
    // path, via XUR_STUB_PATH, a `xur-script` pointer file, or an `xur` dir
    // next to the host. When injected at attach-time there is no source — the
    // script is handed over later through xur_stub_run — so return promptly
    // and let the host keep running.
    let dir = match script_dir() {
        Ok(d) => d,
        Err(e) => {
            log(format_args!("{e}"));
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
            let scripts = match compile_scripts_from(&path) {
                Ok(s) => {
                    log(format_args!("compiled {} script(s)", s.len()));
                    s
                }
                Err(e) => {
                    log(format_args!("{e}"));
                    return;
                }
            };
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
    jit_events::install(&vm, path);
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
    if let Ok(path) = std::env::var("XUR_STUB_PATH") {
        let p = PathBuf::from(path);
        if p.is_dir() || p.is_file() {
            return Ok(p);
        }
        return Err(format!("XUR_STUB_PATH={}: not found", p.display()));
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
            "no scripts: set XUR_STUB_PATH, add a `xur-script` file, or create {}",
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
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use xur_resolve::Program;
    use xur_span::MemoryFileLoader;

    use super::{make_registry, resolve_from_dir};

    // A fresh, empty temp directory unique to this test call, nested under one
    // per-process parent so all test scratch dirs live in a single place.
    fn unique_tmp() -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir()
            .join(format!("xur-stub-test-{}", std::process::id()))
            .join(n.to_string());
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolve_from_dir_cases() {
        let dir = unique_tmp();

        // Nothing configured -> error naming the options.
        let err = resolve_from_dir(&dir).unwrap_err();
        assert!(err.contains("xur-script"), "{err}");

        // A `xur/` directory next to the stub is used as a fallback.
        let xur_dir = dir.join("xur");
        std::fs::create_dir_all(&xur_dir).unwrap();
        assert_eq!(resolve_from_dir(&dir).unwrap(), xur_dir);

        // A `xur-script` pointer file takes precedence and can point elsewhere.
        let target = dir.join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        let pointer = dir.join("xur-script");
        std::fs::write(&pointer, format!("{}\n", target.display())).unwrap();
        assert_eq!(resolve_from_dir(&dir).unwrap(), target);

        // Relative pointer resolves against the stub's directory, and may name
        // a file directly.
        std::fs::write(target.join("main.xur"), "fn main() {}").unwrap();
        std::fs::write(&pointer, "elsewhere/main.xur").unwrap();
        assert_eq!(resolve_from_dir(&dir).unwrap(), target.join("main.xur"));

        // Empty pointer, and a pointer at a missing path, both error.
        std::fs::write(&pointer, "   \n").unwrap();
        assert!(resolve_from_dir(&dir).unwrap_err().contains("empty"));
        std::fs::write(&pointer, "/no/such/path/here").unwrap();
        assert!(resolve_from_dir(&dir).unwrap_err().contains("not found"));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn compile(name: &str, src: &str) {
        compile_files(&[(name, src)]);
    }

    fn compile_files(files: &[(&str, &str)]) {
        let registry = make_registry();
        let root = files[0].0;
        let loader = MemoryFileLoader::new(files.iter().copied());
        let (program, diags) = Program::load(
            Path::new(root),
            Box::new(loader),
            Box::new(Arc::clone(&registry)),
            Some(xur_std::PRELUDE),
        )
        .unwrap();
        let messages: Vec<_> = diags.iter().map(|d| d.message.as_str()).collect();
        assert!(diags.is_empty(), "{root}: {messages:#?}");

        // Compiling resolves names but not members: a misspelt field or a
        // method called with the wrong argument types only fails when the game
        // runs that line. The type checker catches those here.
        let items = xur_resolve::ItemIndex::new(&program);
        let types = xur_types::check_program_with(
            &program,
            &items,
            &registry,
            xur_types::Options { strict: false },
        );
        let errors = types.diagnostics(&program, &registry, xur_errors::Level::Error);
        let messages: Vec<_> = errors.iter().map(|d| d.message.as_str()).collect();
        assert!(errors.is_empty(), "{root}: type errors: {messages:#?}");
    }

    #[test]
    fn examples_compile() {
        compile("hello.xur", include_str!("../example/hello.xur"));
        compile("tracing.xur", include_str!("../example/tracing.xur"));
        compile("hooking.xur", include_str!("../example/hooking.xur"));
        compile(
            "game_inspector.xur",
            include_str!("../example/game_inspector.xur"),
        );
        compile("godot.xur", include_str!("../example/godot.xur"));
        compile(
            "megabonk_discover.xur",
            include_str!("../example/megabonk_discover.xur"),
        );
        // `std::re::dotnet` / `re::elf` / `re::asm::x86` static analysis — no live
        // stub module, so they compile under the base registry.
        compile(
            "megabonk_disasm.xur",
            include_str!("../example/megabonk_disasm.xur"),
        );
        compile(
            "sts2_discover.xur",
            include_str!("../example/sts2_discover.xur"),
        );
        compile(
            "sts2/discover.xur",
            include_str!("../example/sts2/discover.xur"),
        );
        // RoR2 is a Mono game: discovery reads its managed assemblies via
        // `std::re::dotnet` (no live stub module), like the sts2 discover above.
        compile(
            "ror2_discover.xur",
            include_str!("../example/ror2_discover.xur"),
        );
    }

    #[test]
    #[cfg(feature = "il2cpp-runtime")]
    fn il2cpp_examples_compile() {
        compile(
            "il2cpp_hooks.xur",
            include_str!("../example/il2cpp_hooks.xur"),
        );
    }

    #[test]
    #[cfg(feature = "mono")]
    fn mono_examples_compile() {
        compile("mono_hello.xur", include_str!("../example/mono_hello.xur"));
    }

    // `#[mono_proxy]` with both field forms: a typed `FieldOf<T>` (gaining a
    // bound view with a `Field<T>`) and a raw `i64` offset. Checks the macro
    // expansion resolves — the typed `cb.max_health.set(..)` path and the raw
    // `.deref(..)` path both type-check.
    #[test]
    #[cfg(feature = "mono")]
    fn mono_proxy_typed_fields_expand_and_resolve() {
        compile(
            "mono_typed_proxy.xur",
            r#"
use std::stub::mono;
use std::stub::mono::mono_proxy;

#[mono_proxy(asm="RoR2", ns="RoR2", class="CharacterBody")]
struct Body {
    #[mono_field="maxHealth"]
    max_health: mono::FieldOf<f32>
    #[mono_field="level"]
    level: mono::FieldOf<i32>
    #[mono_field="master"]
    master_off: i64
}

fn tweak(rt: mono::Runtime, obj: mono::Object) -> Result<()> {
    let body = Body::from_runtime(rt)?;
    // Bound view: one bind, then typed get/set across fields.
    let cb = body.bind(obj);
    cb.max_health.set(cb.max_health.get() + 100.0);
    cb.level.set(99);
    // Per-field bind also works, and the raw offset drives `deref`.
    let _ = body.max_health.bind(obj).get();
    let _ = obj.deref(body.master_off);
    Ok(())
}

fn main() {}
"#,
        );
    }

    // The common UnityEngine wrappers (hao-mono-unity) exposed as script types:
    // build from an Object, read/write Transform position/scale via Vector3, walk
    // Component -> Transform/GameObject, and read a UnityObject's name.
    #[test]
    #[cfg(feature = "mono")]
    fn mono_unity_wrappers_resolve() {
        compile(
            "mono_unity.xur",
            r#"
use std::stub::mono;

fn demo(obj: mono::Object) -> Result<()> {
    let t = mono::unity::Transform::from_object(obj);
    let p = t.position()?;
    t.set_position(mono::unity::Vector3::new(p.x() + 10.0, p.y(), p.z()))?;
    t.set_local_scale(mono::unity::Vector3::new(2.0, 2.0, 2.0))?;
    let _parent = t.parent()?;

    let comp = mono::unity::Component::from_object(obj);
    let _ = comp.transform()?;
    let go = comp.game_object()?;
    go.set_active(true)?;
    let _active = go.active_self()?;
    let _t2 = go.transform()?;

    let uo = mono::unity::UnityObject::from_address(obj.address());
    match uo.name()? {
        Some(n) => std::io::println("{}", n),
        None => {}
    }
    Ok(())
}

fn main() {}
"#,
        );
    }

    // `Field` / `FieldOf` must survive a round trip through the VM as native
    // values: build them in a script, then `bind`/`set`/`get` against a real
    // buffer. Guards the native-value storage the methods downcast from.
    #[test]
    #[cfg(feature = "mono")]
    fn mono_fields_round_trip_through_the_vm() {
        let buf = Box::new([0u8; 32]);
        let addr = buf.as_ptr() as usize;
        let src = format!(
            r#"
use std::stub::mono;

fn main() {{
    let obj = mono::from_address({addr});
    // A resolved offset+width bound to the object (what #[mono_field] makes).
    let speed = mono::field_of::<f32>(8);
    speed.bind(obj).set(2.5);
    // A direct Field over the same object; `get` results are written back so
    // the test can check them.
    mono::field::<f32>(obj, 12).set(speed.bind(obj).get() + 1.0);
    let level = mono::field::<i32>(obj, 16);
    level.set(-7);
    mono::field::<i32>(obj, 20).set(level.get() * 2);
}}
"#
        );
        let registry = make_registry();
        let loader = MemoryFileLoader::new([("fields.xur", src.as_str())]);
        let (program, diags) = Program::load(
            Path::new("fields.xur"),
            Box::new(loader),
            Box::new(Arc::clone(&registry)),
            Some(xur_std::PRELUDE),
        )
        .unwrap();
        assert!(
            diags.is_empty(),
            "{:?}",
            diags.iter().map(|d| &d.message).collect::<Vec<_>>()
        );
        let vm = xur_vm::Vm::new(program, registry, Box::new(std::io::sink()));
        match vm.run_fn("main") {
            Some(Ok(_)) => {}
            Some(Err(e)) => panic!("{}", e.message()),
            None => panic!("no main"),
        }
        assert_eq!(f32::from_le_bytes(buf[8..12].try_into().unwrap()), 2.5);
        assert_eq!(f32::from_le_bytes(buf[12..16].try_into().unwrap()), 3.5);
        assert_eq!(i32::from_le_bytes(buf[16..20].try_into().unwrap()), -7);
        assert_eq!(i32::from_le_bytes(buf[20..24].try_into().unwrap()), -14);
    }

    // Hooks with a declared signature, on CoreCLR and Mono method pointers:
    // the turbofish is checked, and the callback's parameters take its types.
    #[test]
    #[cfg(all(feature = "mono", feature = "hao-runtime"))]
    fn method_hook_as_resolves() {
        compile(
            "hook_as.xur",
            r#"
use std::stub::coreclr;
use std::stub::mono;

fn hook_clr(teleport: coreclr::MethodPtr) -> Result<()> {
    teleport.hook_as::<fn(coreclr::ManagedObject, mono::unity::Vector3, f32) -> f32>(
        |this, pos, yaw| if pos.y() < -100.0 { Some(0.0) } else { None })?;
    teleport.hook_args_as::<fn(coreclr::ManagedObject, i32, i32, i32, i32, i32)>(
        |this, a, b, c, d, e| (this, a, b, c, d, 0))?;
    Ok(())
}

fn hook_mono(teleport: mono::MethodPtr) -> Result<()> {
    teleport.hook_as::<fn(mono::Object, mono::unity::Vector3)>(|this, pos| Some(()))?;
    Ok(())
}

fn main() {}
"#,
        );
    }

    // Texture readback as script types: a Sprite / Texture2D reads back to an
    // Image whose width/height/data feed an overlay upload.
    #[test]
    #[cfg(feature = "mono")]
    fn mono_unity_texture_readback_resolves() {
        compile(
            "mono_unity_texture.xur",
            r#"
use std::stub::mono;

fn icon(obj: mono::Object) -> Result<bytes> {
    let sprite = mono::unity::Sprite::from_object(obj);
    let tex = sprite.texture()?;
    let _ = (tex.width()?, tex.height()?, tex.is_readable()?);
    let img = sprite.read_rgba()?;
    let _ = img.width() * img.height();
    let _direct = mono::unity::Texture2D::from_address(tex.address()).read_rgba()?;
    Ok(img.data())
}

fn main() {}
"#,
        );
    }

    // Overloads that share a count, picked by parameter types via `sig=`, and
    // a reflective call on an object's runtime class with `Object.invoke`.
    #[test]
    #[cfg(feature = "mono")]
    fn mono_sig_and_invoke_resolve() {
        compile(
            "mono_sig_invoke.xur",
            r#"
use std::stub::mono;
use std::stub::mono::mono_proxy;

#[mono_proxy(asm="RoR2", ns="RoR2", class="PickupCatalog")]
struct PickupCat {
    #[mono_method(name="FindPickupIndex", sig="RoR2.ItemIndex")]
    find_pickup_index: mono::MethodPtr
    #[mono_method(name="GetPickupDef", params=1)]
    get_pickup_def: mono::MethodPtr
}

fn icon(rt: mono::Runtime, def: mono::Object) -> Result<mono::Object> {
    let cat = PickupCat::from_runtime(rt)?;
    let _ = cat.find_pickup_index.call(3);
    let blit = rt.find_method_sig("UnityEngine.CoreModule", "UnityEngine.Graphics", "Blit",
        ["UnityEngine.Texture", "UnityEngine.RenderTexture"])?;
    let _ = blit.address();
    let aodr = def.invoke("GetIconAODR", false, (), ())?;
    Ok(aodr.invoke("WaitForCompletion")?)
}

fn main() {}
"#,
        );
    }

    #[test]
    #[cfg(all(feature = "mono", feature = "overlay"))]
    fn ror2_trainer_compiles() {
        compile_files(&[
            ("ror2/main.xur", include_str!("../example/ror2/main.xur")),
            (
                "ror2/proxies.xur",
                include_str!("../example/ror2/proxies.xur"),
            ),
            ("ror2/ui.xur", include_str!("../example/ror2/ui.xur")),
        ]);
    }

    #[test]
    #[cfg(feature = "egui")]
    fn egui_overlay_example_compiles() {
        compile(
            "egui_overlay.xur",
            include_str!("../example/egui_overlay.xur"),
        );
    }

    // The Megabonk trainer draws the objective box with the typed Unity bindings
    // (il2cpp-unity) onto the shape Canvas (overlay), so it needs all three
    // surfaces registered to resolve.
    #[test]
    #[cfg(all(feature = "egui", feature = "il2cpp-unity", feature = "overlay"))]
    fn megabonk_trainer_compiles() {
        compile_files(&[
            (
                "megabonk/main.xur",
                include_str!("../example/megabonk/main.xur"),
            ),
            (
                "megabonk/proxies.xur",
                include_str!("../example/megabonk/proxies.xur"),
            ),
            (
                "megabonk/ui.xur",
                include_str!("../example/megabonk/ui.xur"),
            ),
        ]);
    }

    #[test]
    #[cfg(feature = "overlay")]
    fn overlay_examples_compile() {
        compile_files(&[
            ("sts2/main.xur", include_str!("../example/sts2/main.xur")),
            (
                "sts2/proxies.xur",
                include_str!("../example/sts2/proxies.xur"),
            ),
            ("sts2/ui.xur", include_str!("../example/sts2/ui.xur")),
            (
                "sts2/catalog.xur",
                include_str!("../example/sts2/catalog.xur"),
            ),
            ("sts2/map.xur", include_str!("../example/sts2/map.xur")),
            (
                "sts2/forecast.xur",
                include_str!("../example/sts2/forecast.xur"),
            ),
        ]);
        compile(
            "overlay_draw.xur",
            include_str!("../example/overlay_draw.xur"),
        );
        compile(
            "overlay_windows.xur",
            include_str!("../example/overlay_windows.xur"),
        );
        // Same coreclr + godot + egui surface as sts2, in a single file.
        compile(
            "godot_scene.xur",
            include_str!("../example/godot_scene.xur"),
        );
    }
}
