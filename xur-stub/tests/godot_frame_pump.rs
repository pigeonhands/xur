//! `godot::dispatch` in a host that runs .NET the way a Godot game does: the
//! engine calls `ScriptManagerBridge.FrameCallback` of `GodotSharp` once a
//! frame on its main thread, and never `SceneTree.InvokeGodotClassMethod`,
//! which only a C# class deriving from `SceneTree` receives.
//!
//! The host is this test binary run again with the stub preloaded, once with
//! the assembly loaded after the stub is ready (which rewrites it) and once
//! before (which leaves a hook on the compiled code). Passes without running
//! anything where .NET is not installed.
#![cfg(all(
    target_os = "linux",
    target_arch = "x86_64",
    feature = "init",
    feature = "godot"
))]

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use hao::{
    Module,
    dotnet::{
        entries::{
            TypeDef,
            well_known::{AssemblyMethod, SystemRuntimeInteropServicesType, SystemType},
        },
        il::{Emitter, OpCode},
        md::streams::tables_stream::{MethodFlags, TypeAttributes},
        module::{ModuleKind, TargetRuntime},
        signature::{MethodSig, TypeSig},
    },
};
use hao_runtime::Runtime;

/// Names, for the host process, the directory it shares with its script and
/// what it does there.
const DIRECTORY_VARIABLE: &str = "XUR_FRAME_PUMP_DIRECTORY";
const LOADED_FIRST_VARIABLE: &str = "XUR_FRAME_PUMP_LOADED_FIRST";

/// ```csharp
/// namespace Godot;
/// public class SceneTree {
///     // Nothing calls it.
///     public virtual bool InvokeGodotClassMethod(in long method, long args, out long ret) => true;
/// }
/// namespace Godot.Bridge;
/// public static class ScriptManagerBridge {
///     static int frames;
///     [UnmanagedCallersOnly] internal static void FrameCallback() {
///         try { frames++; } catch (Exception) { }
///     }
/// }
/// ```
fn stand_in() -> Vec<u8> {
    let mut module = Module::new(
        "GodotSharp",
        ModuleKind::Dll,
        TargetRuntime::NetCoreImplementation(9),
    );
    let unmanaged_callers_only = module
        .corlib_attribute(SystemRuntimeInteropServicesType::UnmanagedCallersOnlyAttribute)
        .unwrap();
    let object = module.corlib_type(SystemType::Object).unwrap();
    let exception = module.corlib_type(SystemType::Exception).unwrap();

    let tree = module.add_type(TypeDef::new(
        TypeAttributes::Public,
        "Godot",
        "SceneTree",
        Some(object),
    ));
    let by_ref = || TypeSig::ByRef(Box::new(TypeSig::INT64));
    let mut invoke = hao::dotnet::entries::Method::public_static(
        "InvokeGodotClassMethod",
        MethodSig::new_instance(TypeSig::BOOL, vec![by_ref(), TypeSig::INT64, by_ref()]),
    )
    .with_body(Emitter::build(|e| {
        e.ldarg(3)
            .ldarg(1)
            .op(OpCode::Ldind_I8)
            .op(OpCode::Stind_I8);
        e.ldc_i4(1).ret();
    }));
    invoke.flags.remove(MethodFlags::Static);
    invoke.flags |= MethodFlags::Virtual | MethodFlags::NewSlot;
    tree.add_method(invoke);

    let bridge = module
        .add_static_class("Godot.Bridge", "ScriptManagerBridge")
        .unwrap();
    let frames = bridge.add_field(hao::dotnet::entries::Field::public_static(
        "frames",
        hao::dotnet::signature::FieldSig::new(TypeSig::INT32),
    ));
    bridge.add_method(
        hao::dotnet::entries::Method::public_static(
            "FrameCallback",
            MethodSig::new_static(TypeSig::VOID, vec![]),
        )
        .with_attribute(unmanaged_callers_only)
        .with_body(Emitter::build(|e| {
            e.try_catch(
                exception.clone(),
                |e| {
                    e.ldsfld(frames.clone()).ldc_i4(1).op(OpCode::Add);
                    e.stsfld(frames.clone());
                },
                |e| {
                    e.pop();
                },
            );
            e.ret();
        })),
    );
    module.write().unwrap()
}

