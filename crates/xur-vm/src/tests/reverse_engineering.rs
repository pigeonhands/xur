//! `std::re` and its examples.

use super::*;

#[test]
fn re_image_examples_run() {
    re_image_example(
        "example/re/image/build.xur",
        include_str!("../../../../example/re/image/build.xur"),
        "built 1024 bytes, magic 5a4d\n",
    );
    re_image_example(
        "example/re/image/fields.xur",
        include_str!("../../../../example/re/image/fields.xur"),
        "machine ImageFileMachine::Amd64\n",
    );
    re_image_example(
        "example/re/image/loaded.xur",
        include_str!("../../../../example/re/image/loaded.xur"),
        "answer at 180002000: b82a000000c3\n",
    );
    re_image_example(
        "example/re/image/sections.xur",
        include_str!("../../../../example/re/image/sections.xur"),
        "appended at .data+8\n\
         growing into the next section fails: true\n\
         valid before: false\nvalid after: true\n\
         .rdata holds b\"new\"\n",
    );
    re_image_example(
        "example/re/image/resources.xur",
        include_str!("../../../../example/re/image/resources.xur"),
        "RT_RCDATA #7 language 1033: 18 bytes\n  a resource's bytes\n\
         RCDATA holds 1 resource(s); icons: false\n",
    );
    re_image_example(
        "example/re/image/dynamic.xur",
        include_str!("../../../../example/re/image/dynamic.xur"),
        "DT_HASH = 232\nDT_STRTAB = 272\nDT_SYMTAB = 248\nDT_STRSZ = 32\nDT_SYMENT = 24\n\
         DT_SONAME = 1\nDT_NEEDED = 11\nDT_NEEDED = 22\n\
         soname: Some(\"libfoo.so\")\nneeded: [\"libreal.so\", \"libm.so.6\"]\n\
         rpath: None, runpath: None\n2 DT_NEEDED entries\n0 hidden symbols\n",
    );
}

// Parse/load options: the reflected `ModuleLoadOptions` record gains chainable
// builder methods (dispatched on the record via `from_value`), passed to
// `parse_with`.
#[test]
fn re_dotnet_load_options_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/load_options.xur",
            include_str!("../../../../example/re/dotnet/load_options.xur"),
        )]),
        Ok("parsed with options: Example.dll
  type: <Module>
"
        .into())
    );
}

// Constants and accessibility set on a new assembly survive a write and a
// parse.
#[test]
fn re_dotnet_constants_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/constants.xur",
            include_str!("../../../../example/re/dotnet/constants.xur"),
        )]),
        Ok("a top-level type cannot be private: true
Example.Limits is MemberAccessibility::Assembly
MemberAccessibility::Public Max = ConstantValue::I4(100) (ElementType::I4, 4 bytes)
MemberAccessibility::Private Name = ConstantValue::String(\"limits\") (ElementType::String, 12 bytes)
MemberAccessibility::Assembly Clamp: fallback defaults to ConstantValue::Null
Max still constant: false
"
        .into())
    );
}

// One instruction as text in either branch-target style, beside the offsets
// the body is written at.
#[test]
fn re_dotnet_format_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/format.xur",
            include_str!("../../../../example/re/dotnet/format.xur"),
        )]),
        Ok("0  ldarg.0  |  0: ldarg.0
1  brfalse.s IL_0009  |  1: brfalse.s @4
3  ldc.i4 1000  |  2: ldc.i4 1000
8  pop  |  3: pop
9  ldc.i4.0  |  4: ldc.i4.0
a  ret  |  5: ret
11 bytes of code
offset 9 starts instruction Some(4); offset 4 starts None
the branch's operand: @4
"
        .into())
    );
}

// The target runtime, special names, call kinds, binding flags and exception
// constructors come to scripts as enum values.
#[test]
fn re_dotnet_enums_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/enums.xur",
            include_str!("../../../../example/re/dotnet/enums.xur"),
        )]),
        Ok("TargetRuntime::NetFramework references mscorlib
the default is TargetRuntime::NetCore(9)
.ctor is an instance constructor
Run is an ordinary method
Console.WriteLine is called with no receiver
ldc.i4 36 asks for [\"INSTANCE\", \"NON_PUBLIC\"]
ExceptionConstructorKind::NewMessage of WellKnown::System(SystemType::ArgumentNullException)
takes one string: true
"
        .into())
    );
}

