//! `std::re::dotnet::obf`: obfuscate .NET assemblies with
//! [hao-obf](https://docs.rs/hao-obf) — renaming, control-flow, string/constant
//! encryption and more, as pure IL/metadata transforms.
//!
//! ```text
//! let m = std::re::dotnet::parse(std::fs::read("App.dll")?)?;
//! let o = obf::new()
//!     .add(obf::Protection::Constants(obf::Constants { strings: true, numbers: true, arrays: false }))
//!     .add(obf::Protection::Rename(obf::Rename { mode: obf::NameMode::Short, rename_public: false }));
//! o.obfuscate(m);
//! std::fs::write_bytes("App.obf.dll", o.write(m)?)?;
//! ```
//!
//! Built-in passes are the [`Protection`] enum, added with `add`. A script can
//! also define its own pass with `add_xur_protection(name, fn(module))`, run
//! after the built-ins.
//!
//! `hao_obf::Obfuscator` holds `Box<dyn Protection>` (not thread-safe), so the
//! binding stores a thread-safe *spec* of passes and builds the real obfuscator
//! inside `obfuscate`/`write`. The `integrity` protection (crypto) is behind the
//! `re-dotnet-obf-integrity` feature and absent when it can't compile (e.g. wasm).

use std::sync::{Arc, Mutex};

use facet::Facet;
use hao_obf::protections::{
    anti_debug::AntiDebug, anti_ildasm::AntiIlDasm, anti_tamper::AntiTamper,
    arithmetic::Arithmetic, constant_pool::ConstantPool, constants::Constants,
    controlflow::ControlFlow, mba::Mba, opaque::OpaquePredicates,
    opaque_field::OpaqueFieldPredicates, reference_proxy::ReferenceProxy, rename::Rename,
    resources::Resources, typescramble::TypeScramble,
};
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

/// A built-in obfuscation protection to add via [`Obfuscator`]`.add`. Thread-safe
/// (plain config data or a marker), unlike the `Box<dyn Protection>` the real
/// obfuscator holds. Reflected, so scripts write `obf::Protection::AntiDebug` or
/// `obf::Protection::Constants(Constants { .. })`.
#[derive(Facet, Clone)]
#[repr(u8)]
pub enum Protection {
    /// Encrypt string literals, integer constants and array initializers,
    /// decoded at run time.
    Constants(Constants),
    /// Rename types, methods and fields.
    Rename(Rename),
    /// Obfuscate control flow: a `switch` dispatcher, or shuffled blocks.
    ControlFlow(ControlFlow),
    /// Route calls through generated proxy methods.
    ReferenceProxy,
    /// Make static methods' class-typed parameters and returns generic, each
    /// call naming the real types.
    TypeScramble,
    /// Exit when a debugger is attached.
    AntiDebug,
    /// Mark the assembly so ILDasm refuses to disassemble it.
    AntiIlDasm,
    /// Check a hash of the file when the module loads, exiting if it was
    /// modified.
    AntiTamper,
    /// Encrypt embedded resources, decrypted when they're read.
    Resources,
    /// Mixed Boolean-Arithmetic: replace a binary op with an equal mixed
    /// bitwise/arithmetic expression.
    Mba,
    /// Integer constant mutation: each `ldc.i4` becomes an equivalent
    /// arithmetic expression.
    Arithmetic,
    /// Prefix each method with an always-true opaque predicate guarding its body.
    OpaquePredicates,
    /// Like [`OpaquePredicates`](Self::OpaquePredicates), but the guard reads an
    /// injected static field.
    OpaqueFieldPredicates,
    /// Collect integer literals into a static array accessed by index.
    ConstantPool,
    /// An RSA-signed integrity check of the file when the module loads.
    #[cfg(feature = "re-dotnet-obf-integrity")]
    Integrity,
}

