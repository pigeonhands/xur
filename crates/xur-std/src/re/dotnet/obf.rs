//! `std::re::dotnet::obf`: obfuscate .NET assemblies with
//! [hao-obf](https://docs.rs/hao-obf) — renaming, control-flow, string/constant
//! encryption and more, as pure IL/metadata transforms.
//!
//! ```text
//! let m = std::re::dotnet::parse(std::fs::read("App.dll")?)?;
//! let o = obf::new()
//!     .add(obf::Protection::Constants(obf::Constants { strings: true, numbers: true, arrays: false }))
//!     .add(obf::Protection::Rename(obf::Rename { mode: obf::NameMode::Short, rename_public: false }));
//! o.obfuscate(m)?;
//! std::fs::write_bytes("App.obf.dll", o.write(m)?)?;
//! ```
//!
//! Built-in passes are hao-obf's `BuiltinProtection` enum (surfaced to scripts as
//! `obf::Protection`), added with `add`. A script can also define its own pass
//! with `add_xur_protection(name, fn(module))`, run after the built-ins.
//!
//! `hao_obf::Obfuscator` holds `Box<dyn Protection>` (not thread-safe), so the
//! binding stores a thread-safe *spec* of passes and builds the real obfuscator
//! inside `obfuscate`/`write`. The `integrity` protection (crypto) is behind the
//! `re-dotnet-obf-integrity` feature and absent when it can't compile (e.g. wasm).

use std::sync::{Arc, Mutex};

use facet::Facet;
use hao_obf::BuiltinProtection;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Registry, XurFn, XurStr};

use crate::error_text;

/// A script-defined protection pass: `fn(module)`.
type XurPass = XurFn<fn(super::DotnetModule)>;

/// A progress subscriber installed with `Obfuscator.on_progress`: `fn(event)`,
/// called as each protection runs. The event is hao-obf's reflected
/// `ProgressEvent` (surfaced through the reflect walk, so scripts match its
/// variants directly). The callback observes only — it must not touch the
/// module being obfuscated (it is locked for the duration).
type ObfProgress = XurFn<fn(hao_obf::pipeline::ProgressEvent)>;

#[derive(Default, Clone)]
struct ObfSpec {
    all: bool,
    seed: Option<u64>,
    /// Write an obfuscation marker attribute (see `with_marker`).
    marker: Option<bool>,
    /// Write-time metadata tricks: leave tables unsorted / add a decoy `#Strings`.
    unsorted_tables: bool,
    decoy_stream: bool,
    passes: Vec<BuiltinProtection>,
    /// Script-defined protections: `(name, callback)`. Each is called with the
    /// module after the built-in passes run.
    xur_passes: Vec<(String, XurPass)>,
    /// A progress subscriber, if installed with `on_progress`.
    on_progress: Option<ObfProgress>,
}

/// An obfuscation pipeline: start from [`new`] (empty) or [`all`] (the default
/// set), add passes, then `obfuscate` a module and `write` the result.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Obfuscator(Arc<Mutex<ObfSpec>>);

impl std::fmt::Display for Obfuscator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Obfuscator")
    }
}

fn spec(spec: ObfSpec) -> Obfuscator {
    Obfuscator(Arc::new(Mutex::new(spec)))
}

fn push(o: &Obfuscator, pass: BuiltinProtection) -> Obfuscator {
    o.0.lock().unwrap().passes.push(pass);
    o.clone()
}

/// Builds the real `hao_obf::Obfuscator` from the thread-safe spec. Each
/// `BuiltinProtection` is itself a `Protection`, so it is added directly.
fn build(s: &ObfSpec) -> hao_obf::Obfuscator {
    let mut o = if s.all {
        hao_obf::Obfuscator::all()
    } else {
        hao_obf::Obfuscator::new()
    };
    if let Some(seed) = s.seed {
        o = o.with_seed(seed);
    }
    if let Some(marker) = s.marker {
        o = o.with_marker(marker);
    }
    if s.unsorted_tables {
        o = o.with_unsorted_tables();
    }
    if s.decoy_stream {
        o = o.with_decoy_stream();
    }
    for pass in &s.passes {
        o = o.add_protection(pass.clone());
    }
    o
}

fn submodule_of(shape: &facet::Shape) -> Option<&'static str> {
    // hao-obf's reflected config records/enums go flat into the `obf` module.
    shape
        .module_path
        .filter(|p| p.starts_with("hao_obf"))
        .map(|_| "")
}

