use super::{resolve_files, resolve_src};

#[test]
fn params_and_locals() {
    let resolved = resolve_src("fn f(a: u32) -> u32 {\n    let b = a;\n    b\n}");
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of_nth("a", 1), "local a at main.xur:1:6");
    assert_eq!(resolved.res_of_nth("b", 1), "local b at main.xur:2:9");
    assert_eq!(resolved.res_of("u32"), "builtin type u32");
}

#[test]
fn shadowing() {
    let resolved = resolve_src("fn f() {\n    let x = 1;\n    let x = x;\n    x\n}");
    resolved.assert_no_errors();
    // Occurrences in source order: binding, binding, initializer, tail.
    // The initializer sees the first `x`; the tail sees the second.
    assert_eq!(resolved.res_of_nth("x", 2), "local x at main.xur:2:9");
    assert_eq!(resolved.res_of_nth("x", 3), "local x at main.xur:3:9");
}

#[test]
fn locals_are_scoped_to_their_block() {
    assert_eq!(
        resolve_src("fn f() { { let x = 1; } x }").errors,
        ["cannot find value `x` in this scope"]
    );
}

#[test]
fn nested_functions_cannot_see_outer_locals() {
    assert_eq!(
        resolve_src("fn f() { let x = 1; fn g() { x } }").errors,
        ["cannot find value `x` in this scope"]
    );
}

#[test]
fn block_items_are_visible_throughout_the_block() {
    let resolved = resolve_src("fn f() { g(); fn g() { h() } fn h() {} }");
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of("g"), "function g");
}

#[test]
fn closures_capture_enclosing_locals() {
    let resolved = resolve_src("fn f() { let y = 1; let add = |x: u32| x + y; add(2) }");
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of_nth("y", 1), "local y at main.xur:1:14");
    assert_eq!(resolved.res_of_nth("x", 1), "local x at main.xur:1:32");
}

#[test]
fn loop_and_arm_bindings() {
    let resolved = resolve_src(
        "fn f(r: Result<u32, u32>) {\n    for i in 0..3 { i; }\n    match r { Ok(v) => v, Err(_) => 0 }\n}",
    );
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of_nth("i", 1), "local i at main.xur:2:9");
    assert_eq!(resolved.res_of("Ok"), "variant Result::Ok");
    assert_eq!(resolved.res_of_nth("v", 1), "local v at main.xur:3:18");
    assert_eq!(resolved.res_of("Result<u32, u32>"), "enum Result");
}

#[test]
fn identifier_patterns_match_unit_variants_or_bind() {
    let resolved = resolve_src("fn f(o: Option<u32>) { match o { None => 0, x => 1 } }");
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of("None"), "variant Option::None");
    assert_eq!(resolved.res_of_nth("x", 0), "local x at main.xur:1:45");
}

#[test]
fn generics() {
    let resolved = resolve_src("fn id<T>(x: T) -> T { x }\nstruct Wrapper<T> { inner: T }");
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of("T"), "type parameter id::T");
    assert_eq!(resolved.res_of_nth("T", 2), "type parameter Wrapper::T");
}

#[test]
fn turbofish_types_are_resolved() {
    let resolved = resolve_src("struct S;\nfn f() { std::any::type_name::<S>(); }");
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of("S"), "struct S");
}

#[test]
fn unknown_names() {
    assert_eq!(
        resolve_src("fn f(x: Q) { y }").errors,
        [
            "cannot find type `Q` in this scope",
            "cannot find value `y` in this scope"
        ]
    );
    assert_eq!(
        resolve_src("fn f() { std::io::nope() }").errors,
        ["cannot find value `nope` in module `std::io`"]
    );
}

#[test]
fn locals_are_not_modules() {
    assert_eq!(
        resolve_src("fn f(x: u32) { x::y }").errors,
        ["failed to resolve: `x` is a local variable, not a module"]
    );
}

#[test]
fn modules_are_values() {
    let resolved = resolve_src("fn main() {\n    let io = std::io;\n    io::println(\"hi\");\n}");
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of("std::io"), "module std::io");
    assert_eq!(
        resolved.res_of("io::println"),
        "native function std::io::println"
    );
}

