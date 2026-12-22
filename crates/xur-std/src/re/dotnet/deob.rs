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
//! `hao::Module` is move-only (a pipeline run takes it by value), so the
//! binding takes it out of the shared handle, cleans it, and writes it back,
//! whether or not the run completed: after an error the handle holds the work
//! of every deobfuscator that finished. The handle's lock is not held during
//! the run, so a progress callback that uses the module doesn't hang; it
//! sees an empty module until the run ends.

use std::sync::{Arc, Mutex};

use facet::Facet;
use hao::dotnet::il::MemberToken;
use hao_deob::Deobfuscator;
use hao_deob::pipeline::{DetectionResult, PipelineReport};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, Registry, RunResult, RuntimeError, XurFn, XurStr};

use crate::error_text;
use xur_runtime::lock;

/// A script-defined deobfuscator pass: `fn(module)`.
type XurPass = XurFn<fn(super::DotnetModule)>;

/// A progress subscriber installed with `Pipeline.on_progress`: `fn(event)`,
/// called at detection and around each deobfuscator. The event is hao-deob's
/// reflected `ProgressEvent` (surfaced through the reflect walk, with the
/// `Detected` confidence as the reflected `Detection`). Observe only — it must
/// not touch the module being deobfuscated.
type DeobProgress = XurFn<fn(hao_deob::pipeline::ProgressEvent)>;

