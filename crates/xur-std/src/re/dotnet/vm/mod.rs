//! `std::re::dotnet::vm`: statically evaluate .NET IL with
//! [hao-vm](https://docs.rs/hao-vm) — a sandboxed interpreter with no runtime,
//! for cracking obfuscator string/constant decoders.
//!
//! ```text
//! let m = std::re::dotnet::open("Protected.dll")?;
//! let decode = m.find_method("Decoder", "Get")?;
//! let v = vm::run_method(decode, [vm::Value::I32(1337)]);   // Option<Value>
//! match v { Some(vm::Value::Str(s)) => io::println("{}", s), _ => {} }
//! ```
//!
//! `hao_vm::Value` is interpreter-local (`Rc`-based, single-threaded), so the
//! binding never holds one across the VM boundary: it projects into [`VmValue`],
//! an owned, thread-safe reflected enum scripts build (`vm::Value::I32(5)`) and
//! `match` on. An array (a `byte[]`, say) is a `Value::Array`; `vm::bytes` builds
//! one from raw bytes and `vm::as_bytes` reads it back. A .NET string is a
//! `Value::Str`, or a `Value::Utf16` of its code units when it holds a lone
//! surrogate (common in decrypted data) that a script string can't. An object argument is
//! built with `vm::object(ty, [(name, value), …])`, and the real `hao_vm` object
//! is materialized (via `ObjectBuilder`) inside the call that consumes it.
//!
//! `vm::run_method_with` takes [`Options`]: files the method may read (given, or
//! read by a script callback; nothing else is readable), running the type's
//! static constructor first, the step budget, and hooks into the run — per
//! instruction (`on_step`), per opcode (`machine`), per P/Invoke (`pinvoke`)
//! and per BCL member (`intrinsics`, see [`intrinsics`]). `vm::eval_with` and
//! `vm::eval_report` run a bare body under the same options.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

mod intrinsics;
mod machine;
mod pinvoke;
mod step;

use facet::Facet;
use hao::dotnet::il::MemberToken;
use hao_vm::{
    DefaultIntrinsics, EnvProvider, FileIo, Host, Limit, ObjectBuilder, OnMissing,
    ResourceProvider, Run, StaticStore, Value, VmOptions, VmReport, VmString,
};
use xur_runtime::lock;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Registry, XurFn, XurStr};

/// How many array elements a result keeps (the rest are left out).
const MAX_ITEMS: usize = 1 << 16;

/// A thread-safe object spec: a type and its set fields. `hao_vm::Value::Object`
/// is `Rc`-based, so the binding never holds one across the VM boundary — it
/// carries this spec and builds the real object inside the interpreter call.
/// Opaque (like a `VmValue::Object` payload): scripts build it with `vm::object`
/// rather than constructing it directly.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct ObjSpec {
    ty: super::DotnetTypeDef,
    fields: Vec<(String, VmValue)>,
}

/// A statically-evaluated IL value, as scripts see it: a reflected enum they
/// construct (`vm::Value::I32(5)`) and `match` on. An owned, thread-safe
/// projection of a `hao_vm::Value` (which is `Rc`-based and interpreter-local,
/// so never held across the boundary). `Object` carries a spec built inside the
/// call; `Other` is a value the binding doesn't marshal (a stream, say), by kind.
#[derive(Facet, Clone)]
#[repr(u8)]
// Script-facing data: some payloads are read only through reflection (`match`),
// never by Rust (e.g. `Other`'s kind string).
#[allow(dead_code)]
pub enum VmValue {
    Unknown,
    Null,
    I32(i32),
    I64(i64),
    F64(f64),
    Str(String),
    /// A string holding a lone surrogate (half of a UTF-16 pair), which a script
    /// string can't: its UTF-16 code units, kept exactly.
    Utf16(Vec<u16>),
    /// An array's elements (a result's first [`MAX_ITEMS`]).
    Array(Vec<VmValue>),
    /// An object argument built with `vm::object`.
    Object(ObjSpec),
    /// A value the binding doesn't marshal (stream/ref/…), named by kind.
    Other(String),
}

fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::Unknown => "unknown",
        Value::Null => "null",
        Value::I32(_) => "i32",
        Value::I64(_) => "i64",
        Value::F64(_, _) => "f64",
        Value::Str(_) => "str",
        Value::Array(_) => "array",
        Value::Encoding(_) => "encoding",
        Value::ElemRef(_, _) => "elem_ref",
        Value::LocalRef(_) => "local_ref",
        Value::ArgRef(_) => "arg_ref",
        Value::BoxRef(_) => "box_ref",
        Value::BytePtr(_, _) => "byte_ptr",
        Value::TypedRef(_) => "typed_ref",
        Value::Bcl(_) => "bcl",
        Value::Native(_) => "native",
        Value::Object(_) => "object",
        Value::FieldRef(_, _) => "field_ref",
        Value::StaticRef(_) => "static_ref",
        Value::Boxed(_) => "boxed",
        Value::Type(_) => "type",
    }
}

