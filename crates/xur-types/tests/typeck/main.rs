use std::path::Path;
use std::sync::Arc;

use xur_resolve::{ItemIndex, Program};
use xur_span::MemoryFileLoader;

mod builtin_type_names;
mod native_type_names;
mod typed_lists;
mod use_files;

use xur_types::{DisplayCx, Options, TypeckResults, check_program, check_program_with};

struct Checked {
    program: Program,
    registry: Arc<xur_runtime::Registry>,
    results: TypeckResults,
}

fn check(src: &str) -> Checked {
    check_with(src, Options::default())
}

fn check_with(src: &str, options: Options) -> Checked {
    check_files(&[("/main.xur", src)], options)
}

/// Checks the program made of `files`, whose root is `/main.xur`.
fn check_files(files: &[(&str, &str)], options: Options) -> Checked {
    let loader = Box::new(MemoryFileLoader::new(files.iter().copied()));
    let registry = Arc::new(xur_std::registry());
    let natives = Box::new(Arc::clone(&registry));
    let (program, diags) = Program::load(
        Path::new("/main.xur"),
        loader,
        natives,
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| d.level == xur_errors::Level::Error)
        .map(|d| d.message.clone())
        .collect();
    assert!(errors.is_empty(), "the test program has errors: {errors:?}");
    let items = ItemIndex::new(&program);
    let results = check_program_with(&program, &items, &registry, options);
    Checked {
        program,
        registry,
        results,
    }
}

impl Checked {
    /// The type of the variable `name` (bound once in the program).
    fn var(&self, name: &str) -> String {
        let ty = self
            .results
            .pat_ty(self.var_id(name))
            .unwrap_or_else(|| panic!("no type for `{name}`"));
        let cx = DisplayCx {
            resolutions: self.program.resolutions(),
            natives: &self.registry,
        };
        ty.display(&cx).to_string()
    }

    /// The pattern that binds the variable `name` (bound once in the
    /// program).
    fn var_id(&self, name: &str) -> xur_ast::NodeId {
        let resolutions = self.program.resolutions();
        let main = self
            .program
            .krate
            .source_map
            .files()
            .iter()
            .find(|f| f.name == "/main.xur")
            .expect("the main file");
        let in_main = |span: xur_span::Span| span.start >= main.start && span.start < main.end();
        let mut ids: Vec<_> = resolutions
            .local_bindings()
            .filter(|(_, ident)| ident.name.as_str() == name && in_main(ident.span))
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids.len(), 1, "`{name}` should be bound exactly once");
        ids.remove(0)
    }
}

#[track_caller]
fn assert_vars(src: &str, expected: &[(&str, &str)]) {
    let checked = check(src);
    for (name, ty) in expected {
        assert_eq!(checked.var(name), *ty, "type of `{name}`");
    }
}

#[test]
fn literals_and_annotations() {
    assert_vars(
        "fn main() { let a = 1; let b = 1.5; let c = \"s\"; let d = true; let e: u8 = 3; let f = b\"x\"; }",
        &[
            ("a", "i64"),
            ("b", "f64"),
            ("c", "str"),
            ("d", "bool"),
            ("e", "u8"),
            ("f", "bytes"),
        ],
    );
}

#[test]
fn int_literal_takes_its_width_from_context() {
    assert_vars(
        "fn take(x: u16) {} fn main() { let n = 5; take(n); }",
        &[("n", "u16")],
    );
}

#[test]
fn int_literal_in_arithmetic_takes_the_other_operands_type() {
    assert_vars(
        "fn f(x: u8) { let y = x * 2; let z = 3 | x; let w = 1 + 2; }",
        &[("y", "u8"), ("z", "u8"), ("w", "i64")],
    );
}