/// The name hao-obf gives `pass`: what its run reports it as
/// (`"constants"`, `"control-flow"`, ...).
fn name(pass: &Protection) -> String {
    use hao_obf::pipeline::Protection as _;
    match pass {
        Protection::Constants(c) => c.name().to_owned(),
        Protection::Rename(c) => c.name().to_owned(),
        Protection::ControlFlow(c) => c.name().to_owned(),
        Protection::ReferenceProxy => ReferenceProxy::default().name().to_owned(),
        Protection::TypeScramble => TypeScramble::default().name().to_owned(),
        Protection::AntiDebug => AntiDebug::default().name().to_owned(),
        Protection::AntiIlDasm => AntiIlDasm::default().name().to_owned(),
        Protection::AntiTamper => AntiTamper::default().name().to_owned(),
        Protection::Resources => Resources::default().name().to_owned(),
        Protection::Mba => Mba.name().to_owned(),
        Protection::Arithmetic => Arithmetic.name().to_owned(),
        Protection::OpaquePredicates => OpaquePredicates.name().to_owned(),
        Protection::OpaqueFieldPredicates => OpaqueFieldPredicates.name().to_owned(),
        Protection::ConstantPool => ConstantPool.name().to_owned(),
        #[cfg(feature = "re-dotnet-obf-integrity")]
        Protection::Integrity => hao_obf::protections::integrity::Integrity::default()
            .name()
            .to_owned(),
    }
}

#[derive(Default, Clone)]
struct ObfSpec {
    all: bool,
    seed: Option<u64>,
    passes: Vec<Protection>,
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

fn push(o: &Obfuscator, pass: Protection) -> Obfuscator {
    o.0.lock().unwrap().passes.push(pass);
    o.clone()
}

/// Builds the real `hao_obf::Obfuscator` from the thread-safe spec.
fn build(s: &ObfSpec) -> hao_obf::Obfuscator {
    let mut o = if s.all {
        hao_obf::Obfuscator::all()
    } else {
        hao_obf::Obfuscator::new()
    };
    if let Some(seed) = s.seed {
        o = o.with_seed(seed);
    }
    for pass in &s.passes {
        o = match pass {
            Protection::Constants(c) => o.add_protection(c.clone()),
            Protection::Rename(c) => o.add_protection(c.clone()),
            Protection::ControlFlow(c) => o.add_protection(c.clone()),
            Protection::ReferenceProxy => o.add_protection(ReferenceProxy::default()),
            Protection::TypeScramble => o.add_protection(TypeScramble::default()),
            Protection::AntiDebug => o.add_protection(AntiDebug::default()),
            Protection::AntiIlDasm => o.add_protection(AntiIlDasm::default()),
            Protection::AntiTamper => o.add_protection(AntiTamper::default()),
            Protection::Resources => o.add_protection(Resources::default()),
            Protection::Mba => o.add_protection(Mba),
            Protection::Arithmetic => o.add_protection(Arithmetic),
            Protection::OpaquePredicates => o.add_protection(OpaquePredicates),
            Protection::OpaqueFieldPredicates => o.add_protection(OpaqueFieldPredicates),
            Protection::ConstantPool => o.add_protection(ConstantPool),
            #[cfg(feature = "re-dotnet-obf-integrity")]
            Protection::Integrity => {
                o.add_protection(hao_obf::protections::integrity::Integrity::default())
            }
        };
    }
    o
}

fn submodule_of(shape: &facet::Shape) -> Option<&'static str> {
    let path = shape.module_path?;
    // hao-obf's config types and this module's own `Protection` enum all go flat
    // into the `obf` module.
    (path.starts_with("hao_obf") || path.contains("::dotnet::obf")).then_some("")
}

pub(super) fn register(registry: &Registry, dotnet: &mut ModuleBuilder<'_>) {
    let mut obf = dotnet.submodule("obf");

    obf.function("new", || spec(ObfSpec::default()))
        // What the run reports a protection as: "constants", "control-flow", ...
        .named_function("name", &["protection"], |p: Protection| -> String {
            name(&p)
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
        ty.named_method("add", &["protection"], |o: &Obfuscator, p: Protection| {
            push(o, p)
        })
        .named_method("with_seed", &["seed"], |o: &Obfuscator, seed: u64| {
            o.0.lock().unwrap().seed = Some(seed);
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

    // Walk from `Protection` (which reaches the config records/enums) plus hao's
    // own roots, so scripts can construct `obf::Protection::*` and the configs.
    let mut roots = vec![<Protection as Facet>::SHAPE];
    roots.extend_from_slice(hao_obf::reflect::roots());
    crate::re::walk::register(registry, &mut obf, &roots, submodule_of, &[]);
}
