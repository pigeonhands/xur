//! `std::re::dotnet::obf`: obfuscate .NET assemblies with
//! [hao-obf](https://docs.rs/hao-obf) — renaming, control-flow, string/constant
//! encryption and more, as pure IL/metadata transforms.
//!
//! ```text
//! let m = std::re::dotnet::open("App.dll")?;
//! let o = obf::new()
//!     .add_constants(obf::Constants { strings: true, numbers: true, arrays: false })
//!     .add_rename(obf::Rename { mode: obf::NameMode::Short, rename_public: false });
//! o.obfuscate(m)?;
//! std::fs::write("App.obf.dll", o.write(m)?)?;
//! ```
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
use xur_runtime::Registry;
use xur_runtime::registry::ModuleBuilder;

use crate::error_text;

/// One configured protection pass. Thread-safe (plain config data or a marker),
/// unlike the `Box<dyn Protection>` the real obfuscator holds.
#[derive(Clone)]
enum Pass {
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
    passes: Vec<Pass>,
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

fn push(o: &Obfuscator, pass: Pass) -> Obfuscator {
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
            Pass::Constants(c) => o.add_protection(c.clone()),
            Pass::Rename(c) => o.add_protection(c.clone()),
            Pass::ControlFlow(c) => o.add_protection(c.clone()),
            Pass::ReferenceProxy => o.add_protection(ReferenceProxy::default()),
            Pass::TypeScramble => o.add_protection(TypeScramble::default()),
            Pass::AntiDebug => o.add_protection(AntiDebug::default()),
            Pass::AntiIlDasm => o.add_protection(AntiIlDasm::default()),
            Pass::AntiTamper => o.add_protection(AntiTamper::default()),
            Pass::Resources => o.add_protection(Resources::default()),
            #[cfg(feature = "re-dotnet-obf-integrity")]
            Pass::Integrity => {
                o.add_protection(hao_obf::protections::integrity::Integrity::default())
            }
        };
    }
    o
}

fn submodule_of(shape: &facet::Shape) -> Option<&'static str> {
    shape
        .module_path
        .filter(|p| p.starts_with("hao_obf"))
        .map(|_| "")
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
        ty.named_method(
            "add_constants",
            &["cfg"],
            |o: &Obfuscator, cfg: Constants| push(o, Pass::Constants(cfg)),
        )
        .named_method("add_rename", &["cfg"], |o: &Obfuscator, cfg: Rename| {
            push(o, Pass::Rename(cfg))
        })
        .named_method(
            "add_control_flow",
            &["cfg"],
            |o: &Obfuscator, cfg: ControlFlow| push(o, Pass::ControlFlow(cfg)),
        )
        .method("add_reference_proxy", |o: &Obfuscator| {
            push(o, Pass::ReferenceProxy)
        })
        .method("add_type_scramble", |o: &Obfuscator| {
            push(o, Pass::TypeScramble)
        })
        .method("add_anti_debug", |o: &Obfuscator| push(o, Pass::AntiDebug))
        .method("add_anti_ildasm", |o: &Obfuscator| {
            push(o, Pass::AntiIlDasm)
        })
        .method("add_anti_tamper", |o: &Obfuscator| {
            push(o, Pass::AntiTamper)
        })
        .method("add_resources", |o: &Obfuscator| push(o, Pass::Resources))
        .named_method("with_seed", &["seed"], |o: &Obfuscator, seed: u64| {
            o.0.lock().unwrap().seed = Some(seed);
            o.clone()
        })
        .named_method(
            "obfuscate",
            &["module"],
            |o: &Obfuscator, module: super::DotnetModule| -> Result<(), String> {
                let built = build(&o.0.lock().unwrap());
                let mut m = module.0.lock().unwrap();
                built.obfuscate(&mut m).map_err(error_text)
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

        #[cfg(feature = "re-dotnet-obf-integrity")]
        ty.method("add_integrity", |o: &Obfuscator| push(o, Pass::Integrity));
    }

    crate::re::walk::register(
        registry,
        &mut obf,
        hao_obf::reflect::roots(),
        submodule_of,
        &[],
    );
}
