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
    anti_debug::AntiDebug, anti_ildasm::AntiIlDasm, anti_tamper::AntiTamper, constants::Constants,
    controlflow::ControlFlow, reference_proxy::ReferenceProxy, rename::Rename,
    resources::Resources, typescramble::TypeScramble,
};
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{Registry, RunResult, RuntimeError, Value, XurStr};

use crate::error_text;

fn obfuscator_of(v: &Value) -> RunResult<Obfuscator> {
    match v {
        Value::Native(o) => o
            .with(|x: &Obfuscator| x.clone())
            .ok_or_else(|| RuntimeError::new("expected an Obfuscator")),
        _ => Err(RuntimeError::new("expected an Obfuscator")),
    }
}

fn module_handle(v: &Value) -> RunResult<super::DotnetModule> {
    match v {
        Value::Native(o) => o
            .with(|m: &super::DotnetModule| m.clone())
            .ok_or_else(|| RuntimeError::new("expected a Module")),
        _ => Err(RuntimeError::new("expected a Module")),
    }
}

/// A built-in obfuscation protection to add via [`Obfuscator`]`.add`. Thread-safe
/// (plain config data or a marker), unlike the `Box<dyn Protection>` the real
/// obfuscator holds. Reflected, so scripts write `obf::Protection::AntiDebug` or
/// `obf::Protection::Constants(Constants { .. })`.
#[derive(Facet, Clone)]
#[repr(u8)]
pub enum Protection {
    Constants(Constants),
    Rename(Rename),
    ControlFlow(ControlFlow),
    ReferenceProxy,
    TypeScramble,
    AntiDebug,
    AntiIlDasm,
    AntiTamper,
    Resources,
    #[cfg(feature = "re-dotnet-obf-integrity")]
    Integrity,
}

#[derive(Default, Clone)]
struct ObfSpec {
    all: bool,
    seed: Option<u64>,
    passes: Vec<Protection>,
    /// Script-defined protections: `(name, callable)`. Each is called with the
    /// module (a `Module` value) after the built-in passes run.
    xur_passes: Vec<(String, Value)>,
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
        let mut ty = obf.ty::<Obfuscator>("Obfuscator");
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
            |o: &Obfuscator, name: XurStr, body: Value| -> Obfuscator {
                o.0.lock()
                    .unwrap()
                    .xur_passes
                    .push((name.to_string(), body));
                o.clone()
            },
        )
        .raw_method_sig(
            "obfuscate",
            RawSig::new().param("module", "Module").returns("()"),
            |cx, args| {
                let [this, module] = args else {
                    return Err(RuntimeError::new("`obfuscate` takes (module)"));
                };
                let spec = obfuscator_of(this)?.0.lock().unwrap().clone();
                build(&spec)
                    .obfuscate(&mut module_handle(module)?.0.lock().unwrap())
                    .map_err(|e| RuntimeError::new(error_text(e)))?;
                // Then the script-defined protections, over the (unlocked) module.
                for (name, body) in &spec.xur_passes {
                    cx.call(body, std::slice::from_ref(module))
                        .map_err(|e| RuntimeError::new(format!("xur protection `{name}`: {e}")))?;
                }
                Ok(Value::Unit)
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