#[test]
fn paths_into_imported_modules() {
    let resolved = resolve_files(&[
        (
            "main.xur",
            "const shapes = std::import(\"shapes.xur\");\nfn f() { shapes::area(); shapes::helper(); shapes.area(); }",
        ),
        ("shapes.xur", "pub fn area() {}\nfn helper() {}"),
    ]);
    assert_eq!(resolved.errors, ["function `helper` is private"]);
    assert_eq!(resolved.res_of("shapes::area"), "function shapes::area");
    // `shapes.area()` is a method call on a module value: only `shapes` is a
    // name; `area` is a member, resolved later.
    assert_eq!(resolved.res_of("shapes"), "module shapes");
}

#[test]
fn duplicate_bindings_in_a_pattern() {
    assert_eq!(
        resolve_src("fn f(t: (u32, u32)) { let (a, a) = t; }").errors,
        ["identifier `a` is bound more than once in the same pattern"]
    );
}

#[test]
fn imports_are_ordinary_calls() {
    let resolved = resolve_files(&[
        (
            "main.xur",
            "fn load(path: str) {\n    let mods = [std::import(path), std::import(\"shapes.xur\")];\n    mods[0].area();\n}",
        ),
        ("shapes.xur", "pub fn area() {}"),
    ]);
    resolved.assert_no_errors();
    assert_eq!(
        resolved.res_of("std::import"),
        "native function std::import"
    );
    assert_eq!(resolved.res_of_nth("mods", 1), "local mods at main.xur:2:9");
}

#[test]
fn a_local_initialised_with_a_literal_import_prefixes_paths() {
    let resolved = resolve_files(&[
        (
            "main.xur",
            "fn f() {\n    let shapes = std::import(\"shapes.xur\");\n    shapes::area();\n}",
        ),
        ("shapes.xur", "pub fn area() {}"),
    ]);
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of("shapes::area"), "function shapes::area");
}

#[test]
fn use_only_at_top_level() {
    assert_eq!(
        resolve_src("fn f() { use std::io; }").errors,
        ["`use` is only allowed at the top level of a module"]
    );
}

#[test]
fn examples_resolve_cleanly() {
    resolve_files(&[
        (
            "main.xur",
            include_str!("../../../../example/lang/main.xur"),
        ),
        (
            "math.xur",
            include_str!("../../../../example/lang/math.xur"),
        ),
    ])
    .assert_no_errors();
}

#[test]
fn native_types_and_their_functions() {
    let resolved = resolve_src(
        "use geo::Point;\nfn f(p: Point) -> f64 { let q = geo::Point::new(1.0, 2.0); Point::norm(q) }",
    );
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of("Point"), "native type geo::Point");
    assert_eq!(
        resolved.res_of("geo::Point::new"),
        "native function geo::Point::new"
    );
    assert_eq!(
        resolved.res_of("Point::norm"),
        "native function geo::Point::norm"
    );
}

#[test]
fn native_enum_variants_are_values_and_types() {
    let resolved = resolve_src(
        "use geo::Machine;\n\
         fn f(m: Machine) {\n\
             Machine::Amd64; Machine::Other(1); Machine::Named { x: 1 };\n\
             match m { Machine::Amd64 => 1, Machine::Other(n) => n, Machine::Named { x } => x, }\n\
         }",
    );
    resolved.assert_no_errors();
    assert_eq!(
        resolved.res_of("Machine::Amd64"),
        "variant geo::Machine::Amd64"
    );
    assert_eq!(
        resolved.res_of("Machine::Named"),
        "variant geo::Machine::Named"
    );
    assert_eq!(
        resolved.res_of("Machine::Other"),
        "variant geo::Machine::Other"
    );
}

#[test]
fn grouped_imports_import_each_path() {
    let resolved = resolve_src(
        "use std::{io, any::type_name};\nfn f() { io::println(\"\"); type_name::<i32>(); }",
    );
    resolved.assert_no_errors();
    assert_eq!(
        resolved.res_of("io::println"),
        "native function std::io::println"
    );
    assert_eq!(
        resolved.res_of("type_name::<i32>"),
        "native function std::any::type_name"
    );
}

#[test]
fn shadowing_builtin_type_is_an_error() {
    assert_eq!(
        resolve_src("fn f() { let bytes = 1; }").errors,
        ["`bytes` is a builtin type and cannot be used as a variable name"]
    );
    assert_eq!(
        resolve_src("fn f() { let str = 1; }").errors,
        ["`str` is a builtin type and cannot be used as a variable name"]
    );
}

#[test]
fn non_builtin_names_are_fine() {
    resolve_src("fn f() { let data = 1; }").assert_no_errors();
}

