//! `std::re::dotnet::vm`: statically evaluate .NET IL with
//! [hao-vm](https://docs.rs/hao-vm) — a sandboxed interpreter with no runtime,
//! for cracking obfuscator string/constant decoders.
//!
//! ```text
//! let m = std::re::dotnet::open("Protected.dll")?;
//! let decode = m.find_method("Decoder", "Get")?;
//! let v = vm::run_method(decode, [vm::i32(1337)]);   // Option<Value>
//! match v { Some(v) => io::println("{}", v.as_str()), None => {} }
//! ```
//!
//! `hao_vm::Value` is interpreter-local (`Rc`-based, single-threaded), so the
//! binding never holds one across the VM boundary: a result is projected into an
//! owned, thread-safe [`VmValue`], and arguments are `VmValue`s (build them with
//! `vm::i32`/`vm::str`/… ) lifted back into a `hao_vm::Value` inside the call.
//! An array (a `byte[]`, say) is passed with `vm::bytes`/`vm::array` and comes
//! back with its elements (`as_bytes`, `items`). An object argument is built the
//! same way: `vm::object(ty).field(name, value)` records a thread-safe spec, and
//! the real `hao_vm` object is materialized (via `ObjectBuilder`) inside the call
//! that consumes it.
//!
//! `vm::run_method_with` takes [`Options`]: files the method may read (given, or
//! read by a script callback; nothing else is readable), running the type's
//! static constructor first, and the step budget.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

mod machine;
mod pinvoke;
mod step;

use facet::Facet;
use hao_vm::{FileIo, Host, ObjectBuilder, StaticStore, Value, VmOptions};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Registry, XurFn, XurStr};

/// How many array elements a result keeps (the rest are left out).
const MAX_ITEMS: usize = 1 << 16;

/// A thread-safe object spec: a type and its set fields. `hao_vm::Value::Object`
/// is `Rc`-based, so the binding never holds one across the VM boundary — it
/// carries this spec and builds the real object inside the interpreter call.
#[derive(Clone)]
struct ObjSpec {
    ty: super::DotnetTypeDef,
    fields: Vec<(String, VmVal)>,
}

/// An owned, thread-safe projection of a `hao_vm::Value`. Known scalars and
/// strings carry their value; an `Object` carries a spec to build; everything
/// else (arrays, streams) is kept only as its [`kind`](VmValue).
#[derive(Clone)]
enum VmVal {
    Unknown,
    Null,
    I32(i32),
    I64(i64),
    F64(f64),
    Str(String),
    Object(ObjSpec),
    /// An array's elements (a result's first [`MAX_ITEMS`]).
    Array(Vec<VmVal>),
    /// A value the binding doesn't marshal (array/stream/…), by kind.
    Other(&'static str),
}

/// A statically-evaluated IL value: a known scalar/string, `null`/`unknown`, or
/// a non-scalar reported by [`kind`](VmValue).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct VmValue(VmVal);

impl std::fmt::Display for VmValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            VmVal::Unknown => f.write_str("<unknown>"),
            VmVal::Null => f.write_str("null"),
            VmVal::I32(v) => write!(f, "{v}"),
            VmVal::I64(v) => write!(f, "{v}"),
            VmVal::F64(v) => write!(f, "{v}"),
            VmVal::Str(s) => write!(f, "{s:?}"),
            VmVal::Object(_) => f.write_str("<object>"),
            VmVal::Array(items) => match bytes_of(items) {
                Some(bytes) => {
                    f.write_str("[")?;
                    for (i, b) in bytes.iter().enumerate() {
                        write!(f, "{}{b:02x}", if i > 0 { " " } else { "" })?;
                    }
                    f.write_str("]")
                }
                None => {
                    f.write_str("[")?;
                    for (i, item) in items.iter().enumerate() {
                        if i > 0 {
                            f.write_str(", ")?;
                        }
                        write!(f, "{}", VmValue(item.clone()))?;
                    }
                    f.write_str("]")
                }
            },
            VmVal::Other(k) => write!(f, "<{k}>"),
        }
    }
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
        Value::Native(_) => "native",
        Value::Object(_) => "object",
        Value::FieldRef(_, _) => "field_ref",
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
fn bytes_of(items: &[VmVal]) -> Option<Vec<u8>> {
    items
        .iter()
        .map(|v| match v {
            VmVal::I32(n) => u8::try_from(*n)
                .ok()
                .or_else(|| i8::try_from(*n).ok().map(|b| b as u8)),
            VmVal::I64(n) => u8::try_from(*n).ok(),
            _ => None,
        })
        .collect()
}