#[test]
fn generic_prelude_methods_keep_type_arguments() {
    assert_vars(
        "fn main() {
            let o = Some(\"a\");
            let s = o.unwrap();
            let n = o.unwrap().len();
            let r: Result<i64> = Ok(1);
            let v = r.unwrap_or(0);
            let opt = r.ok();
        }",
        &[
            ("o", "Option<str>"),
            ("s", "str"),
            ("n", "i64"),
            ("r", "Result<i64, str>"),
            ("v", "i64"),
            ("opt", "Option<i64>"),
        ],
    );
}

#[test]
fn closure_parameters_come_from_the_callee() {
    assert_vars(
        "fn main() {
            let o = Some(\"abc\");
            let lens = o.map(|text| text.len());
            let xs = [1, 2, 3];
            let doubled = xs.map(|x| x * 2);
            let strs = xs.map(|y| \"s\");
        }",
        &[
            ("text", "str"),
            ("lens", "Option<i64>"),
            ("x", "i64"),
            ("doubled", "[i64]"),
            ("y", "i64"),
            ("strs", "[str]"),
        ],
    );
}

#[test]
fn fields_self_and_user_methods() {
    assert_vars(
        "struct Inner { name: str }
         struct Outer { inner: Inner, count: u32 }
         impl Outer {
             fn name_len(self) -> i64 { let me = self; me.inner.name.len() }
             fn first(self) -> Inner { self.inner }
         }
         fn main() {
             let o = Outer { inner: Inner { name: \"x\" }, count: 1 };
             let c = o.count;
             let nm = o.first().name;
             let l = o.name_len();
         }",
        &[
            ("me", "Outer"),
            ("o", "Outer"),
            ("c", "u32"),
            ("nm", "str"),
            ("l", "i64"),
        ],
    );
}

#[test]
fn parameters_are_typed_in_the_body() {
    assert_vars(
        "struct P { x: i64 }
         impl P { fn doubled(self) -> i64 { self.x * 2 } }
         fn f(p: P) { let d = p.doubled(); }",
        &[("d", "i64")],
    );
}

#[test]
fn generic_structs_substitute_fields() {
    assert_vars(
        "struct Pair<A, B> { a: A, b: B }
         fn main() {
             let p = Pair { a: 1, b: \"s\" };
             let a = p.a;
             let b = p.b;
         }",
        &[("p", "Pair<i64, str>"), ("a", "i64"), ("b", "str")],
    );
}

#[test]
fn match_and_destructuring_bind_payload_types() {
    assert_vars(
        "enum Shape { Circle(f64) Rect { w: i64, h: i64 } }
         fn parse() -> Result<Shape> { Ok(Shape::Circle(1.0)) }
         fn main() {
             match parse() {
                 Ok(shape) => match shape {
                     Shape::Circle(radius) => {}
                     Shape::Rect { w, h } => {}
                 },
                 Err(message) => {}
             }
             let (left, right) = (1, \"r\");
         }",
        &[
            ("shape", "Shape"),
            ("radius", "f64"),
            ("w", "i64"),
            ("message", "str"),
            ("left", "i64"),
            ("right", "str"),
        ],
    );
}

#[test]
fn try_unwraps_user_results() {
    assert_vars(
        "struct User { id: i64 }
         fn load() -> Result<User> { Ok(User { id: 1 }) }
         fn main() -> Result<()> {
             let user = load()?;
             let id = load()?.id;
             Ok(())
         }",
        &[("user", "User"), ("id", "i64")],
    );
}

#[test]
fn for_loops_bind_elements() {
    assert_vars(
        "struct Item { price: f64 }
         fn main() {
             let items = [Item { price: 1.0 }];
             for item in items { let p = item.price; }
             for i in 0..10 {}
             for ch in \"abc\" {}
             for byte in b\"ab\" {}
         }",
        &[
            ("item", "Item"),
            ("p", "f64"),
            ("i", "i64"),
            ("ch", "str"),
            ("byte", "u8"),
        ],
    );
}

#[test]
fn unwritten_return_types_are_inferred() {
    assert_vars(
        "fn five() { 5 }
         fn name() { \"n\" }
         fn main() { let a = five(); let b = name(); }",
        &[("a", "i64"), ("b", "str")],
    );
}

#[test]
fn recursion_without_a_return_type_does_not_hang() {
    assert_vars(
        "fn fact(n: i64) { if n == 0 { 1 } else { n * fact(n - 1) } }
         fn main() { let f = fact(5); }",
        &[("f", "i64")],
    );
}

#[test]
fn native_functions_and_chains() {
    assert_vars(
        "fn main() {
             let parts = \"a,b\".split(\",\");
             let first = parts.first();
             let upper = \"a\".to_upper();
             let xs = [3, 1];
             let n = xs.len();
             let popped = xs.pop();
         }",
        &[
            ("parts", "[str]"),
            ("first", "Option<str>"),
            ("upper", "str"),
            ("n", "i64"),
            ("popped", "Option<i64>"),
        ],
    );
}

#[test]
fn registered_native_types_have_methods() {
    assert_vars(
        "use std::http;
         fn main() -> Result<()> {
             let resp = http::get(\"https://example.com\")?;
             let code = resp.status();
             let body = resp.text();
             let header = resp.header(\"a\");
             let raw = resp.bytes();
             let builder = http::request(\"GET\", \"u\").timeout(5);
             let sent = builder.send()?.status_text();
             Ok(())
         }",
        &[
            ("resp", "Response"),
            ("code", "i64"),
            ("body", "str"),
            ("header", "Option<str>"),
            ("raw", "bytes"),
            ("builder", "RequestBuilder"),
            ("sent", "str"),
        ],
    );
}

#[test]
fn generic_functions_instantiate_per_call() {
    assert_vars(
        "fn id<T>(x: T) -> T { x }
         fn main() { let a = id(1); let b = id(\"s\"); }",
        &[("a", "i64"), ("b", "str")],
    );
}

/// The type errors in `results`, as `file:line:col: expected X, found Y`.
fn error_lines(
    program: &Program,
    registry: &xur_runtime::Registry,
    results: &TypeckResults,
) -> Vec<String> {
    let cx = DisplayCx {
        resolutions: program.resolutions(),
        natives: registry,
    };
    let source_map = &program.krate.source_map;
    results
        .errors
        .iter()
        .map(|error| {
            let file = source_map.lookup_file(error.span.start);
            let lc = file.line_col(error.span.start);
            let name = file.name.rsplit("example/").next().unwrap_or(&file.name);
            let message = error.kind.message(&cx);
            format!("{name}:{}:{}: {message}", lc.line, lc.col)
        })
        .collect()
}

fn collect_xur(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_xur(&path, out);
        } else if path.extension().is_some_and(|e| e == "xur") {
            out.push(path);
        }
    }
}

/// The type errors in a program, as `line:col: message`.
fn errors(src: &str) -> Vec<String> {
    errors_with(src, Options::default())
}

fn errors_with(src: &str, options: Options) -> Vec<String> {
    let checked = check_with(src, options);
    error_lines(&checked.program, &checked.registry, &checked.results)
        .into_iter()
        .map(|line| line.trim_start_matches("/main.xur:").to_owned())
        .collect()
}

#[track_caller]
fn assert_errors(src: &str, expected: &[&str]) {
    assert_eq!(errors(src), expected, "in:\n{src}");
}

#[test]
fn written_types_are_required() {
    assert_errors(
        "struct P { x: i64 }
fn takes(n: i64) {}
fn gives() -> str { 5 }
fn main() {
    let a: i64 = \"a\";
    takes(\"b\");
    let p = P { x: \"c\" };
    p.x = \"d\";
    let n: i64 = 1;
    n = \"e\";
}",
        &[
            "3:21: expected `str`, found `i64`",
            "5:18: expected `i64`, found `str`",
            "6:11: expected `i64`, found `str`",
            "7:20: expected `i64`, found `str`",
            "8:11: expected `i64`, found `str`",
            "10:9: expected `i64`, found `str`",
        ],
    );
}

#[test]
fn written_types_are_compared_deeply() {
    assert_errors(
        "fn main() { let xs: [i64] = [\"a\"]; let o: Option<str> = Some(1); }",
        &[
            "1:29: expected `[i64]`, found `[str]`",
            "1:57: expected `Option<str>`, found `Option<i64>`",
        ],
    );
}

#[test]
fn what_the_runtime_converts_is_not_an_error() {
    assert_errors(
        "struct P { x: i64 }
#[repr(u8)]
enum Color { Red, Green }
fn byte(b: u8) {}
fn color(c: Color) {}
fn single(x: f32) {}
fn main() {
    let double: f64 = 1.5;
    single(double);
    let wide = 300;
    let narrow: u32 = wide;
    byte(narrow);
    let p: P = @{ x: 1 };
    let r: record = p;
}",
        &[],
    );
}

#[test]
fn type_parameters_are_not_checked() {
    // The runtime doesn't check `T`, so both calls run.
    assert_errors(
        "fn same<T>(a: T, b: T) {}
fn main() { same(1, \"a\"); same(\"b\", [1]); }",
        &[],
    );
}

#[test]
fn branches_of_different_types_are_not_reported() {
    assert_errors(
        "fn main() {
    let y = if true { 1 } else { \"two\" };
    let z = match 3 { 1 => \"one\", _ => 2 };
}",
        &[],
    );
}

#[test]
fn a_variable_keeps_the_type_of_its_first_value() {
    assert_errors(
        "fn main() {
    let x = 1;
    x = \"now a string\";
    let x = \"another variable\";
    let best = None;
    best = Some(5);
    let late;
    late = 5;
    late = \"five\";
    let set = |v| { best = v; };
    let n = 0;
    n = 0.5;
}",
        &[
            "3:9: expected `i64`, found `str`",
            "9:12: expected `i64`, found `str`",
            "12:9: expected `i64`, found `f64`",
        ],
    );
}

#[test]
fn a_variable_that_may_change_type_takes_anything() {
    let body = "let x = 1; x = \"a\"; x.anything(); let n: u8 = 1; n = \"b\";";
    assert_errors(
        &format!("#![dynamic_typing]\nfn main() {{ {body} }}"),
        &["2:66: expected `u8`, found `str`"],
    );
    let src = "fn main() {
    let x: _ = 1;
    x = \"a\";
    x.anything();
    let (a, b): (_, i64) = (1, 2);
    a = \"a\";
    let f = |v: _| { v = \"b\"; };
}";
    assert_errors(src, &[]);
    assert_eq!(
        errors_with(src, Options { strict: true }),
        Vec::<String>::new()
    );
}

#[test]
fn strict_branches_and_list_elements_agree() {
    let src = "fn main() {
    let x = 1;
    x = \"now a string\";
    let y = if true { 1 } else { \"two\" };
    let z = match 3 { 1 => \"one\", _ => 2 };
    let xs = [1, \"a\"];
    if true { 1 } else { () };
}";
    assert_eq!(
        errors_with(src, Options { strict: true }),
        [
            "3:9: expected `i64`, found `str`",
            "4:32: expected `i64`, found `str`",
            "5:40: expected `str`, found `i64`",
            "6:18: expected `i64`, found `str`",
        ],
    );
}

#[test]
fn callbacks_whose_result_is_ignored_may_return_anything() {
    assert_errors(
        "fn each(f: fn(i64)) { f(1); }
         fn main() { each(|x| x * 2); }",
        &[],
    );
}

#[test]
fn panic_never_returns() {
    assert_errors(
        "fn first(xs: [i64]) -> i64 { if xs.len() > 0 { xs[0] } else { std::panic(\"empty\") } }
fn main() { first([1]); }",
        &[],
    );
}

#[test]
fn a_struct_named_as_a_value_is_its_type() {
    assert_errors(
        "struct Point { x: i64 }
fn describe(t: type) {}
fn main() { describe(Point); }",
        &[],
    );
}

#[test]
fn the_examples_have_no_type_errors() {
    // Every example runs, so anything reported in them is the checker's
    // mistake (or a bug in the example).
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example");
    let mut files = Vec::new();
    collect_xur(&root, &mut files);
    let registry = Arc::new(xur_std::registry());
    let mut reported = Vec::new();
    for file in files {
        let loader = Box::new(xur_span::RealFileLoader);
        let natives = Box::new(Arc::clone(&registry));
        let Ok((program, _)) = Program::load(&file, loader, natives, Some(xur_std::PRELUDE)) else {
            continue;
        };
        let items = ItemIndex::new(&program);
        let results = check_program(&program, &items, &registry);
        reported.extend(error_lines(&program, &registry, &results));
    }
    assert!(
        reported.is_empty(),
        "type errors in the examples:\n{}",
        reported.join("\n")
    );
}

#[test]
fn native_signatures_name_only_known_types() {
    use xur_runtime::TypeDesc;
    // The names a `TypeDesc::Name` may give: Xur types with no Rust type.
    const KNOWN: &[&str] = &[
        "str", "any", "int", "float", "bytes", "ptr", "record", "module", "type", "list", "fn",
        "(..)", "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "usize", "isize", "f32",
        "f64", "bool",
    ];
    fn names(desc: &TypeDesc, out: &mut Vec<&'static str>) {
        match desc {
            TypeDesc::Name(name) => out.push(name),
            TypeDesc::Generic(_, items)
            | TypeDesc::Union(items)
            | TypeDesc::Alias(_, items)
            | TypeDesc::Tuple(items) => items.iter().for_each(|d| names(d, out)),
            TypeDesc::Fn { params, ret } => {
                params.iter().for_each(|d| names(d, out));
                names(ret, out);
            }
            TypeDesc::Callback { ret } => names(ret, out),
            TypeDesc::Applied(base, args) => {
                names(base, out);
                args.iter().for_each(|d| names(d, out));
            }
            TypeDesc::Shape(_)
            | TypeDesc::Native(_)
            | TypeDesc::Param(_)
            | TypeDesc::Never
            | TypeDesc::Unknown => {}
        }
    }
    let registry = xur_std::registry();
    let mut unknown = Vec::new();
    for i in 0..registry.function_count() {
        let f = registry.function(xur_resolve::NativeFnId(i as u32));
        let mut found = Vec::new();
        if let Some(sig) = &f.signature {
            sig.param_types.iter().for_each(|d| names(d, &mut found));
            names(&sig.ret_type, &mut found);
        }
        if let Some(raw) = &f.raw_sig {
            raw.params.iter().for_each(|p| names(&p.ty, &mut found));
            raw.ret.iter().for_each(|d| names(d, &mut found));
        }
        unknown.extend(
            found
                .into_iter()
                .filter(|name| !KNOWN.contains(name))
                .map(|name| format!("{}: {name}", f.name)),
        );
    }
    assert!(unknown.is_empty(), "unknown type names: {unknown:#?}");
}

#[test]
fn unknown_methods_are_reported() {
    assert_errors(
        r#"struct P { x: i64 }
           fn main() { "a".lenn(); [1].pushh(2); P { x: 1 }.nope(); }"#,
        &[
            "2:28: no method `lenn` on `str`",
            "2:40: no method `pushh` on `[i64]`",
            "2:61: no method `nope` on `P`",
        ],
    );
}

#[test]
fn methods_of_values_of_unknown_type_are_not_reported() {
    assert_errors(
        r#"fn f() { let x: _ = 1; x = "a"; x.anything(); }
           fn g<T>(x: T) { x.anything(); }
           fn main() { let r = record { a: 1 }; r.keys(); }"#,
        &[],
    );
}

#[test]
fn unknown_fields_are_reported() {
    assert_errors(
        r#"struct P { x: i64 }
           fn main() { let p = P { x: 1 }; p.y; (1, 2).2; "s".len; }"#,
        &[
            "2:46: no field `y` on `P`",
            "2:56: no field `2` on `(i64, i64)`",
            "2:63: no field `len` on `str`",
        ],
    );
}

#[test]
fn argument_counts_are_checked() {
    assert_errors(
        r#"struct P(i64);
           impl P { fn get(self, i: i64) -> i64 { i } }
           fn two(a: i64, b: i64) -> i64 { a + b }
           fn main() {
               two(1);
               P(1, 2);
               P(1).get();
               "a".len(1);
               std::io::println("{} {}", 1, 2);
           }"#,
        &[
            "5:16: `two` takes 2 arguments but 1 was given",
            "6:16: `P` takes 1 argument but 2 were given",
            "7:21: `get` takes 1 argument but 0 were given",
            "8:20: `len` takes 0 arguments but 1 was given",
        ],
    );
}

#[test]
fn decorated_functions_take_what_their_decorator_gives() {
    assert_errors(
        "fn twice(f: fn(i64) -> i64) -> fn() -> i64 { || f(f(1)) }
         #[decorate(twice)]
         fn inc(x: i64) -> i64 { x + 1 }
         fn main() { inc(); }",
        &[],
    );
}

#[test]
fn calling_a_value_that_is_not_a_function_is_reported() {
    assert_errors(
        r#"fn main() { let n = 5; n(); "s"(1); let f = |x| x; f(1); }"#,
        &[
            "1:24: a value of type `i64` can't be called",
            "1:29: a value of type `str` can't be called",
        ],
    );
}

#[test]
fn type_errors_become_diagnostics_with_a_hint_at_a_close_name() {
    let checked = check(
        r#"struct P { name: str }
           fn main() { "a".lne(); P { name: "x" }.nmae; [1].frist(); }"#,
    );
    let diags = checked.results.diagnostics(
        &checked.program,
        &checked.registry,
        xur_errors::Level::Warning,
    );
    let shown: Vec<_> = diags
        .iter()
        .map(|d| {
            assert_eq!(d.level, xur_errors::Level::Warning);
            format!("{} [{}] {:?}", d.message, d.labels[0].message, d.notes)
        })
        .collect();
    assert_eq!(
        shown,
        [
            "no method `lne` on `str` [unknown method] [\"a method with a similar name exists: `len`\"]",
            "no field `nmae` on `P` [unknown field] [\"a field with a similar name exists: `name`\"]",
            "no method `frist` on `[i64]` [unknown method] [\"a method with a similar name exists: `first`\"]",
        ]
    );
}

#[test]
fn a_repr_enum_is_not_an_integer_to_a_xur_function() {
    // The runtime's checks keep a Xur repr enum's variants and integers
    // apart; only native functions read a variant as its discriminant.
    assert_errors(
        "#[repr(u8)]
enum Color { Red, Green }
fn byte(b: u8) {}
fn color(c: Color) {}
fn main() {
    color(1);
    byte(Color::Red);
}",
        &[
            "6:11: expected `Color`, found `i64`",
            "7:10: expected `u8`, found `Color`",
        ],
    );
}

#[test]
fn native_signatures_name_prelude_types_not_the_programs_own() {
    use xur_runtime::registry::RawSig;
    use xur_runtime::{TypeDesc, Value};

    // Native functions whose signatures return a type by name.
    let registry = Arc::new(xur_std::registry());
    let mut names = registry.module("names");
    for (function, returned) in [
        ("shadow", "Shadow"),
        ("option2", "Option2"),
        ("option", "Option"),
        ("result", "Result"),
    ] {
        let sig = RawSig::new().returns(TypeDesc::Name(returned));
        names.raw_function_sig(function, sig, |_, _| Ok(Value::Unit));
    }
    let src = "struct Shadow { x: i64 }\nenum Option2 { A }\n\
               fn main() {\n\
                   let shadow = names::shadow();\n\
                   let option2 = names::option2();\n\
                   let option = names::option();\n\
                   let result = names::result();\n\
               }";
    let loader = Box::new(MemoryFileLoader::new([("/main.xur", src)]));
    let natives = Box::new(Arc::clone(&registry));
    let (program, diags) = Program::load(
        Path::new("/main.xur"),
        loader,
        natives,
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let items = ItemIndex::new(&program);
    let results = check_program(&program, &items, &registry);
    let checked = Checked {
        program,
        registry,
        results,
    };
    // A name no native type or prelude type has is unknown, even though the
    // program declares a type called that.
    assert_eq!(checked.var("shadow"), "_");
    assert_eq!(checked.var("option2"), "_");
    assert_eq!(checked.var("option"), "Option<_>");
    assert_eq!(checked.var("result"), "Result<_, str>");
}

/// `count` functions without written return types, each returning what the
/// next returns, ending in an `i64`; `main` binds `r` to the first's result.
fn call_chain(count: usize) -> String {
    let mut src = String::new();
    for i in 0..count {
        src.push_str(&format!("fn f{i}(x: i64) {{ f{}(x) }}\n", i + 1));
    }
    src.push_str(&format!("fn f{count}(x: i64) {{ x }}\n"));
    src.push_str("fn main() { let r = f0(1); }\n");
    src
}

#[test]
fn return_types_are_inferred_through_calls() {
    assert_eq!(check(&call_chain(20)).var("r"), "i64");
}

#[test]
fn a_long_chain_of_inferred_return_types_does_not_exhaust_the_stack() {
    let checked = check(&call_chain(6000));
    assert_eq!(checked.results.errors.len(), 0);
    // Too far from the function that says what the type is.
    assert_eq!(checked.var("r"), "_");
}

#[test]
fn members_read_inferred_types_from_the_results() {
    use xur_types::{MemberKind, TypeckResults, members};

    let checked = check(
        "struct Counter { count: i64 }\n\
         impl Counter {\n\
             fn new() -> Counter { Counter { count: 0 } }\n\
             fn doubled(self) { self.count * 2 }\n\
             fn name(self) -> str { \"counter\" }\n\
         }\n\
         fn main() { let c = Counter::new(); }",
    );
    let items = ItemIndex::new(&checked.program);
    let receiver = checked.results.pat_ty(checked.var_id("c")).unwrap().clone();
    let cx = DisplayCx {
        resolutions: checked.program.resolutions(),
        natives: &checked.registry,
    };
    let listed = |results: &TypeckResults| -> Vec<(String, MemberKind, String)> {
        members(
            results,
            &checked.program,
            &items,
            &checked.registry,
            &receiver,
        )
        .into_iter()
        .filter(|m| ["count", "doubled", "name", "new"].contains(&m.name.as_str()))
        .map(|m| (m.name, m.kind, m.ty.display(&cx).to_string()))
        .collect()
    };
    let member = |name: &str, kind, ty: &str| (name.to_owned(), kind, ty.to_owned());
    assert_eq!(
        listed(&checked.results),
        [
            member("count", MemberKind::Field, "i64"),
            member("doubled", MemberKind::Method, "fn() -> i64"),
            // `new` takes no `self`, so it is not a member of a value.
            member("name", MemberKind::Method, "fn() -> str"),
        ]
    );
    // The inferred return type comes from the results given: no body is
    // checked to find it.
    assert_eq!(
        listed(&TypeckResults::default())[1],
        member("doubled", MemberKind::Method, "fn() -> _")
    );
}