/// ```csharp
/// public static class Host.Loader {
///     [UnmanagedCallersOnly] public static void Load() => Assembly.LoadFrom(path);
/// }
/// ```
///
/// The host loads its assembly through this and not `Runtime::load_assembly`:
/// that brings a helper assembly of its own along, which the stub, a second
/// copy of the same code in the process, then can't load.
fn loader(path: &std::path::Path) -> Vec<u8> {
    let mut module = Module::new(
        "Host",
        ModuleKind::Dll,
        TargetRuntime::NetCoreImplementation(9),
    );
    let unmanaged_callers_only = module
        .corlib_attribute(SystemRuntimeInteropServicesType::UnmanagedCallersOnlyAttribute)
        .unwrap();
    let load_from = module
        .import_well_known_method(AssemblyMethod::LoadFrom)
        .unwrap();
    let ty = module.add_static_class("Host", "Loader").unwrap();
    ty.add_method(
        hao::dotnet::entries::Method::public_static(
            "Load",
            MethodSig::new_static(TypeSig::VOID, vec![]),
        )
        .with_attribute(unmanaged_callers_only)
        .with_body(Emitter::build(|e| {
            e.ldstr(path.to_str().unwrap()).call(load_from).pop().ret();
        })),
    );
    module.write().unwrap()
}

/// The stub's shared library, in the build's profile directory: the nearest
/// directory above this test's binary that holds it.
fn stub_library() -> PathBuf {
    let test_binary = std::env::current_exe().unwrap();
    test_binary
        .ancestors()
        .map(|directory| directory.join(xur_stub::ELF_LIBRARY_FILE_NAME))
        .find(|library| library.is_file())
        .unwrap_or_else(|| panic!("no stub library above {}", test_binary.display()))
}