/// Builds a real object from a spec, or `None` if a named field isn't on the
/// type (the consuming `field_named` would have swallowed the builder).
fn build_object(spec: &ObjSpec) -> Option<Value> {
    let mut b = ObjectBuilder::new(spec.ty.0.clone());
    for (name, fv) in &spec.fields {
        b = b.field_named(name, value_of(fv))?;
    }
    Some(b.build())
}

/// An array's elements as bytes, if each is a known integer that fits one.
fn bytes_of(items: &[VmValue]) -> Option<Vec<u8>> {
    items
        .iter()
        .map(|v| match v {
            VmValue::I32(n) => u8::try_from(*n)
                .ok()
                .or_else(|| i8::try_from(*n).ok().map(|b| b as u8)),
            VmValue::I64(n) => u8::try_from(*n).ok(),
            _ => None,
        })
        .collect()
}

/// Projects a `hao_vm::Value` (interpreter-local) into the owned, thread-safe
/// script [`VmValue`] enum.
fn project(v: Value) -> VmValue {
    match v {
        Value::Unknown => VmValue::Unknown,
        Value::Null => VmValue::Null,
        Value::I32(n) => VmValue::I32(n),
        Value::I64(n) => VmValue::I64(n),
        Value::F64(x, _) => VmValue::F64(x),
        Value::Str(s) => match s.to_string() {
            Some(text) => VmValue::Str(text),
            None => VmValue::Utf16(s.units().to_vec()),
        },
        Value::Array(items) => VmValue::Array(
            items
                .borrow()
                .iter()
                .take(MAX_ITEMS)
                .cloned()
                .map(project)
                .collect(),
        ),
        ref other => VmValue::Other(kind_of(other).to_owned()),
    }
}

/// Lifts a script [`VmValue`] back into a `hao_vm::Value` for a call.
fn value_of(vv: &VmValue) -> Value {
    match vv {
        VmValue::Unknown | VmValue::Other(_) => Value::Unknown,
        VmValue::Null => Value::Null,
        VmValue::I32(n) => Value::I32(*n),
        VmValue::I64(n) => Value::I64(*n),
        VmValue::F64(x) => Value::F64(*x, hao_vm::value::FloatWidth::R8),
        VmValue::Str(s) => Value::Str(VmString::from(s.as_str())),
        VmValue::Utf16(units) => Value::Str(VmString::from_units(units.as_slice())),
        VmValue::Object(spec) => build_object(spec).unwrap_or(Value::Unknown),
        VmValue::Array(items) => {
            // `Array` is now `Rc<RefCell<ArrayData>>`; `ArrayData: From<Vec<Value>>`
            // gives an array of unknown element type, as before.
            let data: hao_vm::value::ArrayData =
                items.iter().map(value_of).collect::<Vec<_>>().into();
            Value::Array(Rc::new(RefCell::new(data)))
        }
    }
}

/// A script callback that reads a file the method asks for: `fn(path) -> bytes?`.
type Reader = XurFn<fn(String) -> Option<Vec<u8>>>;

/// What [`Options`] holds.
#[derive(Clone, Default)]
struct RunSpec {
    files: HashMap<String, Vec<u8>>,
    reader: Option<Reader>,
    /// Resolves an embedded resource by name: `fn(name) -> bytes?` (for
    /// `Assembly.GetManifestResourceStream`); same shape as `reader`.
    resources: Option<Reader>,
    /// The value `Environment.ProcessorCount` folds to.
    processor_count: Option<i32>,
    cctor: bool,
    budget: Option<usize>,
    /// Max nested in-module call depth before the run bails (runaway recursion).
    call_depth: Option<usize>,
    /// Largest `newarr` length still modeled as a real array (memory-exhaustion
    /// vector); a larger known length bails.
    array_len: Option<i32>,
    /// What a run with a configured `machine` does when it reaches a disabled
    /// opcode: `Error` (loud, the default) or `Bail` (quiet "couldn't fold").
    on_missing: Option<OnMissing>,
    /// Called before each instruction (see [`step`]).
    on_step: Option<step::StepFn>,
    /// Called for each P/Invoke call the run reaches (see [`pinvoke`]).
    pinvoke: Option<pinvoke::PinvokeFn>,
    /// Per-opcode overrides/disables for the run (see [`machine`]).
    machine: Option<machine::MachineSpec>,
    /// Script hooks for the BCL members the run reaches (see [`intrinsics`]).
    intrinsics: Option<intrinsics::HandlerSpec>,
    /// How much of the outside world the run may touch.
    purity: Option<hao_vm::Purity>,
    /// Whether the report lists the statics the run read and the types it used.
    record_statics: bool,
    /// The bytes of host memory the run's allocations may take in all.
    heap_bytes: Option<usize>,
}

