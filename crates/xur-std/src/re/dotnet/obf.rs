//! `std::re::dotnet::obf`: obfuscate .NET assemblies with
//! [hao-obf](https://docs.rs/hao-obf) — renaming, control-flow, string/constant
//! encryption and more, as pure IL/metadata transforms.
//!
//! ```text
//! let m = std::re::dotnet::parse(std::fs::read("App.dll")?)?;
//! let o = obf::new()
//!     .add(obf::Protection::Constants(obf::Constants { strings: true, numbers: true, arrays: false }))
//!     .add(obf::Protection::Rename(obf::Rename { mode: obf::NameMode::Short, rename_public: false, reuse: false, rename_params: false }));
//! o.obfuscate(m)?;
//! std::fs::write_bytes("App.obf.dll", o.write(m)?)?;
//! ```
//!
//! Built-in passes are hao-obf's `BuiltinProtection` enum (surfaced to scripts as
//! `obf::Protection`), added with `add`. A script can also define its own pass
//! with `add_xur_protection(name, fn(module))`, run after the built-ins.
//!
//! A protection's knobs are the fields of its reflected config record, set in
//! the literal: `obf::AntiTamper { action }` and `obf::Integrity { action }`
//! take an `obf::TamperAction` (`Exit(code)` or `FailFast(message?)`),
//! `obf::Arithmetic { max_depth }` bounds each constant's chain, and
//! `obf::Vm { report_skipped }` adds a progress `Report` of the methods it
//! couldn't virtualize.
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
use xur_runtime::lock;

/// A script-defined protection pass: `fn(module)`.
type XurPass = XurFn<fn(super::DotnetModule)>;

/// A progress subscriber installed with `Obfuscator.on_progress`: `fn(event)`,
/// called as each protection runs. The event is hao-obf's reflected
/// `ProgressEvent` (surfaced through the reflect walk, so scripts match its
/// variants directly). The callback observes only — it must not touch the
/// module being obfuscated (it is locked for the duration).
type ObfProgress = XurFn<fn(hao_obf::pipeline::ProgressEvent)>;

/// A method, as seen by a [`scope_matching`] predicate — a flat projection of
/// hao's `Entry<Method>` (which is `!Send` and can't cross the boundary).
#[derive(Facet, Clone)]
struct MethodInfo {
    /// The simple method name.
    name: String,
    /// The declaring type's full name (`Namespace.Type`), empty if detached.
    type_name: String,
    is_public: bool,
    is_static: bool,
}

/// A method-selection predicate for [`Obfuscator::add_for`]: which methods a
/// scoped protection applies to. Built with [`scope_all`]/[`scope_named`]/
/// [`scope_matching`]; the real hao `Scope` is built from this inside the run.
#[derive(Clone)]
enum ScopeKind {
    All,
    Named(String),
    Matching(XurFn<fn(MethodInfo) -> bool>),
}

/// The script-facing scope value (opaque; see [`ScopeKind`]).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Scope(ScopeKind);

impl std::fmt::Display for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            ScopeKind::All => f.write_str("Scope::all"),
            ScopeKind::Named(n) => write!(f, "Scope::named({n})"),
            ScopeKind::Matching(_) => f.write_str("Scope::matching"),
        }
    }
}

#[derive(Default, Clone)]
struct ObfSpec {
    seed: Option<u64>,
    /// Write an obfuscation marker attribute (see `with_marker`).
    marker: Option<bool>,
    /// Write-time metadata tricks: leave tables unsorted / add a decoy `#Strings`.
    unsorted_tables: bool,
    decoy_stream: bool,
    /// Write-time tricks: a decoy `#Strings` heap ahead of the real one, and
    /// fewer PE data directories than reach the CLR header.
    shadow_heap: bool,
    shrink_data_directories: bool,
    passes: Vec<BuiltinProtection>,
    /// Scoped protections: each runs only against the methods its `ScopeKind`
    /// selects (see `add_for`).
    scoped: Vec<(BuiltinProtection, ScopeKind)>,
    /// Script-defined protections: `(name, callback)`. Each is called with the
    /// module after the built-in passes run.
    xur_passes: Vec<(String, XurPass)>,
    /// A progress subscriber, if installed with `on_progress`.
    on_progress: Option<ObfProgress>,
    /// The report of the last `obfuscate` run (recorded name changes), for
    /// `report`/`symbols_map`. `None` until the pipeline has run.
    report: Option<hao_obf::Report>,
    /// A strong-name key for the write path (see `with_signing_key`), parsed
    /// once at set time.
    #[cfg(feature = "re-dotnet-obf-signing")]
    signing_key: Option<hao::dotnet::SnkKey>,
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
    lock(&o.0).passes.push(pass);
    o.clone()
}

