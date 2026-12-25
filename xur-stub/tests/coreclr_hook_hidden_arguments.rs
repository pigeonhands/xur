#![cfg(all(feature = "hao-runtime", target_arch = "x86_64", target_os = "linux"))]

//! Whether compiled CoreCLR code takes anything in `r10` or `r11`. A hook
//! that saves registers goes through a trampoline that overwrites both on the
//! way to its detour, a managed detour is free to use them, and neither
//! restores them for the original, so a method that was handed a hidden
//! argument in either would misbehave under these hooks.
//!
//! The runtime passes hidden values in those registers to its *stubs*
//! (the dispatch cell of an interface call, the method of a precode), which
//! consume them before the method's own code runs. This hooks the code each
//! kind of call ends in, with a hook that passes every call through, and
//! checks that calls give what they gave before, before and after the
//! runtime recompiles the methods:
//!
//! - an interface method called through the interface,
//! - a generic method over a reference type, called directly (shared code
//!   that takes its instantiation as a hidden first argument, in the first
//!   argument register) and through a function pointer (an instantiating
//!   stub, which moves the arguments up and jumps to the shared code),
//! - an instance method of a generic class over a reference type,
//! - a static and an instance method called through a delegate.
//!
//! The runtime is hosted in a process of its own (this test binary, run
//! again). Passes without running anything where .NET is not installed.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use hao::dotnet::entries::{GenericParam, InterfaceImpl, TypeDef, TypeDefOrRef, TypeSpec};
use hao::dotnet::il::{Emitter, MemberToken, OpCode};
use hao::dotnet::md::streams::tables_stream::MethodImplFlags;
use hao::prelude::well_known::SystemType;
use hao::prelude::*;
use hao_runtime::Runtime;
use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

const ASSEMBLY: &str = "HiddenArguments";
const NAMESPACE: &str = "HiddenArguments";
/// Set in the process that hosts the runtime.
const CHILD_VARIABLE: &str = "XUR_HIDDEN_ARGUMENTS_CHILD";

/// One kind of call: `caller(x)` makes it, `code()` gives the address the
/// call's target is entered at, and the call gives `x * scale + offset`.
struct Call {
    name: &'static str,
    /// The hook's: the method's own, or for a generic one, whose signature
    /// the runtime doesn't give, enough for the registers it can take.
    parameters: &'static str,
    caller: &'static str,
    code: &'static str,
    scale: i64,
    offset: i64,
}

const CALLS: &[Call] = &[
    Call {
        name: "interface",
        parameters: "square: i64, x: i32",
        caller: "ThroughInterface",
        code: "SidesCode",
        scale: 1,
        offset: 4,
    },
    Call {
        name: "generic method",
        parameters: "hidden: i64, o: i64, x: i64",
        caller: "ThroughGeneric",
        code: "EchoCode",
        scale: 1,
        offset: 1,
    },
    Call {
        name: "generic method through a function pointer",
        parameters: "o: i64, x: i64, unused: i64",
        caller: "ThroughGenericPointer",
        code: "EchoCode",
        scale: 1,
        offset: 1,
    },
    Call {
        name: "generic class",
        parameters: "this: i64, o: i64, x: i64",
        caller: "ThroughGenericClass",
        code: "CheckCode",
        scale: 1,
        offset: 2,
    },
    Call {
        name: "static delegate",
        parameters: "x: i32",
        caller: "ThroughDelegate",
        code: "TwiceCode",
        scale: 2,
        offset: 0,
    },
    Call {
        name: "instance delegate",
        parameters: "square: i64, x: i32",
        caller: "ThroughInstanceDelegate",
        code: "ThriceCode",
        scale: 3,
        offset: 0,
    },
];

fn no_inlining(method: &Entry<Method>) {
    method.get_mut().impl_flags |= MethodImplFlags::NoInlining;
}