fn project(v: Value) -> VmValue {
    VmValue(project_val(v))
}

fn project_val(v: Value) -> VmVal {
    match v {
        Value::Unknown => VmVal::Unknown,
        Value::Null => VmVal::Null,
        Value::I32(n) => VmVal::I32(n),
        Value::I64(n) => VmVal::I64(n),
        Value::F64(x, _) => VmVal::F64(x),
        Value::Str(s) => VmVal::Str(s),
        Value::Array(items) => VmVal::Array(
            items
                .borrow()
                .iter()
                .take(MAX_ITEMS)
                .cloned()
                .map(project_val)
                .collect(),
        ),
        ref other => VmVal::Other(kind_of(other)),
    }
}

fn value_of(vv: &VmVal) -> Value {
    match vv {
        VmVal::Unknown | VmVal::Other(_) => Value::Unknown,
        VmVal::Null => Value::Null,
        VmVal::I32(n) => Value::I32(*n),
        VmVal::I64(n) => Value::I64(*n),
        VmVal::F64(x) => Value::F64(*x, hao_vm::value::FloatWidth::R8),
        VmVal::Str(s) => Value::Str(s.clone()),
        VmVal::Object(spec) => build_object(spec).unwrap_or(Value::Unknown),
        VmVal::Array(items) => {
            Value::Array(Rc::new(RefCell::new(items.iter().map(value_of).collect())))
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
    cctor: bool,
    budget: Option<usize>,
    /// Called before each instruction (see [`step`]).
    on_step: Option<step::StepFn>,
    /// Called for each P/Invoke call the run reaches (see [`pinvoke`]).
    pinvoke: Option<pinvoke::PinvokeFn>,
    /// Per-opcode overrides/disables for the run (see [`machine`]).
    machine: Option<machine::MachineSpec>,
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

/// Runs `method` with `args` and `spec` (static constructors run on first use
/// if asked), explained on failure.
fn run_with(
    method: &super::DotnetMethodEntry,
    args: Vec<VmValue>,
    spec: &RunSpec,
) -> Result<VmValue, String> {
    let io = Files {
        spec,
        error: RefCell::new(None),
    };
    let mut options = VmOptions {
        host: Host {
            io: Some(&io),
            ..Host::default()
        },
        ..VmOptions::default()
    };
    if let Some(budget) = spec.budget {
        options.limits.steps = budget;
    }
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
    let result =
        hao_vm::run_method_explained_with(&method.0, &args_to_values(args), &mut statics, options);
    if let Some(e) = machine_error.borrow_mut().take() {
        return Err(format!("override_op: {e}"));
    }
    if let Some(e) = stepper.and_then(|s| s.error.into_inner()) {
        return Err(format!("on_step: {e}"));
    }
    if let Some(e) = pinvoke.and_then(|p| p.error.into_inner()) {
        return Err(format!("pinvoke: {e}"));
    }
    if let Some(e) = io.error.into_inner() {
        return Err(format!("reading a file: {e}"));
    }
    result.map(project).map_err(|e| e.to_string())
}

fn args_to_values(args: Vec<VmValue>) -> Vec<Value> {
    args.iter().map(|v| value_of(&v.0)).collect()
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
            let spec = options.0.lock().unwrap().clone();
            run_with(&method, args, &spec)
        },
    )
    .function("options", || {
        Options(Arc::new(Mutex::new(RunSpec::default())))
    })
    .named_function("bytes", &["data"], |data: Vec<u8>| -> VmValue {
        VmValue(VmVal::Array(
            data.into_iter().map(|b| VmVal::I32(b as i32)).collect(),
        ))
    })
    .named_function("array", &["items"], |items: Vec<VmValue>| -> VmValue {
        VmValue(VmVal::Array(items.into_iter().map(|v| v.0).collect()))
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
            hao_vm::eval_with_budget(&body.0, &args_to_values(args), budget).map(project)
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
    .named_function("i32", &["n"], |n: i64| -> VmValue {
        VmValue(VmVal::I32(n as i32))
    })
    .named_function("i64", &["n"], |n: i64| -> VmValue {
        VmValue(VmVal::I64(n))
    })
    .named_function("f64", &["x"], |x: f64| -> VmValue {
        VmValue(VmVal::F64(x))
    })
    .named_function("str", &["s"], |s: XurStr| -> VmValue {
        VmValue(VmVal::Str(s.to_string()))
    })
    .named_function("null", &[], || -> VmValue { VmValue(VmVal::Null) })
    .named_function("unknown", &[], || -> VmValue { VmValue(VmVal::Unknown) })
    .named_function("object", &["ty"], |ty: super::DotnetTypeDef| -> VmValue {
        VmValue(VmVal::Object(ObjSpec {
            ty,
            fields: Vec::new(),
        }))
    });

    vm.ty_named::<VmValue>("Value")
        .method("as_i32", |v: &VmValue| -> Option<i32> {
            match v.0 {
                VmVal::I32(n) => Some(n),
                VmVal::I64(n) => i32::try_from(n).ok(),
                _ => None,
            }
        })
        .method("as_i64", |v: &VmValue| -> Option<i64> {
            match v.0 {
                VmVal::I32(n) => Some(n as i64),
                VmVal::I64(n) => Some(n),
                _ => None,
            }
        })
        .method("as_str", |v: &VmValue| -> Option<String> {
            match &v.0 {
                VmVal::Str(s) => Some(s.clone()),
                _ => None,
            }
        })
        .method("as_bool", |v: &VmValue| -> Option<bool> {
            match v.0 {
                VmVal::I32(n) => Some(n != 0),
                VmVal::I64(n) => Some(n != 0),
                _ => None,
            }
        })
        .method("is_known", |v: &VmValue| -> bool {
            !matches!(v.0, VmVal::Unknown)
        })
        .method("is_null", |v: &VmValue| -> bool {
            matches!(v.0, VmVal::Null)
        })
        .method("kind", |v: &VmValue| -> String {
            match &v.0 {
                VmVal::Unknown => "unknown",
                VmVal::Null => "null",
                VmVal::I32(_) => "i32",
                VmVal::I64(_) => "i64",
                VmVal::F64(_) => "f64",
                VmVal::Str(_) => "str",
                VmVal::Object(_) => "object",
                VmVal::Array(_) => "array",
                VmVal::Other(k) => k,
            }
            .to_owned()
        })
        .method("as_bytes", |v: &VmValue| -> Option<Vec<u8>> {
            match &v.0 {
                VmVal::Array(items) => bytes_of(items),
                _ => None,
            }
        })
        .method("items", |v: &VmValue| -> Option<Vec<VmValue>> {
            match &v.0 {
                VmVal::Array(items) => Some(items.iter().cloned().map(VmValue).collect()),
                _ => None,
            }
        })
        // Set a field on an object value (from `vm::object(ty)`), returning the
        // updated object. Built into a real object inside `run_method`/`eval`.
        .named_method(
            "field",
            &["name", "value"],
            |v: &VmValue, name: XurStr, value: VmValue| -> VmValue {
                match &v.0 {
                    VmVal::Object(spec) => {
                        let mut spec = spec.clone();
                        spec.fields.push((name.to_string(), value.0));
                        VmValue(VmVal::Object(spec))
                    }
                    _ => v.clone(),
                }
            },
        );

    step::register(&mut vm);
    pinvoke::register(&mut vm);
    machine::register(&mut vm);

    vm.ty_named::<Options>("Options")
        // A file the method may read, by the path it asks for.
        .named_method(
            "file",
            &["path", "data"],
            |o: &Options, path: XurStr, data: Vec<u8>| -> Options {
                o.0.lock().unwrap().files.insert(path.to_string(), data);
                o.clone()
            },
        )
        // Reads any other file it asks for: `fn(path) -> bytes?` (none: unreadable).
        .named_method(
            "reader",
            &["read"],
            |o: &Options, read: Reader| -> Options {
                o.0.lock().unwrap().reader = Some(read);
                o.clone()
            },
        )
        // Runs static constructors on a type's first use, as .NET does.
        .named_method("cctor", &["run"], |o: &Options, run: bool| -> Options {
            o.0.lock().unwrap().cctor = run;
            o.clone()
        })
        // Calls `f` with the frame before every instruction the run executes
        // (into calls too): it can read and change the frame, jump, or stop.
        .named_method(
            "on_step",
            &["f"],
            |o: &Options, f: step::StepFn| -> Options {
                o.0.lock().unwrap().on_step = Some(f);
                o.clone()
            },
        )
        // The instruction budget.
        .named_method(
            "budget",
            &["steps"],
            |o: &Options, steps: usize| -> Options {
                o.0.lock().unwrap().budget = Some(steps);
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
                o.0.lock().unwrap().pinvoke = Some(f);
                o.clone()
            },
        )
        // Run with a configured opcode set (`vm::machine()` / `vm::sandbox()`
        // with `override_op` / `disable`).
        .named_method(
            "machine",
            &["machine"],
            |o: &Options, m: machine::Machine| -> Options {
                o.0.lock().unwrap().machine = Some(m.spec());
                o.clone()
            },
        );
}
