use std::path::Path;

use xur_resolve::{DefKind, Namespace, Program, Res};
use xur_span::{MemoryFileLoader, Symbol};

use crate::{ItemIndex, display_function, lower};

/// The bytecode listing of function `name` in a program made of `src`.
fn listing(src: &str, name: &str) -> String {
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let natives = Box::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        natives,
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    let Some(Res::Def(DefKind::Fn, def)) =
        resolutions.lookup(root, Namespace::Value, Symbol::intern(name))
    else {
        panic!("no function `{name}`");
    };
    let items = ItemIndex::new(&program);
    let function = lower(&program, &items, def).expect("a function");
    display_function(&function, resolutions)
}

#[test]
fn arithmetic() {
    insta_like(
        &listing("fn add(a: i64, b: i64) -> i64 { a + b * 2 }", "add"),
        "fn add (captures: 0, params: 2, registers: 5)
  bb0:
    check r0: i64
    check r1: i64
    r2 = 2
    r3 = r1 * r2
    r4 = r0 + r3
    check r4: i64
    return r4",
    );
}

/// Compares a listing, printing it in full on mismatch.
/// Trailing whitespace is ignored.
fn insta_like(actual: &str, expected: &str) {
    assert!(
        actual.trim_end() == expected.trim_end(),
        "expected:\n{expected}\nactual:\n{actual}"
    );
}

#[test]
fn if_is_an_expression() {
    insta_like(
        &listing("fn f(c: bool) -> i64 { if c { 1 } else { 2 } }", "f"),
        "fn f (captures: 0, params: 1, registers: 4)
  bb0:
    check r0: bool
    branch r0 ? bb1 : bb2
  bb1:
    r2 = 1
    r1 = r2
    goto bb3
  bb2:
    r3 = 2
    r1 = r3
    goto bb3
  bb3:
    check r1: i64
    return r1",
    );
}

#[test]
fn match_tests_each_arm() {
    insta_like(
        &listing(
            "fn f(o: Option<i64>) -> i64 { match o { Some(x) => x, None => 0 } }",
            "f",
        ),
        "fn f (captures: 0, params: 1, registers: 7)
  bb0:
    check r0: Option
    r2 = r0 is Option::Some
    branch r2 ? bb3 : bb2
  bb1:
    check r1: i64
    return r1
  bb2:
    r5 = r0 is Option::None
    branch r5 ? bb5 : bb4
  bb3:
    r3 = r0.0
    r4 = r3
    r1 = r4
    goto bb1
  bb4:
    no match
  bb5:
    r6 = 0
    r1 = r6
    goto bb1",
    );
}

#[test]
fn try_returns_errors_early() {
    insta_like(
        &listing(
            "fn f(r: Result<i64, i64>) -> Result<i64, i64> { let v = r?; Ok(v + 1) }",
            "f",
        ),
        "fn f (captures: 0, params: 1, registers: 7)
  bb0:
    check r0: Result
    r1, r2 = try_unwrap r0
    branch r1 ? bb1 : bb2
  bb1:
    goto bb3
  bb2:
    return? r0
  bb3:
    r3 = r2
    r4 = 1
    r5 = r3 + r4
    r6 = Result::Ok(r5)
    check r6: Result
    return r6",
    );
}

#[test]
fn for_loops_iterate() {
    insta_like(
        &listing(
            "fn f(xs: [i64]) -> i64 { let total = 0; for x in xs { total = total + x; } total }",
            "f",
        ),
        "fn f (captures: 0, params: 1, registers: 10)
  bb0:
    check r0: [_]
    r1 = 0
    r2 = r1
    r3 = iter r0
    goto bb1
  bb1:
    r4 = next r3 ? bb2 : bb3
  bb2:
    r5 = ()
    r6 = r2 + r4
    r2 = r6
    r7 = ()
    r8 = ()
    goto bb1
  bb3:
    r9 = ()
    check r2: i64
    return r2",
    );
}

#[test]
fn closures_capture_values() {
    insta_like(
        &listing("fn f(k: i64) { let add = |x| x + k; add(1); }", "f"),
        "fn f (captures: 0, params: 1, registers: 6)
  bb0:
    check r0: i64
    r1 = closure#0(r0)
    r2 = r1
    r3 = 1
    r4 = call r2(r3)
    r5 = ()
    return r5

fn f::closure#0 (captures: 1, params: 1, registers: 3)
  bb0:
    r2 = r1 + r0
    return r2
",
    );
}

#[test]
fn and_short_circuits() {
    insta_like(
        &listing("fn f(a: bool, b: bool) -> bool { a && b }", "f"),
        "fn f (captures: 0, params: 2, registers: 3)
  bb0:
    check r0: bool
    check r1: bool
    r2 = r0
    branch r0 ? bb1 : bb2
  bb1:
    r2 = r1
    goto bb2
  bb2:
    check r2: bool
    return r2",
    );
}