/// Settings for `vm::run_method_with`, built with `vm::options()` and chained.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Options(Arc<Mutex<RunSpec>>);

/// File reads for a run: the files given, then the reader; a reader's error
/// is kept and reported when the run ends.
struct Files<'a> {
    spec: &'a RunSpec,
    error: RefCell<Option<String>>,
}

impl FileIo for Files<'_> {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        if let Some(data) = self.spec.files.get(path) {
            return Some(data.clone());
        }
        let reader = self.spec.reader.as_ref()?;
        match reader.call(path.to_owned()) {
            Ok(data) => data,
            Err(e) => {
                self.error.borrow_mut().get_or_insert(e.to_string());
                None
            }
        }
    }
}

/// Embedded-resource reads for a run (`Assembly.GetManifestResourceStream`),
/// resolved by the `resources` callback; its error is kept and reported when the
/// run ends.
struct Resources<'a> {
    reader: &'a Reader,
    error: RefCell<Option<String>>,
}

impl ResourceProvider for Resources<'_> {
    fn resource(&self, name: &str) -> Option<Vec<u8>> {
        match self.reader.call(name.to_owned()) {
            Ok(data) => data,
            Err(e) => {
                self.error.borrow_mut().get_or_insert(e.to_string());
                None
            }
        }
    }
}

/// The environment values a run folds (currently `Environment.ProcessorCount`).
struct Env {
    processor_count: i32,
}

impl EnvProvider for Env {
    fn processor_count(&self) -> i32 {
        self.processor_count
    }
}

/// Builds the `VmOptions` from `spec` (files, limits, policy, and the transient
/// `!Send` hooks), runs `call` inside them, then surfaces any script-callback
/// error stashed during the run (override_op / on_step / pinvoke / a file read)
/// as the `Err`. Shared by every `run_*_with` entry point.
fn build_and_run<R>(
    spec: &RunSpec,
    call: impl FnOnce(&mut StaticStore, VmOptions) -> R,
) -> Result<R, String> {
    let io = Files {
        spec,
        error: RefCell::new(None),
    };
    let resources = spec.resources.as_ref().map(|reader| Resources {
        reader,
        error: RefCell::new(None),
    });
    let env = spec
        .processor_count
        .map(|processor_count| Env { processor_count });
    // The file/resource/environment hosts live inside `DefaultIntrinsics` now
    // (reached through `Host::intrinsics`), not as direct `Host` fields. Start
    // from the sandboxed base and enable only what the spec supplied.
    let mut intrinsics = DefaultIntrinsics::SANDBOXED.with_io(&io);
    if let Some(r) = resources.as_ref() {
        intrinsics = intrinsics.with_resources(r as &dyn ResourceProvider);
    }
    if let Some(e) = env.as_ref() {
        intrinsics = intrinsics.with_env(e as &dyn EnvProvider);
    }
    // Script hooks wrap the default, which keeps the hosts above: a member a
    // hook passes on is answered exactly as it would be with no hook.
    let scripted = spec
        .intrinsics
        .as_ref()
        .map(|hooks| intrinsics::ScriptIntrinsics {
            spec: hooks,
            default: &intrinsics,
            error: RefCell::new(None),
        });
    let handler: &dyn hao_vm::Intrinsics = match scripted.as_ref() {
        Some(s) => s,
        None => &intrinsics,
    };
    let mut options = VmOptions {
        host: Host {
            intrinsics: handler,
            ..Host::default()
        },
        ..VmOptions::default()
    };
    if let Some(budget) = spec.budget {
        options.limits.steps = budget;
    }
    if let Some(depth) = spec.call_depth {
        options.limits.call_depth = depth;
    }
    if let Some(len) = spec.array_len {
        options.limits.array_len = len;
    }
    if let Some(policy) = spec.on_missing {
        options.on_missing = policy;
    }
    if let Some(bytes) = spec.heap_bytes {
        options.limits.heap_bytes = bytes;
    }
    if let Some(purity) = spec.purity {
        options.purity = purity;
    }
    options.record_statics = spec.record_statics;
    // Static constructors run as .NET runs them, on a type's first use (the
    // method's own type first); `on_step` sees them as calls.
    options.init_types = spec.cctor;
    let mut statics = StaticStore::new();
    let stepper = spec.on_step.as_ref().map(|on_step| step::Stepper {
        on_step,
        error: RefCell::new(None),
    });
    options.host.debug = stepper.as_ref().map(|s| s as &dyn hao_vm::DebugHook);
    let pinvoke = spec.pinvoke.as_ref().map(|hook| pinvoke::Pinvoke {
        hook,
        error: RefCell::new(None),
    });
    options.host.pinvoke = pinvoke.as_ref().map(|p| p as &dyn hao_vm::ExternHandler);
    // The opcode layer (override_op/disable), built transiently: the `Vm` and
    // its `!Send` override closures live only for this run. A closure's script
    // error is stashed in `machine_error` and surfaces after the run.
    let machine_error = Rc::new(RefCell::new(None));
    let machine = spec
        .machine
        .as_ref()
        .map(|m| machine::build(m, Rc::clone(&machine_error)));
    options.vm = machine.as_ref();
    let out = call(&mut statics, options);
    if let Some(e) = machine_error.borrow_mut().take() {
        return Err(format!("override_op: {e}"));
    }
    if let Some(e) = stepper.and_then(|s| s.error.into_inner()) {
        return Err(format!("on_step: {e}"));
    }
    if let Some(e) = pinvoke.and_then(|p| p.error.into_inner()) {
        return Err(format!("pinvoke: {e}"));
    }
    if let Some(e) = scripted.and_then(|s| s.error.into_inner()) {
        return Err(format!("intrinsics: {e}"));
    }
    if let Some(e) = io.error.into_inner() {
        return Err(format!("reading a file: {e}"));
    }
    if let Some(e) = resources.and_then(|r| r.error.into_inner()) {
        return Err(format!("reading a resource: {e}"));
    }
    Ok(out)
}

