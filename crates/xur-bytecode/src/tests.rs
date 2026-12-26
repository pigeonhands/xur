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
    let root = resolutions.module_def(program.krate.root);
    let Some(Res::Def(DefKind::Fn, def)) =
        resolutions.lookup(root, Namespace::Value, Symbol::intern(name))
    else {
        panic!("no function `{name}`");
    };
    let items = ItemIndex::new(&program);
    let function = lower(&program, &items, def).expect("a function").0;
    display_function(&function, resolutions)
}

/// Lowers function `name` in `src` to its bytecode `Function`.
fn lower_fn(src: &str, name: &str) -> crate::ir::Function {
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(xur_std::registry()),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let resolutions = program.resolutions();
    let root = resolutions.module_def(program.krate.root);
    let Some(Res::Def(DefKind::Fn, def)) =
        resolutions.lookup(root, Namespace::Value, Symbol::intern(name))
    else {
        panic!("no function `{name}`");
    };
    let items = ItemIndex::new(&program);
    lower(&program, &items, def).expect("a function").0
}

/// Lowers the method `ty::name` (a function in an `impl` of the root-level `ty`).
fn lower_method(src: &str, ty: &str, name: &str) -> crate::ir::Function {
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(xur_std::registry()),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let resolutions = program.resolutions();
    let root = resolutions.module_def(program.krate.root);
    let Some(Res::Def(DefKind::Struct | DefKind::Enum, ty_def)) =
        resolutions.lookup(root, Namespace::Type, Symbol::intern(ty))
    else {
        panic!("no type `{ty}`");
    };
    let Some(Res::Def(DefKind::Fn, def)) = resolutions.assoc_fn(ty_def, Symbol::intern(name))
    else {
        panic!("no method `{ty}::{name}`");
    };
    let items = ItemIndex::new(&program);
    lower(&program, &items, def).expect("a function").0
}

#[test]
fn a_bare_self_param_has_the_impl_type() {
    use xur_resolve::RtType;

    let src = "struct S { x: i64 }\n\
               impl S { fn get(self) -> i64 { self.x } }\n\
               fn main() {}";
    let function = lower_method(src, "S", "get");
    assert!(
        matches!(&function.param_types[0], Some(RtType::Adt { name, .. }) if name == "S"),
        "{:?}",
        function.param_types
    );
}

#[test]
fn turbofish_carries_structured_function_type() {
    use crate::ir::{InstKind, TypeArg};
    use xur_resolve::RtType;

    // A turbofish `fn(..) -> ..` type argument must reach native code with its
    // structure intact, not flattened to just the display string.
    let function = lower_fn("fn f() { std::any::type_name::<fn(i32) -> str>(); }", "f");
    let type_args = function
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .find_map(|inst| match &inst.kind {
            InstKind::Call { type_args, .. } | InstKind::CallStatic { type_args, .. }
                if !type_args.is_empty() =>
            {
                Some(type_args.clone())
            }
            _ => None,
        })
        .expect("a call carrying a type argument");

    let TypeArg::Named { name, ty, .. } = &type_args[0] else {
        panic!("expected a named type argument, got {:?}", type_args[0]);
    };
    // The display string still works for existing consumers…
    assert_eq!(name, "fn(i32) -> str");
    // …and the structured type is now carried through as well.
    let RtType::Fn { params, ret } = ty else {
        panic!("expected a structured fn type, got {ty:?}");
    };
    assert_eq!(params.len(), 1);
    assert!(matches!(params[0], RtType::Prim(_)));
    assert!(matches!(**ret, RtType::Prim(_)));
}

