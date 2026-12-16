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
use xur_runtime::{Registry, XurFn, XurStr};

use crate::error_text;

/// A script-defined deobfuscator pass: `fn(module)`.
type XurPass = XurFn<fn(super::DotnetModule)>;

/// A progress subscriber installed with `Pipeline.on_progress`: `fn(event)`,
/// called at detection and around each deobfuscator. The event is hao-deob's
/// reflected `ProgressEvent` (surfaced through the reflect walk, with the
/// `Detected` confidence as the reflected `Detection`). Observe only — it must
/// not touch the module being deobfuscated.
type DeobProgress = XurFn<fn(hao_deob::pipeline::ProgressEvent)>;

/// A typed built-in protector (each is a unit `Deobfuscator` in hao-deob).
/// These are the ones with first-class methods (`with_confuser_ex`, …); any
/// other bundled deobfuscator is reachable by name via `with_named`.
#[derive(Clone, Copy)]
enum Protector {
    ConfuserEx,
    HaoObf,
    AgileNet,
    Babel,
}

/// A typed-protector selection: which protector, and whether to `force` it
/// (run even if detection doesn't recognize it).
#[derive(Clone)]
struct Entry {
    protector: Protector,
    forced: bool,
}

#[derive(Default, Clone)]
struct PipeSpec {
    builtins: bool,
    entries: Vec<Entry>,
    /// Named built-in deobfuscators to add: `(name, forced)`. Selected from
    /// `hao_deob::builtins()` by name (e.g. "Xenocode", "Phoenix Protector",
    /// "Dotfuscator", "ConfuserEx") — see [`protectors`].
    named: Vec<(String, bool)>,
    /// Script-defined deobfuscators: `(name, callable)`, each called with the
    /// module after the built-in pipeline runs.
    xur_passes: Vec<(String, XurPass)>,
    /// A progress subscriber, if installed with `on_progress`.
    on_progress: Option<DeobProgress>,
    /// If set, restrict the engine to exactly these simplification passes (by
    /// name, from [`engine_passes`]); `None` keeps the default set.
    only_passes: Option<Vec<String>>,
    /// Engine passes to drop from the set (applied after `only_passes`).
    without_passes: Vec<String>,
    /// Fixpoint cap: stop after this many simplification rounds.
    max_rounds: Option<u32>,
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

/// Record a typed-protector selection on the spec and return the (cloned,
/// shared) pipeline so calls chain. Backs all `with_*`/`force_*` methods.
fn push_protector(p: &Pipeline, protector: Protector, forced: bool) -> Pipeline {
    p.0.lock()
        .unwrap()
        .entries
        .push(Entry { protector, forced });
    p.clone()
}

fn build(s: &PipeSpec) -> hao_deob::Pipeline {
    let mut p = if s.builtins {
        hao_deob::Pipeline::with_builtins()
    } else {
        hao_deob::Pipeline::new()
    };
    for e in &s.entries {
        // `with` runs the protector only if detection recognizes it; `force`
        // runs it unconditionally. Each protector is a distinct type, so the
        // two axes (which / forced) are a small match rather than data.
        p = match (e.protector, e.forced) {
            (Protector::ConfuserEx, false) => p.with(hao_deob::ConfuserEx),
            (Protector::ConfuserEx, true) => p.force(hao_deob::ConfuserEx),
            (Protector::HaoObf, false) => p.with(hao_deob::HaoObf),
            (Protector::HaoObf, true) => p.force(hao_deob::HaoObf),
            (Protector::AgileNet, false) => p.with(hao_deob::AgileNet),
            (Protector::AgileNet, true) => p.force(hao_deob::AgileNet),
            (Protector::Babel, false) => p.with(hao_deob::Babel),
            (Protector::Babel, true) => p.force(hao_deob::Babel),
        };
    }
    // Built-in deobfuscators picked by name (Xenocode / Phoenix / Dotfuscator /
    // ConfuserEx / …) — matched against `hao_deob::builtins()`.
    for (name, forced) in &s.named {
        if let Some(d) = hao_deob::pipeline::builtins()
            .into_iter()
            .find(|d| d.name() == name)
        {
            p = if *forced {
                p.force_boxed(d)
            } else {
                p.with_boxed(d)
            };
        }
    }
    // Engine-pass selection: `only_passes` narrows the set to the named passes,
    // then `without_pass` drops any by name, then `max_rounds` caps the fixpoint.
    if let Some(only) = &s.only_passes {
        p = p.only_passes(passes_named(only));
    }
    for name in &s.without_passes {
        p = p.without_pass(name);
    }
    if let Some(rounds) = s.max_rounds {
        p = p.max_rounds(rounds);
    }
    p
}

/// The engine passes whose names are in `names`, as boxed trait objects (for
/// `only_passes`/`simplify_methods_with`). Unknown names are silently ignored —
/// the caller can check against [`engine_passes`].
fn passes_named(names: &[String]) -> Vec<Box<dyn hao_deob::Pass>> {
    hao_deob::engine_passes()
        .into_iter()
        .filter(|pass| names.iter().any(|n| n == pass.name()))
        .collect()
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
    })
    // The names of every built-in deobfuscator, for `with_named`/`force_named`
    // (e.g. "ConfuserEx", "Xenocode", "Phoenix Protector", "Dotfuscator").
    .function("protectors", || -> Vec<String> {
        hao_deob::pipeline::builtins()
            .iter()
            .map(|d| d.name().to_string())
            .collect()
    })
    // The names of the engine simplification passes, for `only_passes`/
    // `without_pass`/`simplify_methods_with`.
    .function("engine_passes", || -> Vec<String> {
        hao_deob::engine_passes()
            .iter()
            .map(|pass| pass.name().to_string())
            .collect()
    })
    // Identify-only protectors (name a protection without undoing it).
    .function("recognizers", || -> Vec<String> {
        hao_deob::protectors::recognisers::recognizers()
            .iter()
            .map(|d| d.name().to_string())
            .collect()
    })
    // Run only the named engine passes over a module's method bodies (a subset
    // of `simplify_methods`). Returns whether anything changed.
    .named_function(
        "simplify_methods_with",
        &["module", "passes"],
        |module: super::DotnetModule, passes: Vec<String>| -> bool {
            hao_deob::pipeline::simplify_methods_with(
                &module.0.lock().unwrap(),
                &passes_named(&passes),
            )
        },
    )
    // Individual module-wide passes, for targeted cleanup without a full
    // pipeline. The compressor/deadcode/vm passes mutate in place.
    .named_function(
        "unpack",
        &["module"],
        |module: super::DotnetModule| -> Result<bool, String> {
            hao_deob::engine::passes::compressor::unpack(&mut module.0.lock().unwrap())
                .map_err(error_text)
        },
    )
    .named_function(
        "unpack_all",
        &["module"],
        |module: super::DotnetModule| -> Result<usize, String> {
            hao_deob::engine::passes::compressor::unpack_all(&mut module.0.lock().unwrap())
                .map_err(error_text)
        },
    )
    .named_function(
        "is_loader_stub",
        &["module"],
        |module: super::DotnetModule| -> bool {
            hao_deob::engine::passes::compressor::is_loader_stub(&module.0.lock().unwrap())
        },
    )
    .named_function(
        "remove_unreachable_types",
        &["module"],
        |module: super::DotnetModule| -> usize {
            hao_deob::remove_unreachable_types(&mut module.0.lock().unwrap())
        },
    )
    .named_function(
        "inline_forwarders",
        &["module"],
        |module: super::DotnetModule| -> usize {
            hao_deob::engine::passes::proxies::inline_forwarders(&module.0.lock().unwrap())
        },
    )
    .named_function(
        "decrypt_constants",
        &["module"],
        |module: super::DotnetModule| -> usize {
            hao_deob::engine::passes::constants::decrypt(&module.0.lock().unwrap())
        },
    )
    .named_function(
        "devirtualize",
        &["module"],
        |module: super::DotnetModule| -> Result<usize, String> {
            hao_deob::engine::passes::vm::devirtualize(&mut module.0.lock().unwrap())
                .map_err(error_text)
        },
    )
    // Restore original names from a `symbols.map` (the `old\tnew` text an
    // `obf::Obfuscator.symbols_map()` produces). Returns the count renamed.
    .named_function(
        "rename_back",
        &["module", "map"],
        |module: super::DotnetModule, map: XurStr| -> usize {
            let symbols = hao_deob::SymbolMap::parse(&map);
            hao_deob::rename_back(&module.0.lock().unwrap(), &symbols)
        },
    );

    deob.ty::<Pipeline>()
        // Typed protectors: `with_*` runs only if detection recognizes the
        // target, `force_*` runs unconditionally. (Any other bundled protector
        // is reachable by name with `with_named`/`force_named`.)
        .method("with_confuser_ex", |p: &Pipeline| {
            push_protector(p, Protector::ConfuserEx, false)
        })
        .method("force_confuser_ex", |p: &Pipeline| {
            push_protector(p, Protector::ConfuserEx, true)
        })
        .method("with_hao_obf", |p: &Pipeline| {
            push_protector(p, Protector::HaoObf, false)
        })
        .method("force_hao_obf", |p: &Pipeline| {
            push_protector(p, Protector::HaoObf, true)
        })
        .method("with_agile_net", |p: &Pipeline| {
            push_protector(p, Protector::AgileNet, false)
        })
        .method("force_agile_net", |p: &Pipeline| {
            push_protector(p, Protector::AgileNet, true)
        })
        .method("with_babel", |p: &Pipeline| {
            push_protector(p, Protector::Babel, false)
        })
        .method("force_babel", |p: &Pipeline| {
            push_protector(p, Protector::Babel, true)
        })
        .method("names", |p: &Pipeline| -> Vec<String> {
            build(&p.0.lock().unwrap())
                .names()
                .map(str::to_owned)
                .collect()
        })
        // Restrict the engine to exactly these simplification passes (by name,
        // from `deob::engine_passes()`); unknown names are ignored.
        .named_method(
            "only_passes",
            &["passes"],
            |p: &Pipeline, passes: Vec<String>| -> Pipeline {
                p.0.lock().unwrap().only_passes = Some(passes);
                p.clone()
            },
        )
        // Drop one engine pass by name (applied after `only_passes`).
        .named_method(
            "without_pass",
            &["name"],
            |p: &Pipeline, name: XurStr| -> Pipeline {
                p.0.lock().unwrap().without_passes.push(name.to_string());
                p.clone()
            },
        )
        // Cap the simplification fixpoint at `rounds` iterations.
        .named_method(
            "max_rounds",
            &["rounds"],
            |p: &Pipeline, rounds: u32| -> Pipeline {
                p.0.lock().unwrap().max_rounds = Some(rounds);
                p.clone()
            },
        )
        // The engine passes this pipeline will run, after selection.
        .method("pass_names", |p: &Pipeline| -> Vec<String> {
            build(&p.0.lock().unwrap())
                .pass_names()
                .map(str::to_owned)
                .collect()
        })
        // Add a built-in deobfuscator by name (from `deob::protectors()`).
        .named_method(
            "with_named",
            &["name"],
            |p: &Pipeline, name: XurStr| -> Pipeline {
                p.0.lock().unwrap().named.push((name.to_string(), false));
                p.clone()
            },
        )
        // Like `with_named`, but run even if detection doesn't recognize it.
        .named_method(
            "force_named",
            &["name"],
            |p: &Pipeline, name: XurStr| -> Pipeline {
                p.0.lock().unwrap().named.push((name.to_string(), true));
                p.clone()
            },
        )
        // Subscribe to progress events (detections + per-pass counts).
        .named_method(
            "on_progress",
            &["body"],
            |p: &Pipeline, body: DeobProgress| -> Pipeline {
                p.0.lock().unwrap().on_progress = Some(body);
                p.clone()
            },
        )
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
            |p: &Pipeline, module: super::DotnetModule| -> Result<(), String> {
                (|| {
                    let spec = p.0.lock().unwrap().clone();
                    let built = build(&spec);
                    // A progress-callback error is stashed (the sink can't abort
                    // mid-run) and surfaced once the run ends.
                    let mut cb_err: Option<String> = None;
                    in_place(&module, |m| match &spec.on_progress {
                        Some(body) => {
                            let mut sink = |e: &hao_deob::pipeline::ProgressEvent| {
                                if cb_err.is_none()
                                    && let Err(err) = body.call(e.clone())
                                {
                                    cb_err = Some(err.to_string());
                                }
                            };
                            built.run_with(m, &mut sink)
                        }
                        None => built.run(m),
                    })?;
                    if let Some(err) = cb_err {
                        return Err(err);
                    }
                    for (name, body) in &spec.xur_passes {
                        body.call(module.clone())
                            .map_err(|e| format!("xur deobfuscator `{name}`: {e}"))?;
                    }
                    Ok(())
                })()
            },
        );

    // hao-deob's reflected roots: Detection and the run's ProgressEvent.
    crate::reflect::walk::register(
        registry,
        &mut deob,
        hao_deob::reflect::roots(),
        submodule_of,
        &[],
    );
}