// Portable PDB round-trip: emit a PE + standalone .pdb carrying a document and
// sequence points, read the pair back, and confirm the debug info survives.
#[test]
fn re_dotnet_pdb_example_round_trips() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/pdb.xur",
            include_str!("../../../../example/re/dotnet/pdb.xur"),
        )]),
        Ok("wrote a 1536 byte PE and a 252 byte Portable PDB

=== source mapping read back from the PDB ===
Main (document: Program.cs)
  instruction 0 -> line 5, cols 9-44
  instruction 2 -> line 6, cols 9-18
"
        .into())
    );
}

// The .NET IL interpreter: scalars, an object receiver, a byte array in and
// out, a file given and one read through a callback, and a static constructor.
#[test]
fn re_dotnet_vm_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm.xur",
            include_str!("../../../../example/re/dotnet/vm.xur"),
        )]),
        Ok("is_interpretable: true
Answer() = 42
counter.GetValue() = 1337
Echo(de ad be ef) round-trips 4 bytes
Key() with key.bin given = 3 bytes
  it asked for key.bin
Key() through a reader = 1 bytes
Seeded: is_interpretable false, with statics true
Seeded() alone: could not fold a concrete value
Seeded() after the static constructor = Value::I32(7)
"
        .into())
    );
}

// Stepping through a run: a trace into a call, a changed value, a stop.
#[test]
fn re_dotnet_vm_debug_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm_debug.xur",
            include_str!("../../../../example/re/dotnet/vm_debug.xur"),
        )]),
        Ok("Area(3, 4), step by step:
  IL_0 ldarg.0  stack []
  IL_1 ldarg.1  stack [Value::I32(3)]
  IL_2 mul  stack [Value::I32(3), Value::I32(4)]
  IL_3 stloc.0  stack [Value::I32(12)]
  IL_4 ldloc.0  stack []
  IL_5 ldc.i4.2  stack [Value::I32(12)]
  IL_6 call int32 VmDebug.Shapes::Square(int32)  stack [Value::I32(12), Value::I32(2)]
    IL_0 ldarg.0  stack []
    IL_1 ldarg.0  stack [Value::I32(2)]
    IL_2 mul  stack [Value::I32(2), Value::I32(2)]
    IL_3 ret  stack [Value::I32(4)]
  IL_11 add  stack [Value::I32(12), Value::I32(4)]
  IL_12 ret  stack [Value::I32(16)]
= Value::I32(16)
with a = 100: Value::I32(104)
after 4 instructions: stopped by the debugger
"
        .into())
    );
}

// Bounds (step budget) and the missing-capability policy (Error vs Bail).
#[test]
fn re_dotnet_vm_limits_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm_limits.xur",
            include_str!("../../../../example/re/dotnet/vm_limits.xur"),
        )]),
        Ok("Sum() with a generous budget = Value::I32(100)
Sum() with budget(50): exceeded the step budget
bounded run of Add(2, 3) = Value::I32(5)
OnMissing::Error: opcode `add` is not enabled in this VM
OnMissing::Bail: could not fold a concrete value
"
        .into())
    );
}

// The run report: unmodeled calls, a tripped limit, a disabled opcode.
#[test]
fn re_dotnet_vm_report_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm_report.xur",
            include_str!("../../../../example/re/dotnet/vm_report.xur"),
        )]),
        Ok("Greet() folded to Some(Value::I32(7))
  but its report flags: [UnmodeledCall::WellKnown(WellKnownMethod::Console(ConsoleMethod::WriteLineStr))]
  (steps 4, stopped false)
  model next: System.Console::WriteLine
budget(1) tripped the step limit (after 2 steps)
the run stopped on a disabled `add`
Fail() threw System.InvalidOperationException: bad state
  warnings: [], not_modeled: None
body(7) = Value::I32(21)
  with budget(1): limit_hit Some(Limit::Steps)
"
        .into())
    );
}

// Environment providers: ProcessorCount and a manifest resource.
#[test]
fn re_dotnet_vm_providers_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm_providers.xur",
            include_str!("../../../../example/re/dotnet/vm_providers.xur"),
        )]),
        Ok("Cores() with no provider = Some(Value::I32(1))
Cores() with processor_count(8) = Value::I32(8)
FirstResByte() with no provider = None
  the run asked for resource blob
FirstResByte() with resources = Value::I32(42)
"
        .into())
    );
}

