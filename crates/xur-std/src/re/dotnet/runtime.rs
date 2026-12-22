//! `std::re::dotnet::runtime`: host a .NET runtime with
//! [hao-runtime](https://docs.rs/hao-runtime).
//!
//! ```text
//! let rt = std::re::dotnet::runtime::coreclr()?;
//! rt.load_assembly("MyLib.dll")?;
//! let fp = rt.function_pointer("MyLib", "MyClass", "MyMethod")?;
//! ```
//!
//! `runtime::coreclr_with(options)` takes a `CoreClrOptions` record (the .NET
//! install, the framework version, and whether tiered compilation recompiles
//! hot methods). `rt.try_call(ptr, args)` calls compiled code inside a managed
//! `try`/`catch`, so an exception it throws comes back as an error instead of
//! ending the process.

use std::sync::Arc;

use facet::Facet;
use hao_runtime::{CoreClrOptions, Runtime};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Registry, XurStr};

use crate::error_text;

// ---------------------------------------------------------------------------
// Opaque wrapper — Runtime holds Arc<Inner> internally, not Facet-derivable.
// ---------------------------------------------------------------------------

#[derive(Facet, Clone)]
#[facet(opaque)]
struct DotnetRuntime(Arc<Runtime>);

impl std::fmt::Display for DotnetRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Runtime({:?})", self.0.backend())
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(super) fn register(registry: &Registry, dotnet: &mut ModuleBuilder<'_>) {
    let mut rt = dotnet.submodule("runtime");

    // --- constructors ---

    rt.function("coreclr", || -> Result<DotnetRuntime, String> {
        Runtime::coreclr()
            .map(|runtime| DotnetRuntime(Arc::new(runtime)))
            .map_err(error_text)
    });

    // CoreCLR with options: where .NET is, which framework version, and
    // whether tiered compilation recompiles hot methods (`Some(false)` compiles
    // each once, optimized, so its code never changes under a hook).
    rt.named_function(
        "coreclr_with",
        &["options"],
        |options: CoreClrOptions| -> Result<DotnetRuntime, String> {
            Runtime::coreclr_with(&options)
                .map(|runtime| DotnetRuntime(Arc::new(runtime)))
                .map_err(error_text)
        },
    );

    // --- Runtime methods ---

    rt.ty_named::<DotnetRuntime>("Runtime")
        .method("backend", |r: &DotnetRuntime| -> String {
            format!("{:?}", r.0.backend())
        })
        .named_method(
            "load_assembly",
            &["path"],
            |r: &DotnetRuntime, path: XurStr| -> Result<(), String> {
                r.0.load_assembly(&*path).map_err(error_text)
            },
        )
        .named_method(
            "function_pointer",
            &["assembly", "type_name", "method"],
            |r: &DotnetRuntime,
             assembly: XurStr,
             type_name: XurStr,
             method: XurStr|
             -> Result<i64, String> {
                r.0.function_pointer(&assembly, &type_name, &method)
                    .map(|p| p as usize as i64)
                    .map_err(error_text)
            },
        )
        .named_method(
            "method_pointer",
            &["assembly", "type_name", "method"],
            |r: &DotnetRuntime,
             assembly: XurStr,
             type_name: XurStr,
             method: XurStr|
             -> Result<i64, String> {
                r.0.method_pointer(&assembly, &type_name, &method)
                    .map(|p| p as usize as i64)
                    .map_err(error_text)
            },
        )
        .named_method(
            "method_pointer_from_loaded",
            &["assembly", "type_name", "method"],
            |r: &DotnetRuntime,
             assembly: XurStr,
             type_name: XurStr,
             method: XurStr|
             -> Result<i64, String> {
                r.0.method_pointer_from_loaded(&assembly, &type_name, &method)
                    .map(|p| p as usize as i64)
                    .map_err(error_text)
            },
        )
        .named_method(
            "find_method_from_loaded",
            &["assembly", "type_name", "method", "param_count"],
            |r: &DotnetRuntime,
             assembly: XurStr,
             type_name: XurStr,
             method: XurStr,
             param_count: i32|
             -> Result<i64, String> {
                r.0.find_method_from_loaded(&assembly, &type_name, &method, param_count)
                    .map(|p| p as usize as i64)
                    .map_err(error_text)
            },
        )
        // Calls compiled code at `ptr` with up to six integer/pointer arguments
        // inside a managed try/catch: a managed exception comes back as an
        // error rather than ending the process. Prefer it to `invoke` for
        // code that may throw.
        .named_method(
            "try_call",
            &["ptr", "args"],
            |r: &DotnetRuntime, ptr: i64, args: Vec<i64>| -> Result<i64, String> {
                let args: Vec<u64> = args.iter().map(|&a| a as u64).collect();
                // SAFETY: the script vouches that `ptr` is a native-callable
                // managed method taking these integer arguments.
                unsafe { r.0.try_call_integers(ptr as usize, &args) }
                    .map(|v| v as i64)
                    .map_err(error_text)
            },
        )
        // As `try_call`, for code that returns a `double`.
        .named_method(
            "try_call_float",
            &["ptr", "args"],
            |r: &DotnetRuntime, ptr: i64, args: Vec<i64>| -> Result<f64, String> {
                let args: Vec<u64> = args.iter().map(|&a| a as u64).collect();
                // SAFETY: as `try_call`, for a method returning a float.
                unsafe { r.0.try_call_f64(ptr as usize, &args) }.map_err(error_text)
            },
        )
        // Compiles `try_call`'s managed wrappers now, so it can then be used
        // from a thread already running managed code (a hook). Idempotent.
        .method("warm_try_call", |r: &DotnetRuntime| -> Result<(), String> {
            r.0.warm_try_call().map_err(error_text)
        })
        .named_method(
            "invoke",
            &["ptr", "args"],
            |r: &DotnetRuntime, ptr: i64, args: Vec<i64>| -> Result<i64, String> {
                let args: Vec<u64> = args.iter().map(|&a| a as u64).collect();
                // SAFETY: `ptr` is a method entry the script resolved through this
                // same runtime; the caller is responsible for its argument shape.
                unsafe { r.0.invoke(ptr as usize, &args) }
                    .map(|v| v as i64)
                    .map_err(error_text)
            },
        )
        .named_method(
            "invoke_float",
            &["ptr", "args"],
            |r: &DotnetRuntime, ptr: i64, args: Vec<i64>| -> Result<f64, String> {
                let args: Vec<u64> = args.iter().map(|&a| a as u64).collect();
                // SAFETY: as for `invoke` above — a method entry the script
                // resolved through this runtime.
                unsafe { r.0.invoke_float(ptr as usize, &args) }.map_err(error_text)
            },
        )
        .named_method(
            "load_assembly_bytes",
            &["name", "bytes"],
            |r: &DotnetRuntime, name: XurStr, bytes: Vec<u8>| -> Result<(), String> {
                r.0.load_assembly_bytes(&name, &bytes).map_err(error_text)
            },
        )
        .named_method(
            "load_module",
            &["module"],
            |r: &DotnetRuntime, module: super::DotnetModule| -> Result<(), String> {
                r.0.load_module(&module.0.lock().unwrap())
                    .map_err(error_text)
            },
        )
        .named_method(
            "type_names",
            &["assembly"],
            |r: &DotnetRuntime, assembly: XurStr| -> Result<Vec<String>, String> {
                r.0.type_names(&assembly).map_err(error_text)
            },
        )
        .named_method(
            "method_names",
            &["assembly", "type_name"],
            |r: &DotnetRuntime,
             assembly: XurStr,
             type_name: XurStr|
             -> Result<Vec<String>, String> {
                r.0.method_names(&assembly, &type_name).map_err(error_text)
            },
        )
        .method("dotnet_major", |r: &DotnetRuntime| -> Option<i64> {
            r.0.dotnet_major().map(|v| v as i64)
        })
        .named_method(
            "enumerate",
            &["obj"],
            |r: &DotnetRuntime, obj: i64| -> Result<Vec<i64>, String> {
                // SAFETY: the script vouches that `obj` is 0 or a live
                // `IEnumerable` object.
                unsafe { r.0.enumerate(obj as usize) }
                    .map(|ptrs| ptrs.into_iter().map(|p| p as i64).collect())
                    .map_err(error_text)
            },
        )
        .named_method(
            "suppress_gc",
            &["budget"],
            |r: &DotnetRuntime, budget: i64| -> Result<bool, String> {
                r.0.suppress_gc(budget).map_err(error_text)
            },
        )
        .method("resume_gc", |r: &DotnetRuntime| -> Result<(), String> {
            r.0.resume_gc().map_err(error_text)
        })
        .method(
            "warm_enumerate",
            |r: &DotnetRuntime| -> Result<(), String> { r.0.warm_enumerate().map_err(error_text) },
        )
        .method("attach_thread", |r: &DotnetRuntime| r.0.attach_thread());

    // Walk the reflected config/descriptor types (Backend, CoreClrOptions, etc.)
    let skip = [];
    crate::reflect::walk::register(
        registry,
        &mut rt,
        &hao_runtime::reflect::roots(),
        submodule_of,
        &skip,
    );
}

fn submodule_of(shape: &facet::Shape) -> Option<&'static str> {
    let path = shape.module_path?;
    if !path.starts_with("hao_runtime") {
        return None;
    }
    Some("")
}