/// Waits until `there` says so; `what` names it.
fn wait_until(what: &str, there: impl Fn() -> bool) {
    let started = Instant::now();
    while !there() {
        assert!(started.elapsed() < Duration::from_secs(60), "never: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The game's side: starts .NET, loads `GodotSharp` and calls its frame
/// callback once a frame until the script says it is done. A test only in
/// the processes the tests below start.
#[test]
fn the_host() {
    let Some(directory) = std::env::var_os(DIRECTORY_VARIABLE).map(PathBuf::from) else {
        return;
    };
    let loaded_first = std::env::var_os(LOADED_FIRST_VARIABLE).is_some();
    if !loaded_first {
        wait_until("the stub waits for .NET to start", || {
            std::fs::read_to_string(directory.join("log"))
                .is_ok_and(|log| log.contains("hooking dlopen"))
        });
        // It says so just before it does.
        std::thread::sleep(Duration::from_millis(200));
    }
    let runtime = Runtime::coreclr().unwrap();
    let native = |assembly: &str, type_name: &str, method: &str| -> extern "C" fn() {
        let address = runtime
            .function_pointer(assembly, type_name, method)
            .unwrap();
        // SAFETY: each method asked for below is an
        // `[UnmanagedCallersOnly] void Method()`.
        unsafe { std::mem::transmute(address) }
    };
    runtime
        .load_assembly_bytes("Host", &loader(&directory.join("GodotSharp.dll")))
        .unwrap();
    native("Host", "Host.Loader", "Load")();
    let frame = native(
        "GodotSharp",
        "Godot.Bridge.ScriptManagerBridge",
        "FrameCallback",
    );
    for _ in 0..20 {
        frame();
        std::thread::sleep(Duration::from_millis(2));
    }
    std::fs::write(directory.join("loaded"), "").unwrap();
    std::fs::write(
        directory.join("frame-thread"),
        // SAFETY: `gettid` takes no arguments and cannot fail.
        unsafe { libc::gettid() }.to_string(),
    )
    .unwrap();
    let started = Instant::now();
    while !directory.join("done").exists() && started.elapsed() < Duration::from_secs(20) {
        frame();
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Runs a host that loads the assembly before the stub is ready or after,
/// checks that the script's closure ran on the thread that makes the frames,
/// and gives what the stub and the script logged.
fn dispatched(loaded_first: bool) -> Option<String> {
    if hao_runtime::find_dotnet_root().is_none() {
        eprintln!("skipping: .NET is not installed");
        return None;
    }
    let directory = std::env::temp_dir().join(format!(
        "xur-frame-pump-{}-{loaded_first}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("GodotSharp.dll"), stand_in()).unwrap();
    let script = directory.join("script.xur");
    let start = "godot::hook_scene_tree();";
    let (in_ctor, in_main) = if loaded_first {
        (
            "",
            format!("while !fs::exists(at(\"loaded\")) {{ thread::sleep(5); }}\n{start}"),
        )
    } else {
        (start, String::new())
    };
    std::fs::write(
        &script,
        format!(
            r#"
use std::cell;
use std::fmt;
use std::fs;
use std::log;
use std::native;
use std::thread;
use std::stub::godot;

fn at(name: str) -> str {{ "{directory}/" + name }}

fn ctor() {{
    log::subscriber().to_file(at("log")).with_max_level(log::Level::Debug).init();
    {in_ctor}
}}

fn stub_main() {{
    {in_main}
    godot::init(9).unwrap();
    let ran = cell::new(0);
    // Refused until the pump is in place, which the assembly's load brings.
    let tries = 0;
    while tries < 200 {{
        if fs::exists(at("loaded")) {{ break; }}
        thread::sleep(20);
        tries += 1;
    }}
    let gettid = native::open("libc.so.6").unwrap().bind::<fn() -> i32>("gettid").unwrap();
    // Again a while later: by then the frame's method, called often, has
    // been compiled again.
    for wait in [0, 600] {{
        thread::sleep(wait);
        ran.set(0);
        godot::dispatch(|| {{ ran.set(gettid.call()); }});
        tries = 0;
        while ran.get() == 0 && tries < 500 {{
            thread::sleep(10);
            tries += 1;
        }}
    }}
    fs::write(at("ran-on"), fmt::format("{{}}", ran.get())).unwrap();
    fs::write(at("done"), "").unwrap();
}}
"#,
            directory = directory.display()
        ),
    )
    .unwrap();
    let mut host = Command::new(std::env::current_exe().unwrap());
    host.args(["the_host", "--exact", "--nocapture"])
        .env("LD_PRELOAD", stub_library())
        .env(xur_stub::SCRIPT_PATH_VARIABLE, &script)
        .env(DIRECTORY_VARIABLE, &directory);
    if loaded_first {
        host.env(LOADED_FIRST_VARIABLE, "1");
    }
    let output = host.output().unwrap();
    let read = |name: &str| std::fs::read_to_string(directory.join(name)).unwrap_or_default();
    let said = String::from_utf8_lossy(&output.stderr).into_owned() + &read("log");
    let (ran_on, frame_thread) = (read("ran-on"), read("frame-thread"));
    assert!(output.status.success(), "{said}");
    assert!(!frame_thread.is_empty(), "{said}");
    assert_eq!(ran_on, frame_thread, "the closure's thread\n{said}");
    std::fs::remove_dir_all(&directory).unwrap();
    Some(said)
}

#[test]
fn a_dispatched_closure_runs_in_the_frame_callback_of_an_assembly_the_stub_rewrote() {
    let Some(said) = dispatched(false) else {
        return;
    };
    assert!(
        said.contains("the per-frame pump ran its first frame"),
        "{said}"
    );
}

#[test]
fn a_dispatched_closure_runs_in_the_frame_callback_of_an_assembly_loaded_before_the_stub() {
    let Some(said) = dispatched(true) else {
        return;
    };
    assert!(
        said.contains("the per-frame pump ran its first frame"),
        "{said}"
    );
}