/// Builds the real hao `Scope` from a `ScopeKind`. A `Matching` predicate calls
/// the script with each method projected to a [`MethodInfo`]; a callback error
/// is stashed in `pred_err` (the predicate must return a `bool`) and surfaced
/// after the run, with the method treated as non-matching meanwhile.
fn hao_scope(kind: &ScopeKind, pred_err: &Arc<Mutex<Option<String>>>) -> hao_obf::pipeline::Scope {
    use hao_obf::pipeline::Scope;
    match kind {
        ScopeKind::All => Scope::all(),
        ScopeKind::Named(name) => Scope::named(name.clone()),
        ScopeKind::Matching(body) => {
            let body = body.clone();
            let pred_err = pred_err.clone();
            Scope::matching(move |m| {
                let method = m.get();
                let info = MethodInfo {
                    name: method.name.clone(),
                    type_name: method
                        .declaring_type
                        .upgrade()
                        .map(|t| t.get().full_name())
                        .unwrap_or_default(),
                    is_public: method.is_public(),
                    is_static: method.is_static(),
                };
                match body.call(info) {
                    Ok(matched) => matched,
                    Err(e) => {
                        let mut slot = lock(&pred_err);
                        if slot.is_none() {
                            *slot = Some(e.to_string());
                        }
                        false
                    }
                }
            })
        }
    }
}