// Script intrinsics: replace a BCL call, rewrite the built-in's answer, log and
// pass the rest through unchanged, and answer a static field.
#[test]
fn re_dotnet_vm_intrinsics_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm_intrinsics.xur",
            include_str!("../../../../example/re/dotnet/vm_intrinsics.xur"),
        )]),
        Ok("built-in handler only:
  Cores()       = Some(Value::I32(1))
  Shout(\"hi\")   = Some(Value::Str(\"HI!\"))
  Answer()      = Some(Value::I32(42))
  Blank()       = Some(Value::Str(\"\"))

with the script's handler:
  Cores()       = Value::I32(8)
  [hook] System.String::ToUpper [Value::Str(\"hi\")] -> Some(Value::Str(\"HI\"))
  [hook] System.String::Concat [Value::Str(\"HI\"), Value::Str(\"!\")] -> Some(Value::Str(\"HI!\"))
  Shout(\"hi\")   = Value::Str(\"HI!\")
  Answer()      = Value::I32(4101)
  [hook] read System.String::Empty
  Blank()       = Value::Str(\"<empty>\")
"
        .into())
    );
}

// std::native calls real libc on Linux and self-skips elsewhere, so just assert
// it runs — enough to catch a binding/marshalling regression.
#[test]
fn native_call_libc_example_runs() {
    assert!(
        run_files(&[(
            "example/native/call_libc.xur",
            include_str!("../../../../example/native/call_libc.xur"),
        )])
        .is_ok()
    );
}

// Obfuscation output is non-deterministic (random renames), so just assert the
// example runs — enough to catch hao-obf API drift (a new config field, say).
#[test]
fn re_dotnet_obf_example_runs() {
    assert!(
        run_files(&[(
            "example/re/dotnet/obf.xur",
            include_str!("../../../../example/re/dotnet/obf.xur"),
        )])
        .is_ok()
    );
}

// Scoped protection (add_for + scope_matching): the predicate runs per method,
// so this catches a regression in the Scope/MethodInfo projection too.
#[test]
fn re_dotnet_obf_scope_example_runs() {
    assert!(
        run_files(&[(
            "example/re/dotnet/obf_scope.xur",
            include_str!("../../../../example/re/dotnet/obf_scope.xur"),
        )])
        .is_ok()
    );
}

// Composing the pass set: all()/new(), remove(), and the InterleavedMba variant.
#[test]
fn re_dotnet_obf_passes_example_runs() {
    assert!(
        run_files(&[(
            "example/re/dotnet/obf_passes.xur",
            include_str!("../../../../example/re/dotnet/obf_passes.xur"),
        )])
        .is_ok()
    );
}

// Stack heights, slot uses, macro forms and insert_after on an emitted body.
#[test]
fn re_dotnet_il_example_runs() {
    let out = run_files(&[(
        "example/re/dotnet/il.xur",
        include_str!("../../../../example/re/dotnet/il.xur"),
    )])
    .unwrap();
    for line in [
        "  [1] stloc.0 SlotAccess::Store local 0\n",
        "  [0] ldloc.0 SlotAccess::Load local 0 (pure)\n",
        "simplified: stloc\noptimized:  stloc.0\n",
        "IL_000a: ldc.i4.0; IL_000b: pop; IL_000c: ldc.i4.7; IL_000d: stloc.0;",
    ] {
        assert!(out.contains(line), "missing {line:?} in {out}");
    }
}

// A body's control-flow graph, on the installed .NET's Enumerable.Count (the
// example says so and returns when there is no .NET install).
#[test]
fn re_dotnet_cfg_example_runs() {
    let out = run_files(&[(
        "example/re/dotnet/cfg.xur",
        include_str!("../../../../example/re/dotnet/cfg.xur"),
    )])
    .unwrap();
    if out.starts_with("no .NET install") {
        return;
    }
    assert!(out.contains("CfgHandler::Finally"), "{out}");
    assert!(out.contains("loop: block"), "{out}");
}

// Raw tokens, IL offsets and member references followed to definitions.
#[test]
fn re_dotnet_tokens_example_runs() {
    let out = run_files(&[(
        "example/re/dotnet/tokens.xur",
        include_str!("../../../../example/re/dotnet/tokens.xur"),
    )])
    .unwrap();
    assert!(out.starts_with(
        "IL_0002: call (token 0x06000001)\n  resolves to Twice with 4 instruction(s)\n  IL_0002 is instruction 1\n  IL_0003 starts no instruction: None\n0x06000099 names: None\n"
    ), "{out}");
}

// Deob pass selection, typed protectors, module passes, and rename_back.
#[test]
fn re_dotnet_deob_passes_example_runs() {
    let out = run_files(&[(
        "example/re/dotnet/deob_passes.xur",
        include_str!("../../../../example/re/dotnet/deob_passes.xur"),
    )])
    .expect("deob_passes example runs");
    // The deob binding surfaces hao-deob's full engine pass list.
    assert!(out.contains(
        r#"engine passes: ["inline", "mba", "unflatten", "cflow", "cleanup", "prune-locals"]"#
    ));
    // rename_back restores both the type (`a` -> `App.Program`) and method.
    assert!(out.contains("renamed 2 symbol(s)"));
    assert!(out.contains("App.Program"));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn re_proc_examples_run() {
    for (file, source) in [
        (
            "example/re/proc/modules.xur",
            include_str!("../../../../example/re/proc/modules.xur"),
        ),
        (
            "example/re/proc/regions.xur",
            include_str!("../../../../example/re/proc/regions.xur"),
        ),
        (
            "example/re/proc/read.xur",
            include_str!("../../../../example/re/proc/read.xur"),
        ),
        (
            "example/re/proc/typed_pointers.xur",
            include_str!("../../../../example/re/proc/typed_pointers.xur"),
        ),
    ] {
        assert!(run_files(&[(file, source)]).is_ok(), "{file} failed");
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn a_module_is_read_through_a_pointer_to_its_base() {
    let src = r#"
        use std::re::proc;
        #[repr(C)]
        struct ElfHeader { #[field(size = 16)] ident: bytes, kind: u16, machine: u16 }
        fn main() {
            let handle = proc::open_current().unwrap();
            let base = handle.modules().unwrap()[0].base;
            let elf = handle.pointer(base) as *ElfHeader;
            let raw = handle.read(base, 20).unwrap();
            std::assert::is_eq(elf.ident, raw.slice(0, 16).unwrap());
            std::assert::is_eq(elf.machine, raw.read_u16_le(18));
        }"#;
    assert_eq!(run(src), Ok(String::new()));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn a_pointer_into_a_process_raises_where_nothing_is() {
    for (access, body) in [("read", "p.a;"), ("readwrite", "p.a = 1;"), ("read", "*p;")] {
        let src = format!(
            "use std::re::proc;
             struct S {{ a: u32 }}
             fn main() {{
                 let handle = proc::open(proc::current_pid(), \"{access}\").unwrap();
                 let p = handle.pointer(16) as *S;
                 {body}
             }}"
        );
        let error = run(&src).unwrap_err();
        assert!(error.contains("0x10"), "{body}: {error}");
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn proc_inspects_the_current_process() {
    let src = r#"
        use std::re::proc;
        fn main() {
            let io = std::io;
            let handle = proc::open_current().unwrap();
            let modules = handle.modules().unwrap();
            io::println("{} {} {}", proc::current_pid() > 0, handle.pointer_width().unwrap(), modules.len() > 0);
            io::println("{} {}", handle.read(modules[0].base, 4).unwrap().len(), handle.is_alive());
            io::println("{}", proc::protection_names(7));
        }
    "#;
    assert_eq!(
        run(src),
        Ok("true 8 true\n4 true\n[\"READ\", \"WRITE\", \"EXECUTE\"]\n".into())
    );
}

#[test]
fn std_re_reports_bad_input() {
    assert_eq!(
        run("fn main() { std::io::println(\"{}\", std::re::AnyImage::load(b\"nope\").is_err()); }"),
        Ok("true\n".into())
    );
    assert_eq!(
        run("fn main() { std::re::pe::ImageDef::new_dll(\"Amd64\"); }"),
        Err("expected `ImageFileMachine`, found string".into())
    );
    assert_eq!(
        run("fn main() { std::io::println(\"{}\", std::re::pe::section_flags([\"NOPE\"])); }"),
        Ok("Err(\"no flag `NOPE`\")\n".into())
    );
}
