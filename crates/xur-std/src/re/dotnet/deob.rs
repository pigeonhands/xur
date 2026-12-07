//! `std::re::dotnet::deob`: statically deobfuscate .NET assemblies with
//! [hao-deob](https://docs.rs/hao-deob) — detect a protector and undo it, never
//! running the target.
//!
//! ```text
//! let m = std::re::dotnet::parse(std::fs::read("Protected.dll")?)?;
//! deob::deobfuscate(m)?;                 // all built-ins, in place
//! // or pick/force a protector:
//! deob::new().force_confuser_ex().run(m);  // raises on error
//! std::fs::write_bytes("Clean.dll", m.write()?)?;
//! ```
//!
//! `hao_deob::Pipeline` holds `Box<dyn Deobfuscator>` (not thread-safe), so the
//! binding stores a thread-safe spec and builds the pipeline inside `run`.
//! `hao::Module` is move-only (`deobfuscate`/`run` take it by value), so the
//! binding takes it out of the shared handle, cleans it, and writes it back —
//! on error the module is left empty.

use std::sync::{Arc, Mutex};

use facet::Facet;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, Registry, RuntimeError, XurFn, XurStr};

use crate::error_text;

/// A script-defined deobfuscator pass: `fn(module)`.
type XurPass = XurFn<fn(super::DotnetModule)>;

/// A deobfuscator selection. Only the built-in `ConfuserEx` protector can be
/// named from a script; `builtins` pulls in every bundled one.
#[derive(Clone)]
enum Entry {
    ConfuserEx { forced: bool },
}

#[derive(Default, Clone)]
struct PipeSpec {
    builtins: bool,
    entries: Vec<Entry>,
    /// Script-defined deobfuscators: `(name, callable)`, each called with the
    /// module after the built-in pipeline runs.
    xur_passes: Vec<(String, XurPass)>,
}

/// A deobfuscation pipeline: start from [`new`] (empty) or [`with_builtins`],
/// pick protectors, then `run` it over a module (in place).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Pipeline(Arc<Mutex<PipeSpec>>);

impl std::fmt::Display for Pipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pipeline")
    }
}

fn pipeline(spec: PipeSpec) -> Pipeline {
    Pipeline(Arc::new(Mutex::new(spec)))
}

fn build(s: &PipeSpec) -> hao_deob::Pipeline {
    let mut p = if s.builtins {
        hao_deob::Pipeline::with_builtins()
    } else {
        hao_deob::Pipeline::new()
    };
    for e in &s.entries {
        p = match e {
            Entry::ConfuserEx { forced: false } => p.with(hao_deob::ConfuserEx),
            Entry::ConfuserEx { forced: true } => p.force(hao_deob::ConfuserEx),
        };
    }
    p
}

/// Takes the move-only `Module` out of the shared handle, applies `f`, and
/// writes the cleaned module back. On error the handle is left empty (the API
/// consumes the module and returns nothing on failure).
fn in_place(
    module: &super::DotnetModule,
    f: impl FnOnce(hao::Module) -> hao_deob::Result<hao::Module>,
) -> Result<(), String> {
    let mut guard = module.0.lock().unwrap();
    let taken = std::mem::take(&mut *guard);
    match f(taken) {
        Ok(clean) => {
            *guard = clean;
            Ok(())
        }
        Err(e) => Err(error_text(e)),
    }
}

fn submodule_of(shape: &facet::Shape) -> Option<&'static str> {
    shape
        .module_path
        .filter(|p| p.starts_with("hao_deob"))
        .map(|_| "")
}

pub(super) fn register(registry: &Registry, dotnet: &mut ModuleBuilder<'_>) {
    let mut deob = dotnet.submodule("deob");

    deob.named_function(
        "deobfuscate",
        &["module"],
        |module: super::DotnetModule| -> Result<(), String> {
            in_place(&module, hao_deob::deobfuscate)
        },
    )
    .named_function(
        "simplify_methods",
        &["module"],
        |module: super::DotnetModule| {
            hao_deob::pipeline::simplify_methods(&module.0.lock().unwrap());
        },
    )
    .function("new", || pipeline(PipeSpec::default()))
    .function("with_builtins", || {
        pipeline(PipeSpec {
            builtins: true,
            ..Default::default()
        })
    });

    deob.ty::<Pipeline>("Pipeline")
        .method("with_confuser_ex", |p: &Pipeline| -> Pipeline {
            p.0.lock()
                .unwrap()
                .entries
                .push(Entry::ConfuserEx { forced: false });
            p.clone()
        })
        .method("force_confuser_ex", |p: &Pipeline| -> Pipeline {
            p.0.lock()
                .unwrap()
                .entries
                .push(Entry::ConfuserEx { forced: true });
            p.clone()
        })
        .method("names", |p: &Pipeline| -> Vec<String> {
            build(&p.0.lock().unwrap())
                .names()
                .map(str::to_owned)
                .collect()
        })
        .named_method(
            "with_xur",
            &["name", "body"],
            |p: &Pipeline, name: XurStr, body: XurPass| -> Pipeline {
                p.0.lock()
                    .unwrap()
                    .xur_passes
                    .push((name.to_string(), body));
                p.clone()
            },
        )
        .named_method(
            "run",
            &["module"],
            |p: &Pipeline, module: super::DotnetModule| -> Raise<()> {
                Raise((|| {
                    let spec = p.0.lock().unwrap().clone();
                    let built = build(&spec);
                    in_place(&module, |m| built.run(m)).map_err(RuntimeError::new)?;
                    for (name, body) in &spec.xur_passes {
                        body.call(module.clone()).map_err(|e| {
                            RuntimeError::new(format!("xur deobfuscator `{name}`: {e}"))
                        })?;
                    }
                    Ok(())
                })())
            },
        );

    crate::re::walk::register(
        registry,
        &mut deob,
        hao_deob::reflect::roots(),
        submodule_of,
        &[],
    );
}
