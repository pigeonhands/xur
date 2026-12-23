//! A hook whose callback runs the original of a managed method, on either
//! runtime: an assembly of methods that count their runs and throw on
//! request, each with a managed caller that catches, and the cases that hook
//! them. The original runs exactly once whatever becomes of the call, and
//! what it threw reaches the caller as the same object.
//!
//! Each case runs in a process of its own (the test binary, run again for
//! the one test that hosts the runtime): a wrong turn here ends a process.

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Once};

use hao::{
    Module,
    dotnet::{
        entries::{
            Field, Method, TypeDef, TypeDefOrRef,
            well_known::{GcMethod, StringMethod, SystemType},
        },
        il::{Emitter, OpCode},
        md::streams::tables_stream::{FieldFlags, MethodImplFlags, TypeAttributes},
        module::{ModuleKind, TargetRuntime},
        signature::{FieldSig, MethodSig, TypeSig},
    },
};
use hao_runtime::Runtime;
use xur_resolve::Program;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

mod stacked;

pub const ASSEMBLY: &str = "OriginalOnce";
const TYPE: &str = "OriginalOnce.Ops";
/// Names, for the process a case runs in, the case.
const CASE_VARIABLE: &str = "XUR_ORIGINAL_ONCE_CASE";

/// The runtime under test, as a script names it.
pub struct Frontend {
    pub module: &'static str,
    pub object: &'static str,
    /// What gives a method pointer's compiled code.
    pub code: &'static str,
    pub target: TargetRuntime,
    /// The test of the binary that calls [`run_case_in_this_process`].
    pub test: &'static str,
    pub start: fn() -> Runtime,
}

#[derive(Clone, Copy, PartialEq)]
enum Parameter {
    Int32,
    Float32,
    Float64,
    /// The string `item-7`, counted by its length.
    Object,
    Decimal,
    /// Three floats, counted by their sum.
    Vector,
}

#[derive(Clone, Copy, PartialEq)]
enum Returns {
    Nothing,
    Int32,
    Float32,
    Float64,
    /// A string as long as the sum.
    Object,
    Decimal,
}

struct Shape {
    name: &'static str,
    parameters: &'static [Parameter],
    returns: Returns,
}

use Parameter::{Decimal, Float32, Float64, Int32, Object, Vector};

const SHAPES: &[Shape] = &[
    shape("Short", &[Object, Int32], Returns::Int32),
    shape("NoArguments", &[], Returns::Int32),
    shape("OnlyFloats", &[Float64, Float32], Returns::Float64),
    shape("Single", &[Float32, Int32], Returns::Float32),
    shape(
        "Objects",
        &[Int32, Object, Float64, Object],
        Returns::Object,
    ),
    shape("Nothing", &[Int32, Float64], Returns::Nothing),
    shape("Seven", &[Int32; 7], Returns::Int32),
    shape(
        "Twelve",
        &[
            Float32, Int32, Object, Int32, Float64, Int32, Int32, Int32, Int32, Float32, Object,
            Float64,
        ],
        Returns::Float64,
    ),
    shape(
        "Sixteen",
        &[
            Int32, Float64, Float64, Float64, Float64, Float64, Float64, Float64, Float64, Float64,
            Float32, Int32, Object, Int32, Int32, Int32,
        ],
        Returns::Int32,
    ),
    shape("Seventeen", &[Int32; 17], Returns::Int32),
    shape("Price", &[Object, Decimal, Int32], Returns::Int32),
    shape(
        "PriceOnStack",
        &[Int32, Int32, Int32, Int32, Int32, Int32, Decimal, Int32],
        Returns::Int32,
    ),
    shape(
        "PriceSplit",
        &[Int32, Int32, Int32, Int32, Int32, Decimal, Int32],
        Returns::Int32,
    ),
    shape("PriceReturned", &[Int32], Returns::Decimal),
    shape("Position", &[Object, Vector, Int32], Returns::Int32),
];

const fn shape(name: &'static str, parameters: &'static [Parameter], returns: Returns) -> Shape {
    Shape {
        name,
        parameters,
        returns,
    }
}