/// ```csharp
/// namespace HiddenArguments;
/// public interface IShape { int Sides(int x); }
/// public class Square : IShape {
///     [NoInlining] public int Sides(int x) => x + 4;
///     [NoInlining] public int Thrice(int x) => x * 3;
/// }
/// public class Box<T> {
///     [NoInlining] public int Check(object o, int x) => o is T ? x + 2 : -2;
/// }
/// public static class Ops {
///     [NoInlining] static IShape Make() => new Square();
///     [NoInlining] static int Echo<T>(object o, int x) => o is T ? x + 1 : -1;
///     [NoInlining] static int Twice(int x) => x * 2;
///     public static int ThroughInterface(int x) => Make().Sides(x);
///     public static int ThroughGeneric(int x) => Echo<string>("s", x);
///     public static unsafe int ThroughGenericPointer(int x) =>
///         ((delegate*<object, int, int>)&Echo<string>)("s", x);
///     public static int ThroughGenericClass(int x) => new Box<string>().Check("s", x);
///     public static int ThroughDelegate(int x) => new Func<int, int>(Twice)(x);
///     public static int ThroughInstanceDelegate(int x) => new Func<int, int>(new Square().Thrice)(x);
///     // The address each target is entered at: `&Square.Sides`, and so on.
///     public static nint SidesCode(); EchoCode(); CheckCode(); TwiceCode(); ThriceCode();
/// }
/// ```
fn assembly() -> Vec<u8> {
    let mut module = Module::new(
        ASSEMBLY,
        ModuleKind::Dll,
        TargetRuntime::NetCoreImplementation(9),
    );
    let object = module.corlib_type(SystemType::Object).unwrap();
    let instance = MethodFlags::Public | MethodFlags::HideBySig;
    let int_of_int = || MethodSig::new_instance(TypeSig::INT32, vec![TypeSig::INT32]);
    let checks = || vec![TypeSig::OBJECT, TypeSig::INT32];
    // `o is <ty> ? x + <offset> : -<offset>`, with `o` and `x` at `first`.
    fn is_instance(e: &mut Emitter, ty: TypeSig, first: u16, offset: i32) {
        let spec = TypeDefOrRef::TypeSpec(Entry::new(TypeSpec {
            signature: ty,
            custom_attributes: Vec::new(),
        }));
        let no = e.label();
        e.ldarg(first).isinst(spec).branch(OpCode::Brfalse, no);
        e.ldarg(first + 1).ldc_i4(offset).op(OpCode::Add).ret();
        e.mark(no);
        e.ldc_i4(-offset).ret();
    }

    let ishape = module.add_type(TypeDef::new(
        TypeAttributes::Public | TypeAttributes::Interface | TypeAttributes::Abstract,
        NAMESPACE,
        "IShape",
        None,
    ));
    let ishape_sides = ishape.add_method(Method::new(
        instance | MethodFlags::Virtual | MethodFlags::NewSlot | MethodFlags::Abstract,
        "Sides",
        int_of_int(),
    ));

    let square = module.add_type(TypeDef::new(
        TypeAttributes::Public,
        NAMESPACE,
        "Square",
        Some(object.clone()),
    ));
    square
        .get_mut()
        .interfaces
        .push(InterfaceImpl::new(TypeDefOrRef::TypeDef(ishape.clone())));
    let square_ctor = square.add_method(Method::new_ctor(vec![]).with_body(Emitter::build(|e| {
        e.ret();
    })));
    let sides = square.add_method(
        Method::new(
            instance | MethodFlags::Virtual | MethodFlags::NewSlot | MethodFlags::Final,
            "Sides",
            int_of_int(),
        )
        .with_body(Emitter::build(|e| {
            e.ldarg(1).ldc_i4(4).op(OpCode::Add).ret();
        })),
    );
    no_inlining(&sides);
    let thrice = square.add_method(Method::new(instance, "Thrice", int_of_int()).with_body(
        Emitter::build(|e| {
            e.ldarg(1).ldc_i4(3).op(OpCode::Mul).ret();
        }),
    ));
    no_inlining(&thrice);

    let boxed = module.add_type(TypeDef::new(
        TypeAttributes::Public,
        NAMESPACE,
        "Box`1",
        Some(object),
    ));
    boxed.add_generic_param(GenericParam::new(0, "T"));
    boxed.add_method(Method::new_ctor(vec![]).with_body(Emitter::build(|e| {
        e.ret();
    })));
    let check = boxed.add_method(
        Method::new(
            instance,
            "Check",
            MethodSig::new_instance(TypeSig::INT32, checks()),
        )
        .with_body(Emitter::build(|e| is_instance(e, TypeSig::Var(0), 1, 2))),
    );
    no_inlining(&check);
    let box_of_string =
        module.import_generic_instance(TypeDefOrRef::TypeDef(boxed), vec![TypeSig::STRING]);
    let box_ctor = module
        .import_method_on(
            &box_of_string,
            ".ctor",
            MethodSig::new_instance(TypeSig::VOID, vec![]),
        )
        .unwrap();
    let box_check = module
        .import_method_on(
            &box_of_string,
            "Check",
            MethodSig::new_instance(TypeSig::INT32, checks()),
        )
        .unwrap();

    let func = module.corlib_type(SystemType::Func_2).unwrap();
    let func = module.import_generic_instance(func, vec![TypeSig::INT32, TypeSig::INT32]);
    let func_ctor = module
        .import_method_on(
            &func,
            ".ctor",
            MethodSig::new_instance(TypeSig::VOID, vec![TypeSig::OBJECT, TypeSig::NATIVE_INT]),
        )
        .unwrap();
    let func_invoke = module
        .import_method_on(
            &func,
            "Invoke",
            MethodSig::new_instance(TypeSig::Var(1), vec![TypeSig::Var(0)]),
        )
        .unwrap();

    let ops = module.add_static_class(NAMESPACE, "Ops").unwrap();
    let add = |name: &str, signature: MethodSig, body: &dyn Fn(&mut Emitter)| {
        ops.add_method(
            Method::public_static(name, signature).with_body(Emitter::build(|e| body(e))),
        )
    };
    let caller = || MethodSig::new_static(TypeSig::INT32, vec![TypeSig::INT32]);
    let code = || MethodSig::new_static(TypeSig::NATIVE_INT, vec![]);

    let make = add(
        "Make",
        MethodSig::new_static(TypeSig::Class(TypeDefOrRef::TypeDef(ishape)), vec![]),
        &|e| {
            e.newobj(square_ctor.clone()).ret();
        },
    );
    no_inlining(&make);
    let mut echo_signature = MethodSig::new_static(TypeSig::INT32, checks());
    echo_signature.generic_param_count = 1;
    let echo = add("Echo", echo_signature, &|e| {
        is_instance(e, TypeSig::MVar(0), 0, 1)
    });
    echo.add_generic_param(GenericParam::new(0, "T"));
    no_inlining(&echo);
    let echo_of_string = module
        .import_method_spec(MemberToken::Method(echo), vec![TypeSig::STRING])
        .unwrap();
    let twice = add("Twice", caller(), &|e| {
        e.ldarg(0).ldc_i4(2).op(OpCode::Mul).ret();
    });
    no_inlining(&twice);

    add("ThroughInterface", caller(), &|e| {
        e.call(make.clone())
            .ldarg(0)
            .callvirt(ishape_sides.clone())
            .ret();
    });
    add("ThroughGeneric", caller(), &|e| {
        e.ldstr("s").ldarg(0).call(echo_of_string.clone()).ret();
    });
    add("ThroughGenericPointer", caller(), &|e| {
        e.ldstr("s").ldarg(0).ldftn(echo_of_string.clone());
        e.calli(MethodSig::new_static(TypeSig::INT32, checks()))
            .ret();
    });
    add("ThroughGenericClass", caller(), &|e| {
        e.newobj(box_ctor.clone()).ldstr("s").ldarg(0);
        e.call(box_check.clone()).ret();
    });
    add("ThroughDelegate", caller(), &|e| {
        e.op(OpCode::Ldnull)
            .ldftn(twice.clone())
            .newobj(func_ctor.clone());
        e.ldarg(0).callvirt(func_invoke.clone()).ret();
    });
    add("ThroughInstanceDelegate", caller(), &|e| {
        e.newobj(square_ctor.clone())
            .ldftn(thrice.clone())
            .newobj(func_ctor.clone());
        e.ldarg(0).callvirt(func_invoke.clone()).ret();
    });
    add("SidesCode", code(), &|e| {
        e.ldftn(sides.clone()).ret();
    });
    add("EchoCode", code(), &|e| {
        e.ldftn(echo_of_string.clone()).ret();
    });
    add("CheckCode", code(), &|e| {
        e.ldftn(box_check.clone()).ret();
    });
    add("TwiceCode", code(), &|e| {
        e.ldftn(twice.clone()).ret();
    });
    add("ThriceCode", code(), &|e| {
        e.ldftn(thrice.clone()).ret();
    });
    module.write().unwrap()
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

/// The script that hooks the code at each of `addresses`, one per call of
/// [`CALLS`], with a hook that counts the call and passes it through. Its
/// `main` then makes each call a few hundred times, over time enough for the
/// runtime to recompile the methods, and gives a line per call: how many
/// times its hook ran, and how many calls gave something else than they
/// should.
fn script(addresses: &[usize]) -> String {
    let mut hooks = String::new();
    let mut lines = String::new();
    for (index, (call, address)) in CALLS.iter().zip(addresses).enumerate() {
        let (caller, scale, offset) = (call.caller, call.scale, call.offset);
        let parameters = call.parameters;
        // Calls that end at one address share its hook.
        let first = addresses.iter().position(|other| other == address).unwrap();
        if first == index {
            hooks.push_str(&format!(
                "    let hits_{index} = cell::new(0);\n    \
                 hooking::create({address}, |{parameters}| {{ \
                 hits_{index}.set(hits_{index}.get() + 1); None }}).unwrap().apply().unwrap();\n"
            ));
        }
        lines.push_str(&format!(
            "    let wrong_{index} = wrong(\"{caller}\", {scale}, {offset});\n    \
             report = fmt::format(\"{{}}{{}} {{}}\\n\", report, hits_{first}.get(), wrong_{index});\n"
        ));
    }
    format!(
        r#"
use std::cell;
use std::fmt;
use std::stub::coreclr;
use std::stub::hooking;
use std::time;

fn wrong(caller: str, scale: i64, offset: i64) -> i64 {{
    let method = coreclr::attach().unwrap().method("{ASSEMBLY}", "{NAMESPACE}.Ops", caller).unwrap();
    let wrong = 0;
    let x = 0;
    while x < 400 {{
        if method.call(x) != x * scale + offset {{ wrong += 1; }}
        // The runtime recompiles a method called thirty times, a moment
        // later, on another thread.
        if x % 40 == 39 {{ time::sleep(time::from_millis(60)); }}
        x += 1;
    }}
    wrong
}}

fn main() -> str {{
{hooks}    let report = "";
{lines}    report
}}
"#
    )
}

/// The code an instantiating stub at `stub` jumps to: the stub moves the
/// arguments up one register, puts the instantiation in the first, and ends
/// in `movabs rax, <shared code's entry>; jmp rax`. `None` for anything else.
///
/// # Safety
/// `stub` must be the address of at least 28 readable bytes of code.
unsafe fn shared_code_behind(stub: usize) -> Option<usize> {
    // SAFETY: the caller's contract.
    let bytes = unsafe { std::slice::from_raw_parts(stub as *const u8, 28) };
    if bytes[16..18] != [0x48, 0xb8] || bytes[26..28] != [0xff, 0xe0] {
        return None;
    }
    let entry = usize::from_le_bytes(bytes[18..26].try_into().unwrap());
    // SAFETY: the stub jumps there, so it is a method's entry.
    unsafe { hao_runtime::jit::resolve_jit_body(entry) }.ok()
}

/// Hosts the runtime: only in the process started for it.
#[test]
fn in_this_process() {
    if std::env::var(CHILD_VARIABLE).is_err() {
        return;
    }
    let runtime = Runtime::coreclr().unwrap();
    runtime.load_assembly_bytes(ASSEMBLY, &assembly()).unwrap();
    let ops = |name: &str, parameters: i32| {
        runtime
            .find_method_from_loaded(ASSEMBLY, "HiddenArguments.Ops", name, parameters)
            .unwrap() as usize
    };
    // A first call compiles each target (and has the runtime make the stubs
    // on the way to it); its code is then what its function pointer leads to.
    for call in CALLS {
        // SAFETY: the callers take one `int`.
        let first = unsafe { runtime.try_call_integers(ops(call.caller, 1), &[5]) }.unwrap();
        assert_eq!(first as i64, 5 * call.scale + call.offset, "{}", call.name);
    }
    let mut addresses = Vec::new();
    for call in CALLS {
        // SAFETY: the code methods take nothing.
        let entry = unsafe { runtime.try_call_integers(ops(call.code, 0), &[]) }.unwrap();
        // SAFETY: `entry` is the entry of a method of the loaded assembly.
        let code = unsafe { hao_runtime::jit::resolve_jit_body(entry as usize) }.unwrap();
        println!("{}: entry {entry:#x}, code {code:#x}", call.name);
        // A direct call of the generic method runs the code its
        // instantiations share, which the stub jumps to.
        let code = if call.caller == "ThroughGeneric" {
            // SAFETY: `code` is the stub the function pointer leads to.
            match unsafe { shared_code_behind(code) } {
                Some(shared) => {
                    println!("{}: shared code {shared:#x}", call.name);
                    shared
                }
                None => {
                    println!("{}: the stub at {code:#x} is of no known shape", call.name);
                    code
                }
            }
        } else {
            code
        };
        addresses.push(code);
    }
    assert!(hao_runtime::set_runtime(runtime).is_ok());
    let vm = load(&script(&addresses));
    let report = match vm.run_fn("main").expect("no main") {
        Ok(Value::Str(report)) => report.to_string(),
        Ok(other) => panic!("main returned {}", other.kind()),
        Err(error) => panic!("main: {}", error.message()),
    };
    let mut never_hooked = Vec::new();
    for (call, line) in CALLS.iter().zip(report.lines()) {
        let (hits, wrong) = line.split_once(' ').unwrap();
        println!(
            "{}: hook ran {hits} times, {wrong} wrong results",
            call.name
        );
        assert_eq!(wrong, "0", "{}", call.name);
        if hits == "0" {
            never_hooked.push(call.name);
        }
    }
    assert!(never_hooked.is_empty(), "never hooked: {never_hooked:?}");
    println!("every call was right");
}

#[test]
fn no_call_into_hooked_code_depends_on_r10_or_r11() {
    if hao_runtime::find_dotnet_root().is_none() {
        eprintln!("skipping: .NET is not installed");
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "in_this_process", "--nocapture"])
        .args(["--test-threads", "1"])
        .env(CHILD_VARIABLE, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("every call was right"),
        "{}\n{stdout}\n{stderr}",
        output.status
    );
}