/// What a `*_with` / `*_report` entry point runs: an in-module method, or a
/// bare body (which may then touch statics, kept in the run's store).
#[derive(Clone, Copy)]
enum RunTarget<'a> {
    Method(&'a super::DotnetMethodEntry),
    Body(&'a super::DotnetMethodBody),
    /// A body run as if it were the method's own: the method gives the
    /// signature, the generic context and the declaring type.
    BodyOf(&'a super::DotnetMethodEntry, &'a super::DotnetMethodBody),
}

impl<'a> RunTarget<'a> {
    fn run(self, args: &'a [Value]) -> Run<'a> {
        match self {
            RunTarget::Method(method) => Run::method(&method.0),
            RunTarget::Body(body) => Run::body(&body.0),
            RunTarget::BodyOf(method, body) => Run::body_of(&method.0, &body.0),
        }
        .args(args)
    }
}

fn run_with(target: RunTarget<'_>, args: Vec<VmValue>, spec: &RunSpec) -> Result<VmValue, String> {
    let vals = args_to_values(args);
    let result = build_and_run(spec, |statics, options| {
        target
            .run(&vals)
            .statics(statics)
            .options(options)
            .explained()
    })?;
    result.map(project).map_err(|e| e.to_string())
}

/// Runs `target` and returns the run report (why it did or did not fold),
/// whatever the outcome; `Err` only when it can't be interpreted at all.
fn run_report_with(
    target: RunTarget<'_>,
    args: Vec<VmValue>,
    spec: &RunSpec,
) -> Result<Report, String> {
    let vals = args_to_values(args);
    let reported = build_and_run(spec, |statics, options| {
        target
            .run(&vals)
            .statics(statics)
            .options(options)
            .reported()
    })?;
    reported
        .map(|(_, report)| Report::from(report))
        .map_err(|e| e.to_string())
}

/// The exception that left a run uncaught, from `Report.exception`.
#[derive(Facet, Clone, Debug, PartialEq, Eq)]
pub struct ThrownException {
    /// The full name of its type, such as `System.FormatException`.
    pub type_name: String,
    /// Its message, when it has one.
    pub message: Option<String>,
}

/// Where a type's initialization stood when a run first used it.
#[derive(Facet, Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Initialization {
    /// It had started before the run.
    Earlier,
    /// The run started it: the type's static constructor, if it has one, ran
    /// as part of the run.
    ByThisRun,
    /// It hadn't started and the run didn't start it.
    NotStarted,
    /// A state the interpreter reports that has no name here yet.
    Other,
}

/// A type a run used, from `StaticsUsed.types`.
#[derive(Facet, Clone, Debug, PartialEq, Eq)]
pub struct TypeUsed {
    /// The type's full name.
    pub ty: String,
    /// Where its initialization stood when the run first used it.
    pub initialization: Initialization,
    /// A method of it was entered.
    pub method_entered: bool,
    /// A static field of it was read or written, or had its address taken.
    pub static_accessed: bool,
    /// An instance of it was created.
    pub instance_created: bool,
}

/// The statics a run read and the types it used, from `Report.statics`.
#[derive(Facet, Clone, Debug, Default, PartialEq, Eq)]
pub struct StaticsUsed {
    /// Every static field the run read, each once, in the order first read,
    /// as `Namespace.Type::Name`.
    pub read: Vec<String>,
    /// Every type the run used in a way that initializes it in .NET, in the
    /// order first used.
    pub types: Vec<TypeUsed>,
}

impl From<&hao_vm::StaticsUsed> for StaticsUsed {
    fn from(used: &hao_vm::StaticsUsed) -> Self {
        StaticsUsed {
            read: used
                .read
                .iter()
                .map(|read| MemberToken::Field(read.field.clone()).display_name())
                .collect(),
            types: used
                .types
                .iter()
                .map(|used| TypeUsed {
                    ty: used.ty.get().full_name(),
                    initialization: match used.initialization {
                        hao_vm::Initialization::Earlier => Initialization::Earlier,
                        hao_vm::Initialization::ByThisRun => Initialization::ByThisRun,
                        hao_vm::Initialization::NotStarted => Initialization::NotStarted,
                        // The interpreter's enum is open to new states.
                        _ => Initialization::Other,
                    },
                    method_entered: used.uses.method_entered,
                    static_accessed: used.uses.static_accessed,
                    instance_created: used.uses.instance_created,
                })
                .collect(),
        }
    }
}

/// A run's diagnostics as a script reads them: [`VmReport`] with the live
/// values it carries (the thrown exception object, the recorded statics),
/// which belong to the run and can't leave its thread, given by name:
/// `exception` is the thrown exception's type and message, and `statics`
/// names the fields and types.
#[derive(Facet, Clone, Debug, Default)]
pub struct Report {
    /// BCL methods called that no intrinsics handler took.
    pub unmodeled_calls: Vec<hao_vm::UnmodeledCall>,
    /// A debugger stopped the run.
    pub stopped: bool,
    /// Instructions executed, across nested calls.
    pub steps: usize,
    /// Heap bytes allocated, across nested calls.
    pub heap_bytes: usize,
    /// The resource limit the run bailed on, if any.
    pub limit_hit: Option<Limit>,
    /// The opcode the installed machine disables that the run reached.
    pub missing: Option<hao::dotnet::il::OpCode>,
    /// The opcode the VM doesn't model that the run reached.
    pub not_modeled: Option<hao::dotnet::il::OpCode>,
    /// The exception that left the method uncaught, as `Type: message`.
    pub thrown: Option<String>,
    /// Things the run did that are allowed but likely mistakes.
    pub warnings: Vec<hao_vm::VmWarning>,
    /// The first instruction that couldn't be interpreted.
    pub stop: Option<hao_vm::StopSite>,
    /// What the run was refused under its purity, if anything.
    pub impurity: Option<hao_vm::Impurity>,
    /// The exception `thrown` describes, as its type's name and its message.
    pub exception: Option<ThrownException>,
    /// The static fields the run read and the types it used, when the run
    /// was asked to keep them (`Options.record_statics`).
    pub statics: Option<StaticsUsed>,
}

impl From<VmReport> for Report {
    fn from(report: VmReport) -> Self {
        // `thrown` is `Type: message`, or the type alone for an exception
        // with no message.
        let exception = match (&report.exception, &report.thrown) {
            (Some(_), Some(thrown)) => Some(match thrown.split_once(": ") {
                Some((type_name, message)) => ThrownException {
                    type_name: type_name.to_owned(),
                    message: Some(message.to_owned()),
                },
                None => ThrownException {
                    type_name: thrown.clone(),
                    message: None,
                },
            }),
            (Some(_), None) | (None, Some(_)) | (None, None) => None,
        };
        Self {
            exception,
            statics: report.statics.as_deref().map(StaticsUsed::from),
            unmodeled_calls: report.unmodeled_calls,
            stopped: report.stopped,
            steps: report.steps,
            heap_bytes: report.heap_bytes,
            limit_hit: report.limit_hit,
            missing: report.missing,
            not_modeled: report.not_modeled,
            thrown: report.thrown,
            warnings: report.warnings,
            // Unboxed: a script reads a boxed field as the box's address.
            stop: report.stop.map(|site| *site),
            impurity: report.impurity.map(|impurity| *impurity),
        }
    }
}

fn args_to_values(args: Vec<VmValue>) -> Vec<Value> {
    args.iter().map(value_of).collect()
}

pub(super) fn register(_registry: &Registry, dotnet: &mut ModuleBuilder<'_>) {
    let mut vm = dotnet.submodule("vm");

    vm.named_function(
        "run_method",
        &["method", "args"],
        |method: super::DotnetMethodEntry, args: Vec<VmValue>| -> Option<VmValue> {
            hao_vm::run_method(&method.0, &args_to_values(args)).map(project)
        },
    )
    .named_function(
        "run_method_explained",
        &["method", "args"],
        |method: super::DotnetMethodEntry, args: Vec<VmValue>| -> Result<VmValue, String> {
            hao_vm::run_method_explained(&method.0, &args_to_values(args))
                .map(project)
                .map_err(|e| e.to_string())
        },
    )
    .named_function(
        "run_method_with",
        &["method", "args", "options"],
        |method: super::DotnetMethodEntry,
         args: Vec<VmValue>,
         options: Options|
         -> Result<VmValue, String> {
            let spec = lock(&options.0).clone();
            run_with(RunTarget::Method(&method), args, &spec)
        },
    )
    // The run's diagnostics (why it did or did not fold): a `Report` with
    // `unmodeled_calls`, `stopped`, `steps`, `limit_hit` and `missing`. Useful
    // when `run_method_with` returns `None`/an error and you want to know why —
    // the first unmodeled call is usually the next thing to model.
    .named_function(
        "run_method_report",
        &["method", "args", "options"],
        |method: super::DotnetMethodEntry,
         args: Vec<VmValue>,
         options: Options|
         -> Result<Report, String> {
            let spec = lock(&options.0).clone();
            run_report_with(RunTarget::Method(&method), args, &spec)
        },
    )
    // Runs `body` as if it were `method`'s own: the method gives the
    // signature, the generic context and the declaring type (so the run
    // initializes that type and reads its statics), the body gives the code.
    .named_function(
        "run_body_of",
        &["method", "body", "args", "options"],
        |method: super::DotnetMethodEntry,
         body: super::DotnetMethodBody,
         args: Vec<VmValue>,
         options: Options|
         -> Result<VmValue, String> {
            let spec = lock(&options.0).clone();
            run_with(RunTarget::BodyOf(&method, &body), args, &spec)
        },
    )
    // The `Report` of a `run_body_of` run.
    .named_function(
        "run_body_of_report",
        &["method", "body", "args", "options"],
        |method: super::DotnetMethodEntry,
         body: super::DotnetMethodBody,
         args: Vec<VmValue>,
         options: Options|
         -> Result<Report, String> {
            let spec = lock(&options.0).clone();
            run_report_with(RunTarget::BodyOf(&method, &body), args, &spec)
        },
    )
    .function("options", || {
        Options(Arc::new(Mutex::new(RunSpec::default())))
    })
    // A `byte[]` argument from raw bytes — the array elements are `Value::I32`s,
    // so this is just shorthand for `Value::Array([Value::I32(..), ...])`.
    .named_function("bytes", &["data"], |data: Vec<u8>| -> VmValue {
        VmValue::Array(data.into_iter().map(|b| VmValue::I32(b as i32)).collect())
    })
    .named_function(
        "eval",
        &["body", "args"],
        |body: super::DotnetMethodBody, args: Vec<VmValue>| -> Option<VmValue> {
            hao_vm::eval(&body.0, &args_to_values(args)).map(project)
        },
    )
    .named_function(
        "eval_with_budget",
        &["body", "args", "budget"],
        |body: super::DotnetMethodBody, args: Vec<VmValue>, budget: usize| -> Option<VmValue> {
            let options = VmOptions {
                limits: hao_vm::VmLimits {
                    steps: budget,
                    ..hao_vm::VmLimits::default()
                },
                ..VmOptions::default()
            };
            Run::body(&body.0)
                .args(&args_to_values(args))
                .options(options)
                .value()
                .map(project)
        },
    )
    // `eval` under `Options` (files, providers, limits, hooks), like
    // `run_method_with` for a bare body. Statics it touches live in the run's
    // own store, so a body that reads or writes one still runs.
    .named_function(
        "eval_with",
        &["body", "args", "options"],
        |body: super::DotnetMethodBody,
         args: Vec<VmValue>,
         options: Options|
         -> Result<VmValue, String> {
            let spec = lock(&options.0).clone();
            run_with(RunTarget::Body(&body), args, &spec)
        },
    )
    // The `Report` of a bare body's run, like `run_method_report`.
    .named_function(
        "eval_report",
        &["body", "args", "options"],
        |body: super::DotnetMethodBody,
         args: Vec<VmValue>,
         options: Options|
         -> Result<Report, String> {
            let spec = lock(&options.0).clone();
            run_report_with(RunTarget::Body(&body), args, &spec)
        },
    )
    .named_function(
        "is_interpretable",
        &["body"],
        |body: super::DotnetMethodBody| -> bool { hao_vm::is_interpretable(&body.0) },
    )
    .named_function(
        "is_interpretable_with_statics",
        &["body"],
        |body: super::DotnetMethodBody| -> bool { hao_vm::is_interpretable_with_statics(&body.0) },
    )
    // An object argument of the given type with its fields set. The real object
    // is materialized (via `ObjectBuilder`) inside the call that consumes it.
    .named_function(
        "object",
        &["ty", "fields"],
        |ty: super::DotnetTypeDef, fields: Vec<(String, VmValue)>| -> VmValue {
            VmValue::Object(ObjSpec { ty, fields })
        },
    )
    // The bytes of a `byte[]` (or int[]) `Value::Array`, if every element is a
    // known integer that fits a byte; the inverse of `vm::bytes`.
    .named_function(
        "as_bytes",
        &["value"],
        |value: VmValue| -> Option<Vec<u8>> {
            match &value {
                VmValue::Array(items) => bytes_of(items),
                _ => None,
            }
        },
    );

    // The opaque `Object` payload must be a registered native type to round-trip
    // as a `Value` (like `AssemblyLoadResult::Loaded(Module)`); scripts never name
    // it — they build an object with `vm::object`.
    vm.ty_named::<ObjSpec>("ObjectSpec");
    // `Value` is a reflected enum: scripts construct `vm::Value::I32(5)` /
    // `::Str("x")` / `::Array([..])` and `match` on results directly (no
    // per-kind constructor or accessor functions).
    vm.reflect_type::<VmValue>("Value");

    // The missing-capability policy is a reflected enum (`vm::OnMissing::Error` /
    // `::Bail`), matched on and passed to `Options.on_missing` — no policy string.
    vm.ty::<OnMissing>();

    // `run_method_report` returns a reflected `Report`: the run diagnostics
    // (`unmodeled_calls`, `stopped`, `steps`, `limit_hit`, `missing`), read by
    // field. `Limit` is the reflected enum its `limit_hit` carries.
    vm.ty::<Limit>();
    // Its `unmodeled_calls` entries and `warnings`, so scripts can `match` them
    // (`vm::UnmodeledCall::WellKnown(m)`, `vm::VmWarning::IntrinsicStackDepth { .. }`).
    vm.ty::<hao_vm::UnmodeledCall>();
    vm.ty::<hao_vm::VmWarning>();
    // What `Report.stop`, `Report.impurity`, `Report.exception` and
    // `Report.statics` hold, and the `Options.purity` argument.
    vm.ty::<hao_vm::StopSite>();
    vm.ty::<hao_vm::Impurity>();
    vm.ty::<hao_vm::Purity>();
    vm.ty::<ThrownException>();
    vm.ty::<Initialization>();
    vm.ty::<TypeUsed>();
    vm.ty::<StaticsUsed>();
    vm.reflect_type::<Report>("Report");

    step::register(&mut vm);
    pinvoke::register(&mut vm);
    machine::register(&mut vm);
    intrinsics::register(&mut vm);

    vm.ty_named::<Options>("Options")
        // A file the method may read, by the path it asks for.
        .named_method(
            "file",
            &["path", "data"],
            |o: &Options, path: XurStr, data: Vec<u8>| -> Options {
                lock(&o.0).files.insert(path.to_string(), data);
                o.clone()
            },
        )
        // Reads any other file it asks for: `fn(path) -> bytes?` (none: unreadable).
        .named_method(
            "reader",
            &["read"],
            |o: &Options, read: Reader| -> Options {
                lock(&o.0).reader = Some(read);
                o.clone()
            },
        )
        // Resolves an embedded resource (`Assembly.GetManifestResourceStream`) by
        // name: `fn(name) -> bytes?` (none: it folds to unknown). Lets a decrypter
        // that reads a key/blob from a manifest resource fold to a concrete value.
        .named_method(
            "resources",
            &["read"],
            |o: &Options, read: Reader| -> Options {
                lock(&o.0).resources = Some(read);
                o.clone()
            },
        )
        // The value `Environment.ProcessorCount` folds to (none: unknown) — so a
        // predicate keyed on it collapses to a constant.
        .named_method(
            "processor_count",
            &["n"],
            |o: &Options, n: i32| -> Options {
                lock(&o.0).processor_count = Some(n);
                o.clone()
            },
        )
        // Runs static constructors on a type's first use, as .NET does.
        .named_method("cctor", &["run"], |o: &Options, run: bool| -> Options {
            lock(&o.0).cctor = run;
            o.clone()
        })
        // Calls `f` with the frame before every instruction the run executes
        // (into calls too): it can read and change the frame, jump, or stop.
        .named_method(
            "on_step",
            &["f"],
            |o: &Options, f: step::StepFn| -> Options {
                lock(&o.0).on_step = Some(f);
                o.clone()
            },
        )
        // The instruction budget: total instructions (across nested calls)
        // before a run bails — the bound on a non-terminating loop.
        .named_method(
            "budget",
            &["steps"],
            |o: &Options, steps: usize| -> Options {
                lock(&o.0).budget = Some(steps);
                o.clone()
            },
        )
        // Max nested in-module call depth before the run bails (runaway recursion).
        .named_method(
            "call_depth",
            &["depth"],
            |o: &Options, depth: usize| -> Options {
                lock(&o.0).call_depth = Some(depth);
                o.clone()
            },
        )
        // Largest `newarr` length still modeled as a real array; a larger known
        // length bails rather than allocating (a memory-exhaustion vector).
        .named_method("array_len", &["len"], |o: &Options, len: i32| -> Options {
            lock(&o.0).array_len = Some(len);
            o.clone()
        })
        // Policy for a disabled opcode (needs a `machine`): `vm::OnMissing::Error`
        // (loud, the default) or `vm::OnMissing::Bail` (quiet "couldn't fold").
        .named_method(
            "on_missing",
            &["policy"],
            |o: &Options, policy: OnMissing| -> Options {
                lock(&o.0).on_missing = Some(policy);
                o.clone()
            },
        )
        // Intercept P/Invoke (native) calls: `f(call) -> Outcome` where `call`
        // gives the library, entry point and folded args, and the result is
        // `vm::extern_value(v)`, `vm::extern_unknown()` or `vm::extern_bail()`.
        .named_method(
            "pinvoke",
            &["f"],
            |o: &Options, f: pinvoke::PinvokeFn| -> Options {
                lock(&o.0).pinvoke = Some(f);
                o.clone()
            },
        )
        // Answer the BCL members the run reaches with script hooks
        // (`vm::intrinsics().on_call(f)` / `on_construct` / `on_static_field`);
        // a member a hook passes on (`call.default()`) or has no hook for is
        // answered by the built-in handler, with the options above.
        .named_method(
            "intrinsics",
            &["handler"],
            |o: &Options, h: intrinsics::Handler| -> Options {
                lock(&o.0).intrinsics = Some(h.spec());
                o.clone()
            },
        )
        // How much of the outside world the run may touch:
        // `Purity::Permissive` (the default) skips unmodeled calls and
        // accepts effects, `Strict` stops on them, and `ArgumentsOnly` also
        // stops on state that outlives the run (a static written, a static
        // read that may change). What stopped it is `Report.impurity`.
        .named_method(
            "purity",
            &["purity"],
            |o: &Options, purity: hao_vm::Purity| -> Options {
                lock(&o.0).purity = Some(purity);
                o.clone()
            },
        )
        // Whether the report lists the static fields the run read and the
        // types it used (`Report.statics`).
        .named_method(
            "record_statics",
            &["record"],
            |o: &Options, record: bool| -> Options {
                lock(&o.0).record_statics = record;
                o.clone()
            },
        )
        // The bytes of host memory the run's allocations may take in all
        // (256 MiB by default); past it the run stops with
        // `Limit::HeapBytes`.
        .named_method(
            "heap_bytes",
            &["bytes"],
            |o: &Options, bytes: usize| -> Options {
                lock(&o.0).heap_bytes = Some(bytes);
                o.clone()
            },
        )
        // Run with a configured opcode set (`vm::machine()` / `vm::sandbox()`
        // with `override_op` / `disable`).
        .named_method(
            "machine",
            &["machine"],
            |o: &Options, m: machine::Machine| -> Options {
                lock(&o.0).machine = Some(m.spec());
                o.clone()
            },
        );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_round_trip_through_the_projection() {
        let text = project(Value::Str(VmString::from("héllo")));
        assert!(matches!(&text, VmValue::Str(s) if s == "héllo"));
        assert!(matches!(value_of(&text), Value::Str(s) if s == "héllo"));

        // A lone high surrogate can't be a Rust string: it's kept as units.
        let lone = project(Value::Str(VmString::from_units(vec![0x61, 0xD83D])));
        assert!(matches!(&lone, VmValue::Utf16(u) if u == &[0x61, 0xD83D]));
        assert!(matches!(value_of(&lone), Value::Str(s) if s.units() == [0x61, 0xD83D]));
    }
}