#[test]
fn binding_positions_always_bind_even_when_a_constant_has_the_name() {
    let resolved = resolve_src(
        "const limit: u32 = 10;
struct Marker;
fn f(limit: u32, Marker: u32) -> u32 {
    let None = limit;
    for Marker in 0..3 { Marker; }
    let g = |limit: u32| limit;
    let (None, limit) = (1, 2);
    limit
}",
    );
    resolved.assert_no_errors();
    // Uses of `limit`, the constant's own declaration aside: the parameter,
    // the `let None` initialiser, the closure's parameter and body, the
    // tuple pattern and the tail.
    assert_eq!(
        resolved.res_of_nth("limit", 0),
        "local limit at main.xur:3:6"
    );
    assert_eq!(
        resolved.res_of_nth("limit", 1),
        "local limit at main.xur:3:6"
    );
    assert_eq!(
        resolved.res_of_nth("limit", 3),
        "local limit at main.xur:6:14"
    );
    assert_eq!(
        resolved.res_of_nth("limit", 5),
        "local limit at main.xur:7:16"
    );
    assert_eq!(resolved.res_of_nth("None", 0), "local None at main.xur:4:9");
    assert_eq!(
        resolved.res_of_nth("Marker", 0),
        "local Marker at main.xur:3:18"
    );
    assert_eq!(
        resolved.res_of_nth("Marker", 2),
        "local Marker at main.xur:5:9"
    );
}

#[test]
fn refutable_positions_match_constants_and_unit_variants() {
    let resolved = resolve_src(
        "const limit: u32 = 10;
fn f(x: u32, o: Option<u32>) -> bool {
    match x { limit => true, other => false };
    match o { None => true, Some(None) => false, Some(v) => false };
    o is None
}",
    );
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of_nth("limit", 0), "constant limit");
    assert_eq!(resolved.res_of("other"), "local other at main.xur:3:30");
    assert_eq!(resolved.res_of_nth("None", 0), "variant Option::None");
    assert_eq!(resolved.res_of_nth("None", 2), "variant Option::None");
}

#[test]
fn is_patterns_each_bind_their_own_names() {
    let resolved = resolve_src(
        "fn f(a: Option<u32>, b: Option<u32>) -> u32 {
    if a is Some(v) && v > 1 { v; }
    if b is Some(v) { v; }
    if a is Some(x) && b is Some(y) { return x + y; }
    while a is Some(w) { w; }
    0
}",
    );
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of_nth("v", 2), "local v at main.xur:2:18");
    assert_eq!(resolved.res_of_nth("v", 4), "local v at main.xur:3:18");
}

#[test]
fn is_bindings_end_with_their_condition_or_statement() {
    assert_eq!(
        resolve_src("fn f(a: Option<u32>) -> u32 { if a is Some(v) { } v }").errors,
        ["cannot find value `v` in this scope"]
    );
    assert_eq!(
        resolve_src("fn f(a: Option<u32>) -> u32 { if a is Some(v) { 1 } else { v } }").errors,
        ["cannot find value `v` in this scope"]
    );
    assert_eq!(
        resolve_src("fn f(a: Option<u32>) -> u32 { let ok = a is Some(v); v }").errors,
        ["cannot find value `v` in this scope"]
    );
    assert_eq!(
        resolve_src("fn f(a: Option<u32>) { a is Some(v) && v > 1; v; }").errors,
        ["cannot find value `v` in this scope"]
    );
}

#[test]
fn a_name_bound_twice_by_one_is_pattern_is_rejected() {
    assert_eq!(
        resolve_src("fn f(a: (u32, u32)) -> bool { a is (x, x) }").errors,
        ["identifier `x` is bound more than once in the same pattern"]
    );
}

#[test]
fn a_parameter_name_is_used_once_in_a_parameter_list() {
    let twice = "identifier `a` is bound more than once in the same parameter list";
    assert_eq!(resolve_src("fn f(a: i64, a: i64) {}").errors, [twice]);
    assert_eq!(
        resolve_src("fn f(a: i64, (b, a): (i64, i64)) {}").errors,
        [twice]
    );
    assert_eq!(resolve_src("fn f() { let g = |a, a| a; }").errors, [twice]);
    // Separate lists, and a closure inside a function, may reuse names.
    resolve_src("fn f(a: i64) { let g = |a| a; let h = |a| a; }\nfn k(a: i64) {}")
        .assert_no_errors();
    assert_eq!(
        resolve_src("fn f() { let (a, a) = (1, 2); }").errors,
        ["identifier `a` is bound more than once in the same pattern"]
    );
}