impl Parameter {
    /// The value its caller passes at `index`, as a number.
    fn value(self, index: usize) -> f64 {
        let index = index as f64;
        match self {
            Int32 => index + 1.0,
            Float32 => index + 0.5,
            Float64 => index * 1.25,
            Object => 6.0,
            Decimal => index + 2.0,
            Vector => 3.0 * index + 3.0,
        }
    }
}

impl Shape {
    fn named(name: &str) -> &'static Shape {
        SHAPES.iter().find(|shape| shape.name == name).unwrap()
    }

    /// What the method returns to its caller: each argument times its
    /// position from 1, added up.
    fn sum(&self) -> f64 {
        let values = self.parameters.iter().enumerate();
        let sum: f64 = values
            .map(|(index, parameter)| parameter.value(index) * (index as f64 + 1.0))
            .sum();
        match self.returns {
            Returns::Nothing | Returns::Float32 | Returns::Float64 => sum,
            Returns::Int32 | Returns::Object | Returns::Decimal => sum.trunc(),
        }
    }
}

/// ```csharp
/// public struct OriginalOnce.Vector { public float X, Y, Z; }
/// public static class OriginalOnce.Ops {
///     static int runs; static bool fail; static double lastVoid;
///     static object last, weak, caught;
///     static void Fail() {
///         var thrown = new Exception("boom");
///         last = thrown; weak = new WeakReference(thrown); throw thrown;
///     }
///     // One of these for each shape, and a caller of it:
///     [NoInlining] public static R Name(P0 p0, P1 p1, …) {
///         runs++; if (fail) Fail(); return (R)(p0 * 1 + p1 * 2 + …);
///     }
///     [NoInlining] public static double CallName() {
///         try { return (double)Name(1, 1.25, "item-7", …); }
///         catch (Exception e) { caught = e; return -1; }
///     }
///     public static void SetFail(int value) { fail = value; }
///     public static int Runs() => runs;
///     public static int CaughtIsLast() => caught != null && caught == last ? 1 : 0;
///     public static int HasCaught() => caught != null ? 1 : 0;
///     public static void Forget() { last = null; caught = null; }
///     public static int WeakIsAlive() => ((WeakReference)weak).IsAlive ? 1 : 0;
///     public static void Collect(int count) { while (count-- > 0) GC.Collect(); }
///     // A chain of calls deeper than the frames the exception left behind.
///     public static int Deep(int n) => n == 0 ? 0 : Deep(n - 1) + 1;
/// }
/// ```
fn assembly(target: TargetRuntime) -> Vec<u8> {
    let mut module = Module::new(ASSEMBLY, ModuleKind::Dll, target);
    let concat = module
        .import_well_known_method(StringMethod::Concat2)
        .unwrap();
    let length = module
        .import_well_known_method(StringMethod::GetLength)
        .unwrap();
    let collect = module.import_well_known_method(GcMethod::Collect).unwrap();
    let string = module.corlib_type(SystemType::String).unwrap();
    let new_string = module
        .import_corlib_method(
            SystemType::String,
            ".ctor",
            MethodSig::new_instance(TypeSig::VOID, vec![TypeSig::CHAR, TypeSig::INT32]),
        )
        .unwrap();
    let exception = module.corlib_type(SystemType::Exception).unwrap();
    let new_exception = module
        .import_corlib_method(
            SystemType::Exception,
            ".ctor",
            MethodSig::new_instance(TypeSig::VOID, vec![TypeSig::STRING]),
        )
        .unwrap();
    let weak_reference = module.corlib_type("System.WeakReference").unwrap();
    let new_weak_reference = module
        .import_corlib_method(
            "System.WeakReference",
            ".ctor",
            MethodSig::new_instance(TypeSig::VOID, vec![TypeSig::OBJECT]),
        )
        .unwrap();
    let is_alive = module
        .import_corlib_method(
            "System.WeakReference",
            "get_IsAlive",
            MethodSig::new_instance(TypeSig::BOOL, vec![]),
        )
        .unwrap();
    let decimal = TypeSig::ValueType(module.corlib_type("System.Decimal").unwrap());
    let new_decimal = module
        .import_corlib_method(
            "System.Decimal",
            ".ctor",
            MethodSig::new_instance(TypeSig::VOID, vec![TypeSig::INT32]),
        )
        .unwrap();
    let decimal_to_double = module
        .import_corlib_method(
            "System.Decimal",
            "ToDouble",
            MethodSig::new_static(TypeSig::FLOAT64, vec![decimal.clone()]),
        )
        .unwrap();
    let value_type = module.corlib_type(SystemType::ValueType).unwrap();
    let vector = module.add_type(TypeDef::new(
        TypeAttributes::Public | TypeAttributes::Sealed | TypeAttributes::SequentialLayout,
        ASSEMBLY,
        "Vector",
        Some(value_type),
    ));
    let sides = ["X", "Y", "Z"].map(|name| {
        vector.add_field(Field::new(
            FieldFlags::Public,
            name,
            FieldSig::new(TypeSig::FLOAT32),
        ))
    });
    let vector = TypeSig::ValueType(TypeDefOrRef::TypeDef(vector.clone()));

    let ty = module.add_static_class(ASSEMBLY, "Ops").unwrap();
    let field = |name: &str, signature: TypeSig| {
        ty.add_field(Field::public_static(name, FieldSig::new(signature)))
    };
    let runs = field("runs", TypeSig::INT32);
    let fail_next = field("fail", TypeSig::INT32);
    let last_void = field("lastVoid", TypeSig::FLOAT64);
    let last = field("last", TypeSig::OBJECT);
    let weak = field("weak", TypeSig::OBJECT);
    let caught = field("caught", TypeSig::OBJECT);
    let add = |name: &str, returns: TypeSig, params: Vec<TypeSig>, body: &dyn Fn(&mut Emitter)| {
        let method = ty.add_method(
            Method::public_static(name, MethodSig::new_static(returns, params))
                .with_body(Emitter::build(|e| body(e))),
        );
        method.get_mut().impl_flags |= MethodImplFlags::NoInlining;
        method
    };
    let fail = add("Fail", TypeSig::VOID, vec![], &|e| {
        let thrown = e.declare_local(TypeSig::OBJECT);
        e.ldstr("boom").newobj(new_exception.clone()).stloc(thrown);
        e.ldloc(thrown).stsfld(last.clone());
        e.ldloc(thrown)
            .newobj(new_weak_reference.clone())
            .stsfld(weak.clone());
        e.ldloc(thrown).op(OpCode::Throw);
    });
    add("SetFail", TypeSig::VOID, vec![TypeSig::INT32], &|e| {
        e.ldarg(0).stsfld(fail_next.clone()).ret();
    });
    add("Runs", TypeSig::INT32, vec![], &|e| {
        e.ldsfld(runs.clone()).ret();
    });
    add("CaughtIsLast", TypeSig::INT32, vec![], &|e| {
        e.ldsfld(caught.clone()).if_else(
            |e| {
                e.ldsfld(caught.clone())
                    .ldsfld(last.clone())
                    .op(OpCode::Ceq);
            },
            |e| {
                e.ldc_i4(0);
            },
        );
        e.ret();
    });
    add("HasCaught", TypeSig::INT32, vec![], &|e| {
        e.ldsfld(caught.clone()).ldnull().op(OpCode::Cgt_Un).ret();
    });
    add("Forget", TypeSig::VOID, vec![], &|e| {
        e.ldnull().stsfld(last.clone());
        e.ldnull().stsfld(caught.clone()).ret();
    });
    add("WeakIsAlive", TypeSig::INT32, vec![], &|e| {
        e.ldsfld(weak.clone())
            .castclass(weak_reference.clone())
            .callvirt(is_alive.clone())
            .ret();
    });
    add("Collect", TypeSig::VOID, vec![TypeSig::INT32], &|e| {
        let (top, end) = (e.label(), e.label());
        e.mark(top);
        e.ldarg(0).ldc_i4(0).branch(OpCode::Ble, end);
        e.call(collect.clone());
        e.ldarg(0).ldc_i4(1).op(OpCode::Sub).starg(0);
        e.branch(OpCode::Br, top);
        e.mark(end);
        e.ret();
    });

    for shape in SHAPES {
        let params: Vec<TypeSig> = shape
            .parameters
            .iter()
            .map(|parameter| match parameter {
                Int32 => TypeSig::INT32,
                Float32 => TypeSig::FLOAT32,
                Float64 => TypeSig::FLOAT64,
                Object => TypeSig::OBJECT,
                Decimal => decimal.clone(),
                Vector => vector.clone(),
            })
            .collect();
        let returns = match shape.returns {
            Returns::Nothing => TypeSig::VOID,
            Returns::Int32 => TypeSig::INT32,
            Returns::Float32 => TypeSig::FLOAT32,
            Returns::Float64 => TypeSig::FLOAT64,
            Returns::Object => TypeSig::OBJECT,
            Returns::Decimal => decimal.clone(),
        };
        let method = add(shape.name, returns, params, &|e| {
            let sum = e.declare_local(TypeSig::FLOAT64);
            e.ldsfld(runs.clone())
                .ldc_i4(1)
                .op(OpCode::Add)
                .stsfld(runs.clone());
            e.ldsfld(fail_next.clone()).if_then(|e| {
                e.call(fail.clone());
            });
            e.ldc_r8(0.0);
            for (index, parameter) in shape.parameters.iter().enumerate() {
                let argument = index as u16;
                match parameter {
                    Int32 | Float32 | Float64 => {
                        e.ldarg(argument).op(OpCode::Conv_R8);
                    }
                    Object => {
                        e.ldarg(argument)
                            .castclass(string.clone())
                            .callvirt(length.clone())
                            .op(OpCode::Conv_R8);
                    }
                    Decimal => {
                        e.ldarg(argument).call(decimal_to_double.clone());
                    }
                    Vector => {
                        for (nth, side) in sides.iter().enumerate() {
                            e.ldarga(argument).ldfld(side.clone()).op(OpCode::Conv_R8);
                            if nth > 0 {
                                e.op(OpCode::Add);
                            }
                        }
                    }
                }
                e.ldc_r8(index as f64 + 1.0).op(OpCode::Mul).op(OpCode::Add);
            }
            e.stloc(sum);
            match shape.returns {
                Returns::Nothing => {
                    e.ldloc(sum).stsfld(last_void.clone());
                }
                Returns::Int32 => {
                    e.ldloc(sum).op(OpCode::Conv_I4);
                }
                Returns::Float32 => {
                    e.ldloc(sum).op(OpCode::Conv_R4);
                }
                Returns::Float64 => {
                    e.ldloc(sum);
                }
                Returns::Object => {
                    e.ldc_i4('x' as i32)
                        .ldloc(sum)
                        .op(OpCode::Conv_I4)
                        .newobj(new_string.clone());
                }
                Returns::Decimal => {
                    e.ldloc(sum).op(OpCode::Conv_I4).newobj(new_decimal.clone());
                }
            }
            e.ret();
        });
        add(
            &format!("Call{}", shape.name),
            TypeSig::FLOAT64,
            vec![],
            &|e| {
                let result = e.declare_local(TypeSig::FLOAT64);
                let seen = e.declare_local(TypeSig::Class(exception.clone()));
                let made = e.declare_local(vector.clone());
                e.try_catch(
                    exception.clone(),
                    |e| {
                        if let Some(index) = shape.parameters.iter().position(|p| *p == Vector) {
                            for (nth, side) in sides.iter().enumerate() {
                                e.ldloca(made)
                                    .ldc_r4((index + nth) as f32)
                                    .stfld(side.clone());
                            }
                        }
                        for (index, parameter) in shape.parameters.iter().enumerate() {
                            let value = parameter.value(index);
                            match parameter {
                                Int32 => {
                                    e.ldc_i4(value as i32);
                                }
                                Float32 => {
                                    e.ldc_r4(value as f32);
                                }
                                Float64 => {
                                    e.ldc_r8(value);
                                }
                                Object => {
                                    e.ldstr("item").ldstr("-7").call(concat.clone());
                                }
                                Decimal => {
                                    e.ldc_i4(value as i32).newobj(new_decimal.clone());
                                }
                                Vector => {
                                    e.ldloc(made);
                                }
                            }
                        }
                        e.call(method.clone());
                        match shape.returns {
                            Returns::Nothing => {
                                e.ldsfld(last_void.clone());
                            }
                            Returns::Int32 | Returns::Float32 | Returns::Float64 => {
                                e.op(OpCode::Conv_R8);
                            }
                            Returns::Object => {
                                e.castclass(string.clone())
                                    .callvirt(length.clone())
                                    .op(OpCode::Conv_R8);
                            }
                            Returns::Decimal => {
                                e.call(decimal_to_double.clone());
                            }
                        }
                        e.stloc(result);
                    },
                    |e| {
                        e.stloc(seen);
                        e.ldloc(seen).stsfld(caught.clone());
                        e.ldc_r8(-1.0).stloc(result);
                    },
                );
                e.ldloc(result).ret();
            },
        );
    }
    module.write().unwrap()
}