#[derive(Default, Clone)]
struct PipeSpec {
    builtins: bool,
    /// Built-in deobfuscators to add, in the order they were picked:
    /// `(name, forced)`. Each names one of `hao_deob::pipeline::builtins()`
    /// (checked when it is picked); a forced one runs even if detection
    /// doesn't recognize the module.
    named: Vec<(String, bool)>,
    /// Script-defined deobfuscators: `(name, callable)`, each called with the
    /// module after the built-in pipeline runs.
    xur_passes: Vec<(String, XurPass)>,
    /// A progress subscriber, if installed with `on_progress`.
    on_progress: Option<DeobProgress>,
    /// Fixpoint cap: stop after this many pipeline re-run rounds.
    max_rounds: Option<u32>,
    /// Whether a run leaves each method's debug info as it found it.
    keep_debug_info: bool,
    /// Whether each round ends with the cleanup of every method; `None` is
    /// the pipeline's own default (on).
    cleanup: Option<bool>,
    /// The most bytes unpacking may inflate a packed payload to.
    max_inflated_bytes: Option<usize>,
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

/// The built-in deobfuscator called `name`.
fn builtin_named(name: &str) -> Option<Box<dyn Deobfuscator>> {
    hao_deob::pipeline::builtins()
        .into_iter()
        .find(|deobfuscator| deobfuscator.name() == name)
}

/// Adds the built-in deobfuscator `name` to the spec and returns the (shared)
/// pipeline so calls chain. A name no built-in has is the script's mistake.
fn push_named(p: &Pipeline, name: &str, forced: bool) -> RunResult<Pipeline> {
    if builtin_named(name).is_none() {
        return Err(RuntimeError::new(format!(
            "no built-in deobfuscator is named `{name}` (see deob::protectors())"
        )));
    }
    lock(&p.0).named.push((name.to_owned(), forced));
    Ok(p.clone())
}

fn build(s: &PipeSpec) -> hao_deob::Pipeline {
    let mut p = if s.builtins {
        hao_deob::Pipeline::with_builtins()
    } else {
        hao_deob::Pipeline::new()
    };
    // `with` runs the deobfuscator only if detection recognizes the module;
    // `force` runs it unconditionally. Names were checked when picked.
    for (name, forced) in &s.named {
        if let Some(deobfuscator) = builtin_named(name) {
            p = if *forced {
                p.force_boxed(deobfuscator)
            } else {
                p.with_boxed(deobfuscator)
            };
        }
    }
    // `max_rounds` caps the pipeline's detect→deobfuscate→cleanup re-run loop.
    if let Some(rounds) = s.max_rounds {
        p = p.max_rounds(rounds);
    }
    if let Some(limit) = s.max_inflated_bytes {
        p = p.max_inflated_bytes(limit);
    }
    if let Some(cleanup) = s.cleanup {
        p = p.cleanup(cleanup);
    }
    p.keep_debug_info(s.keep_debug_info)
}

/// The default block-cleanup leaves whose names are in `names`, as boxed
/// deobfuscators (for `simplify_methods_with`). A name no leaf has is the
/// script's mistake.
fn leaves_named(names: &[String]) -> RunResult<Vec<Box<dyn Deobfuscator>>> {
    let leaves = hao_deob::default_block_leaves();
    if let Some(unknown) = names
        .iter()
        .find(|name| !leaves.iter().any(|leaf| leaf.name() == name.as_str()))
    {
        return Err(RuntimeError::new(format!(
            "no cleanup pass is named `{unknown}` (see deob::engine_passes())"
        )));
    }
    Ok(leaves
        .into_iter()
        .filter(|leaf| names.iter().any(|name| name == leaf.name()))
        .collect())
}

/// Takes the move-only `Module` out of the shared handle, applies `step`
/// with the handle unlocked, and puts back the module `step` returns. Until
/// then the handle reads as an empty module.
fn with_module_taken<R>(
    module: &super::DotnetModule,
    step: impl FnOnce(hao::Module) -> (hao::Module, R),
) -> R {
    let taken = std::mem::take(&mut *lock(&module.0));
    let (module_after, result) = step(taken);
    *lock(&module.0) = module_after;
    result
}

/// Runs the pipeline `spec` describes over `module`, in place. The module is
/// written back however the run ends; the report is of a run that completed.
fn run_spec(spec: &PipeSpec, module: &super::DotnetModule) -> Result<PipelineReport, String> {
    let mut built = build(spec);
    // A progress-callback error is stashed (the sink can't abort mid-run)
    // and returned once the run ends.
    let mut callback_error: Option<String> = None;
    let report = with_module_taken(module, |taken| {
        let outcome = match &spec.on_progress {
            Some(body) => {
                let mut sink = |event: &hao_deob::pipeline::ProgressEvent| {
                    if callback_error.is_none()
                        && let Err(error) = body.call(event.clone())
                    {
                        callback_error = Some(error.to_string());
                    }
                };
                built.run_reporting(taken, &mut sink)
            }
            None => built.run_reporting(taken, &mut hao_deob::NoProgress),
        };
        let report = match outcome.error {
            Some(error) => Err(error_text(error)),
            None => Ok(outcome.report),
        };
        (outcome.module, report)
    })?;
    if let Some(error) = callback_error {
        return Err(error);
    }
    for (name, body) in &spec.xur_passes {
        body.call(module.clone())
            .map_err(|error| format!("xur deobfuscator `{name}`: {error}"))?;
    }
    Ok(report)
}

/// A virtualized method `devirtualize_report` left as a stub, and why.
#[derive(Facet, Clone)]
pub struct SkippedMethod {
    /// The method's full name.
    pub method: String,
    /// Why its bytecode didn't decode or lift.
    pub reason: String,
}

/// What `devirtualize_report` did.
#[derive(Facet, Clone)]
pub struct DevirtualizeReport {
    /// The full name of the interpreter type that was recognised, if one was.
    pub interpreter: Option<String>,
    /// How many stubs got their original IL back.
    pub lifted: i64,
    /// The stubs left in place.
    pub skipped: Vec<SkippedMethod>,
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
            let spec = PipeSpec {
                builtins: true,
                ..Default::default()
            };
            run_spec(&spec, &module).map(|_report| ())
        },
    )
    .named_function(
        "simplify_methods",
        &["module"],
        |module: super::DotnetModule| {
            hao_deob::simplify_methods(&mut lock(&module.0));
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
    // The names of the default block-cleanup leaves (the per-method engine
    // passes `simplify_methods` runs), for `simplify_methods_with`.
    .function("engine_passes", || -> Vec<String> {
        hao_deob::default_block_leaves()
            .iter()
            .map(|leaf| leaf.name().to_string())
            .collect()
    })
    // Identify-only protectors (name a protection without undoing it).
    .function("recognizers", || -> Vec<String> {
        hao_deob::deobfuscators::protectors::recognisers::recognizers()
            .iter()
            .map(|d| d.name().to_string())
            .collect()
    })
    // Run only the named block-cleanup leaves over a module's method bodies (a
    // subset of `simplify_methods`). Returns whether anything changed.
    .named_function(
        "simplify_methods_with",
        &["module", "passes"],
        |module: super::DotnetModule, passes: Vec<String>| -> Raise<bool> {
            Raise(
                leaves_named(&passes)
                    .map(|leaves| hao_deob::simplify_methods_over(&mut lock(&module.0), &leaves)),
            )
        },
    )
    // Individual module-wide passes, for targeted cleanup without a full
    // pipeline. The compressor/deadcode/vm passes mutate in place.
    .named_function(
        "unpack",
        &["module"],
        |module: super::DotnetModule| -> Result<bool, String> {
            use hao_deob::engine::compressor::{DEFAULT_MAX_INFLATED_BYTES, unpack_with_limit};
            unpack_with_limit(&mut lock(&module.0), DEFAULT_MAX_INFLATED_BYTES)
                .into_result()
                .map_err(error_text)
        },
    )
    .named_function(
        "unpack_all",
        &["module"],
        |module: super::DotnetModule| -> Result<usize, String> {
            use hao_deob::engine::compressor::{DEFAULT_MAX_INFLATED_BYTES, unpack_all_with_limit};
            let report = unpack_all_with_limit(&mut lock(&module.0), DEFAULT_MAX_INFLATED_BYTES);
            match report.unreadable {
                Some(reason) => Err(reason),
                None => Ok(report.layers),
            }
        },
    )
    // `unpack_all`, refusing a payload that inflates past
    // `max_inflated_bytes`.
    .named_function(
        "unpack_all_with_limit",
        &["module", "max_inflated_bytes"],
        |module: super::DotnetModule, max_inflated_bytes: i64| -> Raise<Result<usize, String>> {
            use hao_deob::engine::compressor::unpack_all_with_limit;
            Raise(byte_limit(max_inflated_bytes).map(|limit| {
                let report = unpack_all_with_limit(&mut lock(&module.0), limit);
                match report.unreadable {
                    Some(reason) => Err(reason),
                    None => Ok(report.layers),
                }
            }))
        },
    )
    .named_function(
        "is_loader_stub",
        &["module"],
        |module: super::DotnetModule| -> bool {
            hao_deob::engine::compressor::is_loader_stub(&lock(&module.0))
        },
    )
    // Whether the module holds a virtual machine's interpreter, recognised by
    // its structure alone.
    .named_function(
        "vm_present",
        &["module"],
        |module: super::DotnetModule| -> bool { hao_deob::engine::vm::present(&lock(&module.0)) },
    )
    // Removes the virtual machine's interpreter type, for after
    // `devirtualize` has lifted every method that used it; whether a type
    // was removed.
    .named_function(
        "remove_vm_interpreter",
        &["module"],
        |module: super::DotnetModule| -> bool {
            hao_deob::engine::vm::remove_interpreter(&mut lock(&module.0))
        },
    )
    // Whether the module initializer starts with anti-tamper or anti-debug
    // guard calls.
    .named_function(
        "has_module_initializer_guards",
        &["module"],
        |module: super::DotnetModule| -> bool {
            hao_deob::engine::guards::has_module_initializer_guards(&lock(&module.0))
        },
    )
    .named_function(
        "remove_unreachable_types",
        &["module"],
        |module: super::DotnetModule| -> usize {
            hao_deob::remove_unreachable_types(&mut lock(&module.0))
        },
    )
    .named_function(
        "inline_forwarders",
        &["module"],
        |module: super::DotnetModule| -> usize {
            hao_deob::engine::proxies::inline_forwarders(&mut lock(&module.0))
        },
    )
    .named_function(
        "decrypt_constants",
        &["module"],
        |module: super::DotnetModule| -> usize {
            hao_deob::engine::constants::decrypt(&mut lock(&module.0))
        },
    )
    .named_function(
        "devirtualize",
        &["module"],
        |module: super::DotnetModule| -> Result<usize, String> {
            hao_deob::engine::vm::devirtualize(&mut lock(&module.0)).map_err(error_text)
        },
    )
    // `devirtualize`, listing each method it had to leave virtualized
    // instead of failing at the first.
    .named_function(
        "devirtualize_report",
        &["module"],
        |module: super::DotnetModule| -> DevirtualizeReport {
            let report = hao_deob::engine::vm::devirtualize_reporting(&mut lock(&module.0));
            DevirtualizeReport {
                interpreter: report.interpreter.map(|ty| ty.get().full_name()),
                lifted: report.lifted as i64,
                skipped: report
                    .skipped
                    .into_iter()
                    .map(|(method, reason)| SkippedMethod {
                        method: MemberToken::Method(method).display_name(),
                        reason,
                    })
                    .collect(),
            }
        },
    )
    // Restore original names from a `symbols.map` (the `old\tnew` text an
    // `obf::Obfuscator.symbols_map()` produces). Returns the count renamed.
    .named_function(
        "rename_back",
        &["module", "map"],
        |module: super::DotnetModule, map: XurStr| -> usize {
            let symbols = hao_deob::SymbolMap::parse(&map);
            hao_deob::rename_back(&mut lock(&module.0), &symbols)
        },
    );

    deob.ty::<SkippedMethod>();
    deob.ty::<DevirtualizeReport>();
    deob.ty::<Pipeline>()
        // Typed protectors: `with_*` runs only if detection recognizes the
        // target, `force_*` runs unconditionally. (Any other bundled protector
        // is reachable by name with `with_named`/`force_named`.)
        .method("with_confuser_ex", |p: &Pipeline| {
            Raise(push_named(p, hao_deob::ConfuserEx.name(), false))
        })
        .method("force_confuser_ex", |p: &Pipeline| {
            Raise(push_named(p, hao_deob::ConfuserEx.name(), true))
        })
        .method("with_hao_obf", |p: &Pipeline| {
            Raise(push_named(p, hao_deob::HaoObf.name(), false))
        })
        .method("force_hao_obf", |p: &Pipeline| {
            Raise(push_named(p, hao_deob::HaoObf.name(), true))
        })
        .method("with_agile_net", |p: &Pipeline| {
            Raise(push_named(p, hao_deob::AgileNet.name(), false))
        })
        .method("force_agile_net", |p: &Pipeline| {
            Raise(push_named(p, hao_deob::AgileNet.name(), true))
        })
        .method("with_babel", |p: &Pipeline| {
            Raise(push_named(p, hao_deob::Babel.name(), false))
        })
        .method("force_babel", |p: &Pipeline| {
            Raise(push_named(p, hao_deob::Babel.name(), true))
        })
        .method("names", |p: &Pipeline| -> Vec<String> {
            build(&lock(&p.0)).names().map(str::to_owned).collect()
        })
        // Cap the pipeline re-run loop at `rounds` iterations.
        .named_method(
            "max_rounds",
            &["rounds"],
            |p: &Pipeline, rounds: u32| -> Pipeline {
                lock(&p.0).max_rounds = Some(rounds);
                p.clone()
            },
        )
        // Whether a run leaves each method's debug info (sequence points,
        // local names) as it found it.
        .named_method(
            "keep_debug_info",
            &["keep"],
            |p: &Pipeline, keep: bool| -> Pipeline {
                lock(&p.0).keep_debug_info = keep;
                p.clone()
            },
        )
        // Whether each round ends with the cleanup of every method (constant
        // folding, branch simplification, dead code), protected or not. On
        // by default; off, a run changes only what its deobfuscators touch.
        .named_method(
            "cleanup",
            &["enabled"],
            |p: &Pipeline, enabled: bool| -> Pipeline {
                lock(&p.0).cleanup = Some(enabled);
                p.clone()
            },
        )
        // Cap what unpacking a packed module may inflate its payload to.
        .named_method(
            "max_inflated_bytes",
            &["limit"],
            |p: &Pipeline, limit: i64| -> Raise<Pipeline> {
                Raise(byte_limit(limit).map(|limit| {
                    lock(&p.0).max_inflated_bytes = Some(limit);
                    p.clone()
                }))
            },
        )
        // Add a built-in deobfuscator by name (from `deob::protectors()`).
        .named_method(
            "with_named",
            &["name"],
            |p: &Pipeline, name: XurStr| -> Raise<Pipeline> { Raise(push_named(p, &name, false)) },
        )
        // Like `with_named`, but run even if detection doesn't recognize it.
        .named_method(
            "force_named",
            &["name"],
            |p: &Pipeline, name: XurStr| -> Raise<Pipeline> { Raise(push_named(p, &name, true)) },
        )
        // Subscribe to progress events (detections + per-pass counts).
        .named_method(
            "on_progress",
            &["body"],
            |p: &Pipeline, body: DeobProgress| -> Pipeline {
                lock(&p.0).on_progress = Some(body);
                p.clone()
            },
        )
        .named_method(
            "with_xur",
            &["name", "body"],
            |p: &Pipeline, name: XurStr, body: XurPass| -> Pipeline {
                lock(&p.0).xur_passes.push((name.to_string(), body));
                p.clone()
            },
        )
        // Which of the pipeline's deobfuscators recognize `module`, in
        // pipeline order, without changing it.
        .named_method(
            "detect",
            &["module"],
            |p: &Pipeline, module: super::DotnetModule| -> Vec<DetectionResult> {
                let built = build(&lock(&p.0));
                built.detect(&lock(&module.0))
            },
        )
        // `run` and `run_reporting` take the pipeline by value: a method on
        // `&Pipeline` would keep the script's pipeline value locked for the
        // whole run, and a callback that used it would hang.
        .named_function(
            "run",
            &["self", "module"],
            |p: Pipeline, module: super::DotnetModule| -> Result<(), String> {
                let spec = lock(&p.0).clone();
                run_spec(&spec, &module).map(|_report| ())
            },
        )
        // `run`, returning what ran: the rounds, whether the round limit
        // stopped it, and the deobfuscators that ran.
        .named_function(
            "run_reporting",
            &["self", "module"],
            |p: Pipeline, module: super::DotnetModule| -> Result<PipelineReport, String> {
                let spec = lock(&p.0).clone();
                run_spec(&spec, &module)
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

/// A byte count from a script, which can't be negative.
fn byte_limit(limit: i64) -> RunResult<usize> {
    usize::try_from(limit)
        .map_err(|_| RuntimeError::new(format!("a byte limit can't be negative, got {limit}")))
}