/// Builds the real `hao_obf::Obfuscator` from the thread-safe spec. Each
/// `BuiltinProtection` is itself a `Protection`, so it is added directly.
/// `pred_err` receives any error raised by a scoped `Matching` predicate.
fn build(s: &ObfSpec, pred_err: &Arc<Mutex<Option<String>>>) -> hao_obf::Obfuscator {
    // `all()` is expanded into explicit `passes` (see the `all` function), so the
    // obfuscator always starts empty here and every pass is visible to `remove`.
    let mut o = hao_obf::Obfuscator::new();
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
    if s.shadow_heap {
        o = o.with_shadow_heap();
    }
    if s.shrink_data_directories {
        o = o.with_shrink_data_directories();
    }
    for pass in &s.passes {
        o = o.add_protection(pass.clone());
    }
    for (pass, kind) in &s.scoped {
        o = o.add_protection_for(pass.clone(), hao_scope(kind, pred_err));
    }
    #[cfg(feature = "re-dotnet-obf-signing")]
    if let Some(key) = &s.signing_key {
        o = o.with_signing_key(key.clone());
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
        // The recommended default-on set, as explicit passes (so `remove` can
        // subtract from it).
        .function("all", || {
            spec(ObfSpec {
                passes: BuiltinProtection::default_set(),
                ..Default::default()
            })
        })
        .named_function("with_seed", &["seed"], |seed: u64| {
            spec(ObfSpec {
                seed: Some(seed),
                ..Default::default()
            })
        })
        // Scopes for `Obfuscator.add_for` — which methods a protection targets.
        .function("scope_all", || Scope(ScopeKind::All))
        .named_function("scope_named", &["name"], |name: XurStr| {
            Scope(ScopeKind::Named(name.to_string()))
        })
        .named_function(
            "scope_matching",
            &["predicate"],
            |predicate: XurFn<fn(MethodInfo) -> bool>| Scope(ScopeKind::Matching(predicate)),
        );

    {
        let mut ty = obf.ty::<Obfuscator>();
        ty.named_method(
            "add",
            &["protection"],
            |o: &Obfuscator, p: BuiltinProtection| push(o, p),
        )
        // Add a protection that runs only against the methods a `Scope` selects
        // (see `scope_all`/`scope_named`/`scope_matching`) — e.g. apply the heavy
        // VM virtualization to a few hand-picked methods instead of everything.
        .named_method(
            "add_for",
            &["protection", "scope"],
            |o: &Obfuscator, p: BuiltinProtection, scope: Scope| -> Obfuscator {
                lock(&o.0).scoped.push((p, scope.0));
                o.clone()
            },
        )
        // Drop every protection of the same kind as `protection` (its config is
        // ignored, matching hao's `remove_protection::<T>()`). Works on passes
        // added with `add`/`add_for` and on an `all()` preset alike, since `all`
        // is expanded into explicit passes — e.g. `all().remove(...)` to subtract
        // one default.
        .named_method(
            "remove",
            &["protection"],
            |o: &Obfuscator, p: BuiltinProtection| -> Obfuscator {
                let kind = std::mem::discriminant(&p);
                let mut s = lock(&o.0);
                s.passes.retain(|x| std::mem::discriminant(x) != kind);
                s.scoped.retain(|(x, _)| std::mem::discriminant(x) != kind);
                drop(s);
                o.clone()
            },
        )
        .named_method("with_seed", &["seed"], |o: &Obfuscator, seed: u64| {
            lock(&o.0).seed = Some(seed);
            o.clone()
        })
        // Write an obfuscation marker attribute on the output (so a later tool —
        // or a deobfuscator — can tell the assembly was processed).
        .named_method(
            "with_marker",
            &["enabled"],
            |o: &Obfuscator, enabled: bool| -> Obfuscator {
                lock(&o.0).marker = Some(enabled);
                o.clone()
            },
        )
        // Write-time metadata tricks that trip naive parsers: leave the metadata
        // tables unsorted, and add a decoy `#Strings` heap.
        .method("with_unsorted_tables", |o: &Obfuscator| -> Obfuscator {
            lock(&o.0).unsorted_tables = true;
            o.clone()
        })
        .method("with_decoy_stream", |o: &Obfuscator| -> Obfuscator {
            lock(&o.0).decoy_stream = true;
            o.clone()
        })
        // Write a second `#Strings` heap of decoy content ahead of the real
        // one: the runtime reads the last heap of a name, a parser that takes
        // the first reads the decoy.
        .method("with_shadow_heap", |o: &Obfuscator| -> Obfuscator {
            lock(&o.0).shadow_heap = true;
            o.clone()
        })
        // Declare fewer PE data directories than reach the CLR header, so a
        // tool that finds the metadata through that directory has to scan
        // for it.
        .method(
            "with_shrink_data_directories",
            |o: &Obfuscator| -> Obfuscator {
                lock(&o.0).shrink_data_directories = true;
                o.clone()
            },
        )
        .named_method(
            "add_xur_protection",
            &["name", "body"],
            |o: &Obfuscator, name: XurStr, body: XurPass| -> Obfuscator {
                lock(&o.0).xur_passes.push((name.to_string(), body));
                o.clone()
            },
        )
        .named_method(
            "on_progress",
            &["body"],
            |o: &Obfuscator, body: ObfProgress| -> Obfuscator {
                lock(&o.0).on_progress = Some(body);
                o.clone()
            },
        )
        // Takes the obfuscator by value: a method on `&Obfuscator` would keep
        // the script's obfuscator value locked for the whole run, and a
        // callback that used it would hang.
        .named_function(
            "obfuscate",
            &["self", "module"],
            |o: Obfuscator, module: super::DotnetModule| -> Result<(), String> {
                (|| {
                    // Clone the spec so the lock is released before the passes run.
                    let spec = lock(&o.0).clone();
                    // A scoped `Matching` predicate can't abort hao mid-run, so its
                    // error is stashed here and surfaced once the run ends.
                    let pred_err = Arc::new(Mutex::new(None));
                    let built = build(&spec, &pred_err);
                    let report = {
                        // The module is taken out of its handle for the run and
                        // put back when the run ends, however it ends, so a
                        // callback that uses the module doesn't wait on its
                        // lock; it sees an empty module until then.
                        let mut m = TakenModule::from(&module);
                        // Always route through `obfuscate_with` (so the Report is
                        // captured); with no subscriber the sink is a no-op. A
                        // subscriber error is stashed — the sink can't abort
                        // mid-run — and surfaced once the run ends.
                        let mut cb_err: Option<String> = None;
                        let mut sink = |e: &hao_obf::pipeline::ProgressEvent| {
                            if let Some(body) = &spec.on_progress
                                && cb_err.is_none()
                                && let Err(err) = body.call(e.clone())
                            {
                                cb_err = Some(err.to_string());
                            }
                        };
                        let report = built
                            .obfuscate_with(&mut m.module, &mut sink)
                            .map_err(error_text)?;
                        if let Some(err) = cb_err {
                            return Err(err);
                        }
                        report
                    };
                    // A scope predicate that raised aborts the whole operation.
                    if let Some(err) = lock(&pred_err).take() {
                        return Err(format!("scope predicate: {err}"));
                    }
                    // Then the script-defined protections, over the (unlocked) module.
                    for (name, body) in &spec.xur_passes {
                        body.call(module.clone())
                            .map_err(|e| format!("xur protection `{name}`: {e}"))?;
                    }
                    // Record the run's report for `report`/`symbols_map`.
                    lock(&o.0).report = Some(report);
                    Ok(())
                })()
            },
        )
        .named_method(
            "write",
            &["module"],
            |o: &Obfuscator, module: super::DotnetModule| -> Result<Vec<u8>, String> {
                // `write` only runs the protections' write-time hooks, never a
                // scope predicate, so the error stash here stays unused.
                let pred_err = Arc::new(Mutex::new(None));
                let built = build(&lock(&o.0), &pred_err);
                let m = lock(&module.0);
                built.write(&m).map_err(error_text)
            },
        )
        // The report of the last `obfuscate` run: the recorded name changes
        // (`report.symbols`, each with `.old`/`.new`). Empty before a run.
        .method("report", |o: &Obfuscator| -> hao_obf::Report {
            lock(&o.0).report.clone().unwrap_or_default()
        })
        // The rename map of the last run as `old\tnew` lines (the contents of a
        // `symbols.map` file), for a later `deob::rename_back`. Empty before a
        // run or when nothing was renamed.
        .method("symbols_map", |o: &Obfuscator| -> String {
            lock(&o.0)
                .report
                .as_ref()
                .map(|r| r.symbols_map())
                .unwrap_or_default()
        });

        // Strong-name signing (behind `re-dotnet-obf-signing`): the write path
        // signs with the given `.snk` blob (a full private key signs for real; a
        // public blob delay-signs). The key is parsed once here, so a bad blob
        // fails now rather than at `write`.
        #[cfg(feature = "re-dotnet-obf-signing")]
        ty.named_method(
            "with_signing_key",
            &["snk"],
            |o: &Obfuscator, snk: Vec<u8>| -> Result<Obfuscator, String> {
                let key = hao::dotnet::SnkKey::from_snk(&snk).map_err(error_text)?;
                lock(&o.0).signing_key = Some(key);
                Ok(o.clone())
            },
        );
    }

    // A `Scope` is opaque (it may hold a script predicate); `MethodInfo` is the
    // reflected record a `scope_matching` predicate receives.
    obf.ty::<Scope>();
    obf.ty::<MethodInfo>();

    // hao-obf's reflected config records/enums (Constants, Rename, ControlFlow,
    // Mode, NameMode, ProgressEvent, BuiltinProtection). `BuiltinProtection` is
    // registered by hand as `Protection` (its own name), so scripts write
    // `obf::Protection::*`; the walk is told to skip it and surfaces the rest.
    obf.reflect_type::<BuiltinProtection>("Protection");
    crate::reflect::walk::register(
        registry,
        &mut obf,
        hao_obf::reflect::roots(),
        submodule_of,
        &[<BuiltinProtection as Facet>::SHAPE],
    );
}

#[cfg(all(test, feature = "re-dotnet-obf-signing"))]
mod signing_tests {
    use super::*;

    /// A minimal CAPI `PUBLICKEYBLOB` (`sn -p` shape) with a 1024-bit modulus:
    /// a public key delay-signs, so no real key material or external tool is
    /// needed. Layout per `SnkKey::from_snk`: BLOBHEADER(8), RSAPUBKEY
    /// (magic/bitlen/pubexp), then the modulus.
    fn public_blob() -> Vec<u8> {
        let mut b = vec![0x06, 0x02, 0x00, 0x00]; // PUBLICKEYBLOB, v2, reserved
        b.extend_from_slice(&0x2400u32.to_le_bytes()); // CALG_RSA_SIGN
        b.extend_from_slice(&0x3141_5352u32.to_le_bytes()); // "RSA1"
        b.extend_from_slice(&1024u32.to_le_bytes()); // bitlen
        b.extend_from_slice(&65537u32.to_le_bytes()); // pubexp
        b.extend_from_slice(&[0xFF; 128]); // modulus (1024 bits)
        b
    }

    #[test]
    fn signing_key_parses_and_wires_into_build() {
        let blob = public_blob();
        let key = hao::dotnet::SnkKey::from_snk(&blob).expect("public SNK blob parses");
        // The spec's signing branch builds without panicking (the real signing
        // effect on the written image is hao-obf's own tested concern).
        let spec = ObfSpec {
            signing_key: Some(key),
            ..Default::default()
        };
        let pred_err = Arc::new(Mutex::new(None));
        let _ = build(&spec, &pred_err);
    }

    #[test]
    fn bad_signing_blob_is_rejected() {
        assert!(hao::dotnet::SnkKey::from_snk(b"not a key").is_err());
    }
}

/// A module taken out of its shared handle, put back when this is dropped.
/// Until then the handle is unlocked and reads as an empty module.
struct TakenModule<'handle> {
    handle: &'handle super::DotnetModule,
    module: hao::Module,
}

impl<'handle> From<&'handle super::DotnetModule> for TakenModule<'handle> {
    fn from(handle: &'handle super::DotnetModule) -> Self {
        TakenModule {
            handle,
            module: std::mem::take(&mut *lock(&handle.0)),
        }
    }
}

impl Drop for TakenModule<'_> {
    fn drop(&mut self) {
        *lock(&self.handle.0) = std::mem::take(&mut self.module);
    }
}