/// What one hooked call of a method that throws comes to.
#[derive(Clone, Copy, PartialEq)]
enum Ends {
    /// The caller catches the object the original threw.
    Rethrown,
    /// The caller gets this number, and catches nothing.
    Returns(f64),
}

/// A hook on `shape`'s method whose callback has this `body`.
struct Case {
    name: &'static str,
    shape: &'static str,
    /// The signature to declare, `OBJECT` standing for the runtime's object
    /// type; empty to hook with the one in the method's metadata.
    signature: &'static str,
    body: &'static str,
    /// What the caller gets when the original returns; `None` for what it
    /// gets with no hook.
    returning: Option<f64>,
    /// How a call ends when the original throws.
    throwing: Ends,
    /// How many times methods run in one call.
    runs: i32,
    /// The one runtime this is a case for, by its module; empty for both.
    only_on: &'static str,
}

/// The signature a method with a decimal is hooked with: its metadata has a
/// struct of 16 bytes there.
const fn signature_of(shape: &'static str) -> &'static str {
    match shape.as_bytes() {
        b"Price" => "fn(OBJECT, Decimal, i32) -> i32",
        b"PriceOnStack" => "fn(i32, i32, i32, i32, i32, i32, Decimal, i32) -> i32",
        b"PriceSplit" => "fn(i32, i32, i32, i32, i32, Decimal, i32) -> i32",
        b"PriceReturned" => "fn(i32) -> Decimal",
        _ => "",
    }
}

const fn once(name: &'static str, shape: &'static str, body: &'static str) -> Case {
    Case {
        name,
        shape,
        signature: signature_of(shape),
        body,
        returning: None,
        throwing: Ends::Rethrown,
        runs: 1,
        only_on: "",
    }
}

/// The original can't be called from the callback, which is told so before
/// anything runs, and answers -7 itself.
const fn refused(name: &'static str, shape: &'static str, only_on: &'static str) -> Case {
    Case {
        returning: Some(-7.0),
        throwing: Ends::Returns(-7.0),
        runs: 0,
        only_on,
        ..once(name, shape, REFUSED)
    }
}

/// Runs the original with the call's own arguments and returns its result.
const UNCHANGED: &str = "Some(call.original_unchanged())";
const REFUSED: &str = "match call.try_original_unchanged() { \
     Ok(value) => Some(value), Err(_) => Some(-7) }";

const REFUSED_DECIMAL: &str = "match call.try_original_unchanged() { \
     Ok(value) => Some(value), Err(_) => Some(decimal::from_int(-7)) }";

const CASES: &[Case] = &[
    once("short", "Short", UNCHANGED),
    once(
        "arguments_given",
        "Short",
        "Some(call.original(call.arg(0), call.arg(1)))",
    ),
    Case {
        signature: "fn(OBJECT, i32) -> i32",
        ..once("short_declared", "Short", UNCHANGED)
    },
    once("no_arguments", "NoArguments", UNCHANGED),
    once("only_floats", "OnlyFloats", UNCHANGED),
    once("single", "Single", UNCHANGED),
    once("objects", "Objects", UNCHANGED),
    Case {
        signature: "fn(i32, OBJECT, f64, OBJECT) -> OBJECT",
        ..once("objects_declared", "Objects", UNCHANGED)
    },
    once("nothing", "Nothing", UNCHANGED),
    // Arguments on the stack, and floats among them.
    once("seven", "Seven", UNCHANGED),
    once("twelve", "Twelve", UNCHANGED),
    Case {
        signature: "fn(f32, i32, OBJECT, i32, f64, i32, i32, i32, i32, f32, OBJECT, f64) -> f64",
        ..once("twelve_declared", "Twelve", UNCHANGED)
    },
    once("sixteen", "Sixteen", UNCHANGED),
    once("price", "Price", UNCHANGED),
    once("price_on_the_stack", "PriceOnStack", UNCHANGED),
    // A call the runtime can't make raises before anything runs, and the
    // callback that fails lets the method run after it, once.
    once("seventeen", "Seventeen", UNCHANGED),
    refused("seventeen_refused", "Seventeen", "coreclr"),
    once("price_split", "PriceSplit", UNCHANGED),
    refused("price_split_refused", "PriceSplit", "coreclr"),
    Case {
        only_on: "coreclr",
        ..once("price_returned", "PriceReturned", UNCHANGED)
    },
    Case {
        body: REFUSED_DECIMAL,
        ..refused("price_returned_refused", "PriceReturned", "coreclr")
    },
    // (Mono passes this struct in integer registers on System V, where no
    // native signature has it.)
    Case {
        only_on: "coreclr",
        ..once("position", "Position", UNCHANGED)
    },
    refused("position_refused", "Position", "coreclr"),
    // Mono's own invoke of the method takes them all.
    Case {
        throwing: Ends::Returns(-7.0),
        only_on: "mono",
        ..once("seventeen_invoked", "Seventeen", REFUSED)
    },
    Case {
        throwing: Ends::Returns(-7.0),
        only_on: "mono",
        ..once("price_split_invoked", "PriceSplit", REFUSED)
    },
    // The callback answers for the original, and its exception is gone.
    Case {
        throwing: Ends::Returns(-5.0),
        ..once(
            "handled",
            "Short",
            "match call.try_original_unchanged() { \
                 Ok(value) => Some(value), \
                 Err(FRONTEND::Error::Managed { type_name, message }) => \
                     if type_name == \"System.Exception\" && message == \"boom\" { Some(-5) } \
                     else { Some(-6) }, \
                 Err(_) => Some(-8) }",
        )
    },
    // Whatever the callback saw, `None` is what became of the original.
    once(
        "tried_then_none",
        "Short",
        "let tried = call.try_original(call.arg(0), call.arg(1)); None",
    ),
    once(
        "fails_after",
        "Short",
        "let tried = call.try_original_unchanged(); let nothing: [i64] = []; nothing[3]; None",
    ),
    once(
        "call_kept",
        "Short",
        "kept.set(Some(call)); let tried = call.try_original_unchanged(); None",
    ),
    // The original has run, so an argument can't be replaced any more: the
    // callback fails there, and what became of the original stands.
    once(
        "argument_set_after",
        "Short",
        "let tried = call.try_original_unchanged(); call.set_arg(1, 5); Some(-9)",
    ),
    // Only the last run counts; the first one's exception is freed.
    Case {
        throwing: Ends::Returns(6.0 + 2.0 * 2.0),
        runs: 2,
        ..once(
            "run_again",
            "Short",
            "let first = call.try_original_unchanged(); set_fail.call(0); \
             let second = call.try_original_unchanged(); None",
        )
    },
    // The callback calls another hooked method, whose original throws too.
    Case {
        runs: 2,
        ..once(
            "nested",
            "Short",
            "let inner = call_nothing.call_float(); let tried = call.try_original_unchanged(); None",
        )
    },
];

fn script(frontend: &Frontend, case: &Case) -> String {
    let Frontend {
        module,
        object,
        code,
        ..
    } = frontend;
    let shape = case.shape;
    let body = case.body.replace("FRONTEND", module);
    let hook = |shape: &str, signature: &str, body: &str| match signature {
        "" => format!(r#"code("{shape}").hook(|call: hooking::Call| {{ {body} }});"#),
        signature => format!(
            r#"code("{shape}").hook_as::<{}>(|call: hooking::Call| {{ {body} }}).unwrap();"#,
            signature.replace("OBJECT", object)
        ),
    };
    let nested = match case.name {
        "nested" => hook("Nothing", "", UNCHANGED),
        _ => String::new(),
    };
    let hook = hook(shape, case.signature, &body);
    format!(
        r#"
use std::cell;
use std::decimal;
use std::decimal::Decimal;
use std::stub::hooking;
use std::stub::{module};

fn ops(name: str) -> {module}::MethodPtr {{
    {module}::attach().unwrap().method("{ASSEMBLY}", "{TYPE}", name).unwrap()
}}

fn code(name: str) -> {module}::MethodPtr {{ ops(name){code} }}

fn install() {{
    let kept = cell::new(None);
    let set_fail = ops("SetFail");
    let call_nothing = ops("CallNothing");
    // Compiled by a first call, then hooked.
    call_nothing.call_float();
    ops("Call{shape}").call_float();
    {nested}
    {hook}
}}
"#
    )
}

/// Compiles `source` against the standard library and the stub's modules.
fn load(source: &str) -> Vm {
    let registry = Arc::new({
        let registry = xur_std::registry();
        xur_stub::register_modules(&registry);
        registry
    });
    let loader = MemoryFileLoader::new([("main.xur", source)]);
    let (program, diagnostics) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert!(diagnostics.is_empty(), "{messages:#?}");
    Vm::new(program, registry, Box::new(std::io::sink()))
}

/// The static methods of the test assembly, called with no script between.
struct Ops(Runtime);

impl Ops {
    fn entry(&self, method: &str) -> usize {
        self.0.method_pointer(ASSEMBLY, TYPE, method).unwrap() as usize
    }

    fn call(&self, method: &str, arguments: &[u64]) -> i32 {
        // SAFETY: the integer methods here take integers.
        unsafe { self.0.invoke(self.entry(method), arguments) }.unwrap() as i32
    }

    fn call_shape(&self, shape: &str) -> f64 {
        // SAFETY: `static double CallName()`.
        unsafe {
            self.0
                .invoke_float(self.entry(&format!("Call{shape}")), &[])
        }
        .unwrap()
    }

    /// Calls `shape`'s caller, whose method throws if `throws`. Gives what
    /// the caller got, how many methods ran, and whether it caught the
    /// object that was thrown last.
    fn outcome(&self, shape: &str, throws: bool) -> (f64, i32, bool) {
        self.call("Forget", &[]);
        self.call("SetFail", &[u64::from(throws)]);
        let before = self.call("Runs", &[]);
        let got = self.call_shape(shape);
        self.call("SetFail", &[0]);
        let caught = self.call("HasCaught", &[]) == 1;
        assert_eq!(
            self.call("CaughtIsLast", &[]) == 1,
            caught,
            "another object was caught"
        );
        (got, self.call("Runs", &[]) - before, caught)
    }
}

/// Hosts the runtime and runs the case this process was started for, if it
/// was started for one.
pub fn run_case_in_this_process(frontend: &Frontend) {
    let Ok(name) = std::env::var(CASE_VARIABLE) else {
        return;
    };
    let case = CASES.iter().find(|case| case.name == name);
    // SAFETY: `setrlimit` reads the limit it is given and nothing else.
    unsafe {
        let one_byte = libc::rlimit {
            rlim_cur: 1,
            rlim_max: 1,
        };
        libc::setrlimit(libc::RLIMIT_CORE, &one_byte);
    }
    let runtime = (frontend.start)();
    runtime
        .load_assembly_bytes(ASSEMBLY, &assembly(frontend.target))
        .unwrap();
    assert!(hao_runtime::set_runtime(runtime.clone()).is_ok());
    let Some(case) = case else {
        stacked::run_in_this_process(frontend, &name);
        println!("survived {name}");
        return;
    };
    let vm = load(&script(frontend, case));
    if let Err(error) = vm.run_fn("install").expect("no such function") {
        panic!("install: {}", error.message());
    }
    let ops = Ops(runtime);
    let returning = case
        .returning
        .unwrap_or_else(|| Shape::named(case.shape).sum());
    let throwing = match case.throwing {
        Ends::Rethrown => (-1.0, case.runs, true),
        Ends::Returns(value) => (value, case.runs, false),
    };
    // On a thread of their own: Mono scans native stacks, where an old frame
    // may still name an exception.
    std::thread::scope(|scope| {
        let rounds = scope.spawn(|| {
            for round in 0..30 {
                assert_eq!(
                    ops.outcome(case.shape, false),
                    (returning, case.runs, false)
                );
                assert_eq!(ops.outcome(case.shape, true), throwing, "round {round}");
                if round % 10 == 0 {
                    ops.call("Collect", &[2]);
                }
            }
        });
        rounds.join().unwrap();
    });
    // The last exception's handle was freed: nothing keeps it alive. (A case
    // that ran nothing threw none.)
    if case.runs > 0 {
        ops.call("Forget", &[]);
        ops.call("Collect", &[3]);
        assert_eq!(
            ops.call("WeakIsAlive", &[]),
            0,
            "the exception is still held"
        );
    }
    println!("survived {name}");
}

/// Puts the assembly beside this test binary, where a hook on a method found
/// by name reads the method's signature.
fn write_the_assembly_beside_the_test(target: TargetRuntime) {
    static WRITTEN: Once = Once::new();
    WRITTEN.call_once(|| {
        let directory = std::env::current_exe().unwrap();
        let directory = directory.parent().unwrap();
        // Renamed into place, so a process that reads it reads all of it.
        let unfinished = directory.join(format!("{ASSEMBLY}.{}.tmp", std::process::id()));
        std::fs::write(&unfinished, assembly(target)).unwrap();
        std::fs::rename(&unfinished, directory.join(format!("{ASSEMBLY}.dll"))).unwrap();
    });
}

/// Runs every case for `frontend`, each in a process of its own, and fails
/// with how the ones that didn't get through ended.
pub fn run_every_case(frontend: &Frontend) {
    let names = CASES
        .iter()
        .filter(|case| case.only_on.is_empty() || case.only_on == frontend.module)
        .map(|case| case.name.to_owned());
    run_each(frontend, names, &[]);
}

/// Runs every pair of hooks on one method for `frontend`, as
/// [`run_every_case`] does its cases.
pub fn run_every_stack(frontend: &Frontend) {
    // A method CoreCLR compiled again would leave its hooks behind.
    run_each(
        frontend,
        stacked::names(),
        &[("DOTNET_TieredCompilation", "0")],
    );
}

fn run_each(frontend: &Frontend, names: impl Iterator<Item = String>, variables: &[(&str, &str)]) {
    write_the_assembly_beside_the_test(frontend.target);
    let failures: Vec<String> = names
        .filter_map(|name| {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", frontend.test, "--nocapture"])
                .args(["--test-threads", "1"])
                .env(CASE_VARIABLE, &name)
                .envs(variables.iter().copied())
                // Mono writes a crash report into the directory it dies in,
                // and runs a debugger over itself for a backtrace.
                .env("MONO_CRASH_NOFILE", "1")
                .env("MONO_DEBUG", "no-gdb-backtrace")
                .current_dir(std::env::temp_dir())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            if output.status.success() && stdout.contains(&format!("survived {name}")) {
                return None;
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: Vec<&str> = stderr.lines().take(12).collect();
            Some(format!("{name}: {}\n{}", output.status, tail.join("\n")))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