#[test]
fn method_turbofish_carries_structured_type() {
    use crate::ir::{InstKind, TypeArg};
    use xur_resolve::RtType;

    // A turbofish on a *method* (`x.m::<fn(..) -> ..>()`) must reach the
    // `MethodCall` with its structure intact, so a native method can read it via
    // `Context::type_args()` — the same guarantee free/associated calls have.
    let function = lower_fn("fn f(x: str) { x.parse::<fn(i32) -> str>(); }", "f");
    let type_args = function
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .find_map(|inst| match &inst.kind {
            InstKind::MethodCall { type_args, .. } if !type_args.is_empty() => {
                Some(type_args.clone())
            }
            _ => None,
        })
        .expect("a method call carrying a type argument");

    let TypeArg::Named { ty, .. } = &type_args[0] else {
        panic!("expected a named type argument, got {:?}", type_args[0]);
    };
    let RtType::Fn { params, ret } = ty else {
        panic!("expected a structured fn type, got {ty:?}");
    };
    assert_eq!(params.len(), 1);
    assert!(matches!(params[0], RtType::Prim(_)));
    assert!(matches!(**ret, RtType::Prim(_)));
}

#[test]
fn turbofish_on_associated_call_carries_type_args_either_way() {
    use crate::ir::{InstKind, TypeArg};

    // An associated call's turbofish must reach the call's `type_args` whether
    // it is written on the function (`Type::f::<T>()`) or, Rust-style, on the
    // type (`Type::<T>::f()`) — so a native associated function reads it via
    // `Context::type_args()`. This is what mono-unity's `Field::<f32>::new` and
    // the `Field::new::<f32>` spelling both rely on; `Cell` is the std analogue.
    let first_type_arg = |src: &str| {
        lower_fn(src, "f")
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find_map(|inst| match &inst.kind {
                InstKind::Call { type_args, .. } | InstKind::CallStatic { type_args, .. }
                    if !type_args.is_empty() =>
                {
                    Some(type_args.clone())
                }
                _ => None,
            })
            .map(|args| match &args[0] {
                TypeArg::Named { name, .. } => name.clone(),
                other => panic!("expected a named type argument, got {other:?}"),
            })
    };

    // Turbofish on the type (the form `Field::<f32>::new` uses).
    assert_eq!(
        first_type_arg("fn f() { std::cell::Cell::<bool>::new(true); }").as_deref(),
        Some("bool"),
    );
    // Turbofish on the function still works unchanged.
    assert_eq!(
        first_type_arg("fn f() { std::cell::Cell::new::<bool>(true); }").as_deref(),
        Some("bool"),
    );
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
    check r0: Option<i64>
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
    check r0: Result<i64, i64>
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
    check r6: Result<i64, i64>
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
    check r0: [i64]
    r1 = 0
    r2 = r1
    r3 = iter r0
    goto bb1
  bb1:
    r4 = next r3 ? bb2 : bb3
  bb2:
    r5 = ()
    r6 = r2 + r4
    assign r2 = r6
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
    use crate::TypeSig;
    let sig = signature(
        "use std::cell;
        enum Mode { Hex, Text, Rgb(u8, u8, u8) }
        struct Item { name: str, age: u8 }
        struct Opts {
            level: cell::Cell<u8>,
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

    // A native type keeps its type argument.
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
fn signature_has_each_variants_fields() {
    use crate::TypeSig;
    let sig = signature(
        "enum Shape { Empty, Circle(f64), Rect { w: f64, h: u8 } }
        enum Expr { Num(i64), Add(Expr, Expr) }
        fn draw(shape: Shape, expr: Expr) {}",
        "draw",
    );
    let TypeSig::Enum { variants, .. } = &sig.params[0].ty else {
        panic!("{:?}", sig.params[0].ty);
    };
    let fields: Vec<Vec<(&str, &TypeSig)>> = variants
        .iter()
        .map(|v| v.fields.iter().map(|f| (f.name.as_str(), &f.ty)).collect())
        .collect();
    assert!(fields[0].is_empty() && variants[0].unit);
    assert_eq!(fields[1], [("0", &TypeSig::Float { name: "f64" })]);
    assert_eq!(fields[2][0], ("w", &TypeSig::Float { name: "f64" }));
    assert!(matches!(
        fields[2][1],
        ("h", TypeSig::Int { name: "u8", .. })
    ));

    // An enum inside itself stops there.
    let TypeSig::Enum { variants, .. } = &sig.params[1].ty else {
        panic!("{:?}", sig.params[1].ty);
    };
    assert!(
        matches!(&variants[1].fields[0].ty, TypeSig::Recursive { name, .. } if name.ends_with("Expr"))
    );
}

#[test]
fn signature_has_variant_and_field_docs() {
    let sig = signature(
        "struct Opts {
            /// How many, at most.
            #[range(0, 10)]
            count: u8,
            plain: str,
        }
        enum Shape {
            /// Nothing at all.
            Empty,
            /// A circle,
            /// by its radius.
            Circle(f64),
            Rect {
                /// Its width.
                w: f64,
                h: f64,
            },
        }
        enum Inline { A, B }
        fn draw(opts: Opts, shape: Shape, inline: Inline) {}",
        "draw",
    );
    let crate::TypeSig::Struct { fields, .. } = &sig.params[0].ty else {
        panic!()
    };
    assert_eq!(fields[0].doc.as_deref(), Some("How many, at most."));
    assert_eq!(fields[1].doc, None);
    let crate::TypeSig::Enum { variants, .. } = &sig.params[1].ty else {
        panic!()
    };
    let docs: Vec<_> = variants.iter().map(|v| v.doc.as_deref()).collect();
    assert_eq!(
        docs,
        [
            Some("Nothing at all."),
            Some("A circle, by its radius."),
            None
        ]
    );
    assert_eq!(variants[2].fields[0].doc.as_deref(), Some("Its width."));
    assert_eq!(variants[2].fields[1].doc, None);
    // On one line with others, a variant has no doc.
    let crate::TypeSig::Enum { variants, .. } = &sig.params[2].ty else {
        panic!()
    };
    assert!(variants.iter().all(|v| v.doc.is_none()));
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

#[test]
fn def_ref_round_trips_through_the_abi_encoding() {
    use crate::ir::DefRef;
    use xur_resolve::{DefId, NativeFnId};

    let def = DefId::from_u32(7);
    for def_ref in [
        DefRef::Fn(def),
        DefRef::Ctor(def),
        DefRef::Const(def),
        DefRef::Module(def),
        DefRef::Native(NativeFnId(7)),
    ] {
        let (kind, id) = def_ref.to_abi();
        assert_eq!(DefRef::from_abi(kind, id), Some(def_ref));
    }
    assert_eq!(DefRef::from_abi(99, 0), None);
}

fn count(function: &crate::ir::Function, is: impl Fn(&crate::ir::InstKind) -> bool) -> usize {
    function
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .filter(|inst| is(&inst.kind))
        .count()
}

fn is_copy(kind: &crate::ir::InstKind) -> bool {
    matches!(kind, crate::ir::InstKind::Copy { .. })
}

#[test]
fn a_result_is_written_straight_into_its_variable() {
    let mut function = lower_fn("fn f(a: i64, b: i64) -> i64 { let x = a + b; x * 2 }", "f");
    assert!(
        count(&function, is_copy) > 0,
        "lowering copies the sum into `x`"
    );
    crate::fold_copies(&mut function);
    assert_eq!(count(&function, is_copy), 0);
}

#[test]
fn an_assignment_reading_its_own_variable_folds() {
    let mut function = lower_fn(
        "fn f() -> i64 { let s = 0; let i = 0; while i < 5 { s = s + i; i = i + 1; } s }",
        "f",
    );
    crate::fold_copies(&mut function);
    // `s = s + i` writes the sum into `s`'s own register.
    let self_updates = count(
        &function,
        |kind| matches!(kind, crate::ir::InstKind::Binary { dst, lhs, .. } if dst == lhs),
    );
    assert_eq!(self_updates, 2, "both `s = s + i` and `i = i + 1`");
}

/// How many assignments of `source`'s `f`, its closures not counted, compare
/// the value with the one the variable holds.
fn checked_assignments(source: &str) -> usize {
    let mut function = lower_fn(source, "f");
    crate::fold_copies(&mut function);
    count(&function, |kind| {
        matches!(
            kind,
            crate::ir::InstKind::Assign { .. } | crate::ir::InstKind::AssignBinary { .. }
        )
    })
}

#[test]
fn an_assignment_of_a_value_known_to_be_of_the_type_is_not_checked() {
    for body in [
        "let s = 0; let i = 0; while i < 5 { s = s + i; i += 1; }",
        "let i = 0; let set = || { i = 2; }; i = 1;",
        "let s = \"a\"; let last = \"\"; last = s; last = last + s; last += \"b\";",
        "let on = false; on = !on; on = 1 < 2; on = on && true;",
    ] {
        assert_eq!(
            checked_assignments(&format!("fn f() {{ {body} }}")),
            0,
            "{body}"
        );
    }
}

#[test]
fn an_assignment_of_a_value_that_may_be_of_another_type_is_checked() {
    for (body, checked) in [
        // A typed integer gives the variable its type.
        ("let i = 0; i = n; i = i + 1;", 2),
        // One that counts with it is no longer untyped either.
        ("let i = 0; let s = 0; s = s + i; i = n;", 2),
        ("let i = 0; let set = || { i = n; }; i = 1;", 1),
        ("let i = 0; i = 18446744073709551615;", 1),
        // `unset` holds `()`.
        ("let unset: str; let s = \"a\"; s = unset;", 1),
        ("let s = \"a\"; s = v;", 1),
        ("let on = true; on = v;", 1),
        ("let on = true; on = on && v;", 1),
    ] {
        let source = format!("fn f(n: u8, v: _) {{ {body} }}");
        assert_eq!(checked_assignments(&source), checked, "{body}");
    }
}

#[test]
fn the_copy_of_a_cast_stays() {
    // `as` lowers as a copy then a coercion; the copy marks the cast.
    let mut function = lower_fn("fn f() -> u64 { let x = 1 as u64; x }", "f");
    crate::fold_copies(&mut function);
    let casts = count(&function, |kind| {
        matches!(kind, crate::ir::InstKind::CheckType { coerce: true, .. })
    });
    assert_eq!(casts, 1);
    assert!(count(&function, is_copy) >= 1, "the cast's copy stays");
}

#[test]
fn unread_unit_results_are_dropped_but_a_returned_one_stays() {
    let mut function = lower_fn("fn g() {} fn f() { g(); g(); g(); }", "f");
    let is_unit = |kind: &crate::ir::InstKind| {
        matches!(
            kind,
            crate::ir::InstKind::Const {
                value: crate::ir::Constant::Unit,
                ..
            }
        )
    };
    crate::fold_copies(&mut function);
    let returned = function
        .blocks
        .iter()
        .filter(|block| matches!(block.term, crate::ir::Terminator::Return(_)))
        .count();
    assert!(
        count(&function, is_unit) <= returned,
        "only a returned `()` is kept"
    );
}

/// The type arguments of each static call in `function`, in order.
fn static_call_type_args(function: &crate::ir::Function) -> Vec<usize> {
    function
        .blocks
        .iter()
        .flat_map(|block| &block.insts)
        .filter_map(|inst| match &inst.kind {
            crate::ir::InstKind::CallStatic { type_args, .. } => Some(type_args.len()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_typed_let_hints_only_a_callee_that_takes_type_arguments() {
    let src = "
        struct Config { port: i64 }
        fn plain() -> Config { Config { port: 1 } }
        fn generic<T>() -> T { T::new() }
        fn main() {
            let a: Config = plain();
            let b: Config = generic();
        }";
    assert_eq!(static_call_type_args(&lower_fn(src, "main")), [0, 1]);
}

#[test]
fn a_typed_let_hints_its_initialiser_not_a_call_inside_it() {
    let src = "
        struct Config { port: i64 }
        struct Holder { config: Config }
        fn generic<T>() -> T { T::new() }
        fn main() {
            let direct: Config = (generic());
            let field: Config = generic().config;
            let built: Holder = Holder { config: generic() };
        }";
    assert_eq!(static_call_type_args(&lower_fn(src, "main")), [1, 0, 0]);
}

mod diagnostics;
mod extract_loop;
mod hoist;