pub(super) fn register(registry: &Registry, dotnet: &mut ModuleBuilder<'_>) {
    let mut obf = dotnet.submodule("obf");

    obf.function("new", || spec(ObfSpec::default()))
        // What the run reports a protection as: "constants", "control-flow", ...
        .named_function("name", &["protection"], |p: BuiltinProtection| -> String {
            use hao_obf::pipeline::Protection as _;
            p.name().to_owned()
        })
        .function("all", || {
            spec(ObfSpec {
                all: true,
                ..Default::default()
            })
        })
        .named_function("with_seed", &["seed"], |seed: u64| {
            spec(ObfSpec {
                seed: Some(seed),
                ..Default::default()
            })
        });

    {
        let mut ty = obf.ty::<Obfuscator>();
        ty.named_method(
            "add",
            &["protection"],
            |o: &Obfuscator, p: BuiltinProtection| push(o, p),
        )
        .named_method("with_seed", &["seed"], |o: &Obfuscator, seed: u64| {
            o.0.lock().unwrap().seed = Some(seed);
            o.clone()
        })
        // Write an obfuscation marker attribute on the output (so a later tool —
        // or a deobfuscator — can tell the assembly was processed).
        .named_method(
            "with_marker",
            &["enabled"],
            |o: &Obfuscator, enabled: bool| -> Obfuscator {
                o.0.lock().unwrap().marker = Some(enabled);
                o.clone()
            },
        )
        // Write-time metadata tricks that trip naive parsers: leave the metadata
        // tables unsorted, and add a decoy `#Strings` heap.
        .method("with_unsorted_tables", |o: &Obfuscator| -> Obfuscator {
            o.0.lock().unwrap().unsorted_tables = true;
            o.clone()
        })
        .method("with_decoy_stream", |o: &Obfuscator| -> Obfuscator {
            o.0.lock().unwrap().decoy_stream = true;
            o.clone()
        })
        .named_method(
            "add_xur_protection",
            &["name", "body"],
            |o: &Obfuscator, name: XurStr, body: XurPass| -> Obfuscator {
                o.0.lock()
                    .unwrap()
                    .xur_passes
                    .push((name.to_string(), body));
                o.clone()
            },
        )
        .named_method(
            "on_progress",
            &["body"],
            |o: &Obfuscator, body: ObfProgress| -> Obfuscator {
                o.0.lock().unwrap().on_progress = Some(body);
                o.clone()
            },
        )
        .named_method(
            "obfuscate",
            &["module"],
            |o: &Obfuscator, module: super::DotnetModule| -> Result<(), String> {
                (|| {
                    // Clone the spec so the lock is released before the passes run.
                    let spec = o.0.lock().unwrap().clone();
                    let built = build(&spec);
                    {
                        let mut m = module.0.lock().unwrap();
                        match &spec.on_progress {
                            // Route through `obfuscate_with` so each event reaches
                            // the subscriber; a callback error is stashed (the sink
                            // can't abort mid-run) and surfaced once the run ends.
                            Some(body) => {
                                let mut cb_err: Option<String> = None;
                                let mut sink = |e: &hao_obf::pipeline::ProgressEvent| {
                                    if cb_err.is_none()
                                        && let Err(err) = body.call(e.clone())
                                    {
                                        cb_err = Some(err.to_string());
                                    }
                                };
                                built
                                    .obfuscate_with(&mut m, &mut sink)
                                    .map_err(error_text)?;
                                if let Some(err) = cb_err {
                                    return Err(err);
                                }
                            }
                            None => built.obfuscate(&mut m).map_err(error_text)?,
                        }
                    }
                    // Then the script-defined protections, over the (unlocked) module.
                    for (name, body) in &spec.xur_passes {
                        body.call(module.clone())
                            .map_err(|e| format!("xur protection `{name}`: {e}"))?;
                    }
                    Ok(())
                })()
            },
        )
        .named_method(
            "write",
            &["module"],
            |o: &Obfuscator, module: super::DotnetModule| -> Result<Vec<u8>, String> {
                let built = build(&o.0.lock().unwrap());
                let m = module.0.lock().unwrap();
                built.write(&m).map_err(error_text)
            },
        );
    }

    // hao-obf's reflected config records/enums (Constants, Rename, ControlFlow,
    // Mode, NameMode, ProgressEvent, BuiltinProtection). `BuiltinProtection` is
    // registered by hand as `Protection` (its own name), so scripts write
    // `obf::Protection::*`; the walk is told to skip it and surfaces the rest.
    obf.shape_type("Protection", <BuiltinProtection as Facet>::SHAPE);
    crate::re::walk::register(
        registry,
        &mut obf,
        hao_obf::reflect::roots(),
        submodule_of,
        &[<BuiltinProtection as Facet>::SHAPE],
    );
}