#[test]
fn defaults_of_function_and_impl_type_parameters_are_resolved() {
    let missing = "cannot find type `Nope` in this scope";
    assert_eq!(resolve_src("fn f<T = Nope>(x: T) {}").errors, [missing]);
    assert_eq!(
        resolve_src("struct S<T> { x: T }\nimpl<T = Nope> S<T> { fn f(self) {} }").errors,
        [missing]
    );
    assert_eq!(resolve_src("struct S<T = Nope> { x: T }").errors, [missing]);
    let resolved = resolve_src("struct Known;\nfn f<T = Known, U = T>(x: T, y: U) {}");
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of_nth("Known", 0), "struct Known");
    assert_eq!(resolved.res_of_nth("T", 0), "type parameter f::T");
}

#[test]
fn a_module_is_not_a_type() {
    assert_eq!(
        resolve_src("fn f(x: std::io) {}").errors,
        ["expected a type, found the module `std::io`"]
    );
    assert_eq!(
        resolve_files(&[
            (
                "main.xur",
                "const shapes = std::import(\"shapes.xur\");\nfn f() { let x: shapes = 1; }"
            ),
            ("shapes.xur", "pub struct Circle;"),
        ])
        .errors,
        ["expected a type, found the module `shapes`"]
    );
    // A module named like a builtin type leaves the builtin a type.
    resolve_files(&[
        (
            "main.xur",
            "const bytes = std::import(\"shapes.xur\");\nfn f(x: bytes) {}",
        ),
        ("shapes.xur", "pub struct Circle;"),
    ])
    .assert_no_errors();
}

#[test]
fn the_name_at_a_position_is_found_without_the_syntax_tree() {
    let src = "struct Pair<T> { a: T }\nfn f(total: i64) -> Pair<Option<i64>> { let x = total; Pair { a: Some(x) } }";
    let resolved = resolve_files(&[
        ("main.xur", src),
        ("other.xur", "pub fn g(v: i64) -> i64 { v }"),
    ]);
    resolved.assert_no_errors();
    let mut program = resolved.program;
    let start = program.krate.module(program.krate.root).ast.span.start;
    let describe = |program: &crate::Program, offset: usize| -> Option<String> {
        let resolutions = program.resolutions();
        let name = resolutions.name_at(offset)?;
        let text = program.krate.source_map.slice(name.span).to_owned();
        let res = resolutions.res.get(&name.id).copied()?;
        let meaning = resolutions.describe(res, &program.krate.source_map)?;
        Some(format!("{text} = {meaning}"))
    };
    let at = |program: &crate::Program, needle: &str, within: usize| {
        describe(program, start + src.find(needle).unwrap() + within)
    };
    // The innermost of nested paths, at its start, inside it and at its end.
    assert_eq!(
        at(&program, "Option<i64>>", 0).as_deref(),
        Some("Option<i64> = enum Option")
    );
    assert_eq!(
        at(&program, "i64>>", 1).as_deref(),
        Some("i64 = builtin type i64")
    );
    assert_eq!(
        at(&program, "i64>>", 3).as_deref(),
        Some("i64 = builtin type i64")
    );
    assert_eq!(
        at(&program, "Pair<Option", 2).as_deref(),
        Some("Pair<Option<i64>> = struct Pair")
    );
    // A binding and a use of it.
    assert_eq!(
        at(&program, "total: i64", 5).as_deref(),
        Some("total = local total at main.xur:2:6")
    );
    assert_eq!(
        at(&program, "total;", 0).as_deref(),
        Some("total = local total at main.xur:2:6")
    );
    // Keywords, punctuation and the gap between files are no name.
    assert_eq!(at(&program, "fn f", 0), None);
    assert_eq!(at(&program, " { let x", 1), None);
    assert_eq!(program.resolutions().name_at(usize::MAX), None);

    // Names of modules loaded later are found too.
    let import = program.import(std::path::Path::new("other.xur")).unwrap();
    let other = program.krate.module(import.module).ast.span.start;
    assert_eq!(
        describe(&program, other + "pub fn g(v: i64) -> i64 { ".len()).as_deref(),
        Some("v = local v at other.xur:1:10")
    );
    assert_eq!(
        at(&program, "total;", 0).as_deref(),
        Some("total = local total at main.xur:2:6")
    );
}