/// Lowers function `name` from `src` and returns its bytecode `Function`.
fn lowered(src: &str, name: &str) -> crate::Function {
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let natives = Box::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        natives,
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    let Some(Res::Def(DefKind::Fn, def)) =
        resolutions.lookup(root, Namespace::Value, Symbol::intern(name))
    else {
        panic!("no function `{name}`");
    };
    let items = ItemIndex::new(&program);
    lower(&program, &items, def).expect("a function")
}

#[test]
fn jit_policy_from_attribute() {
    use crate::JitPolicy;
    let body = "fn f() -> i64 { 1 }";
    assert_eq!(lowered(body, "f").jit, JitPolicy::Interpret);
    assert_eq!(
        lowered(&format!("#[jit(always)]\n{body}"), "f").jit,
        JitPolicy::Always
    );
    assert_eq!(
        lowered(&format!("#[jit(never)]\n{body}"), "f").jit,
        JitPolicy::Never
    );
    assert_eq!(
        lowered(&format!("#[jit(eager)]\n{body}"), "f").jit,
        JitPolicy::Eager
    );
}

/// The signature of `name` in a program made of `src`.
fn signature(src: &str, name: &str) -> crate::FnSig {
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(xur_std::registry()),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let items = ItemIndex::new(&program);
    crate::fn_signature(&program, &items, name).expect("a function")
}

#[test]
fn signature_of_struct_params() {
    use crate::{AttrArg, TypeSig};
    let sig = signature(
        "use std::cell;
        enum Mode { Hex, Text, Rgb(u8, u8, u8) }
        struct Item { name: str, age: u8 }
        struct Opts {
            #[range(0, 100, step = 5)] level: cell::Cell<u8>,
            items: [Item],
            mode: Mode,
        }
        fn widget(opts: Opts, scale: f64, (a, b): (i32, bool)) -> str { \"\" }",
        "widget",
    );
    assert_eq!(sig.params.len(), 3);
    assert_eq!(sig.params[0].name, "opts");
    assert_eq!(sig.params[2].name, "_");
    assert_eq!(sig.ret, TypeSig::Str);
    assert_eq!(sig.params[1].ty, TypeSig::Float { name: "f64" });
    assert!(matches!(&sig.params[2].ty, TypeSig::Tuple(tys) if tys.len() == 2));

    let TypeSig::Struct { name, fields, .. } = &sig.params[0].ty else {
        panic!("{:?}", sig.params[0].ty);
    };
    assert_eq!(name, "Opts");
    let names: Vec<_> = fields.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["level", "items", "mode"]);

    // A native type keeps its type argument, and the field its attribute.
    let TypeSig::Native { args, .. } = &fields[0].ty else {
        panic!("{:?}", fields[0].ty);
    };
    assert_eq!(
        args[0],
        TypeSig::Int {
            name: "u8",
            min: 0,
            max: 255
        }
    );
    let range = &fields[0].attrs[0];
    assert_eq!(range.name, "range");
    assert_eq!((range.number(0), range.number(1)), (Some(0.0), Some(100.0)));
    assert_eq!(range.named("step"), Some(&AttrArg::Int(5)));

    // A list keeps its element type, here a struct with its fields.
    let TypeSig::List(item) = &fields[1].ty else {
        panic!("{:?}", fields[1].ty);
    };
    let TypeSig::Struct {
        fields: item_fields,
        ..
    } = &**item
    else {
        panic!("{item:?}");
    };
    assert_eq!(
        item_fields[1].ty,
        TypeSig::Int {
            name: "u8",
            min: 0,
            max: 255
        }
    );

    // Enums list their variants, marking which carry data.
    let TypeSig::Enum { variants, .. } = &fields[2].ty else {
        panic!("{:?}", fields[2].ty);
    };
    let variants: Vec<_> = variants.iter().map(|v| (v.name.as_str(), v.unit)).collect();
    assert_eq!(variants, [("Hex", true), ("Text", true), ("Rgb", false)]);
}

#[test]
fn signature_stops_at_recursive_structs() {
    let sig = signature(
        "struct Node { value: i64, children: [Node] }
        fn walk(node: Node) {}",
        "walk",
    );
    let crate::TypeSig::Struct { fields, .. } = &sig.params[0].ty else {
        panic!();
    };
    assert!(matches!(
        &fields[1].ty,
        crate::TypeSig::List(inner) if matches!(**inner, crate::TypeSig::Recursive { .. })
    ));
    assert_eq!(sig.ret, crate::TypeSig::Unit);
}
