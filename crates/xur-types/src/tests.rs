use std::path::Path;
use std::sync::Arc;

use xur_resolve::{ItemIndex, Program};
use xur_span::MemoryFileLoader;

use crate::{DisplayCx, TypeckResults, check_program};

struct Checked {
    program: Program,
    registry: Arc<xur_runtime::Registry>,
    results: TypeckResults,
}

fn check(src: &str) -> Checked {
    let loader = Box::new(MemoryFileLoader::new([("/main.xur", src)]));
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
    let results = check_program(&program, &items, &registry);
    Checked {
        program,
        registry,
        results,
    }
}

impl Checked {
    /// The type of the variable `name` (bound once in the program).
    fn var(&self, name: &str) -> String {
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
            .locals
            .iter()
            .filter(|(_, ident)| ident.name.as_str() == name && in_main(ident.span))
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(ids.len(), 1, "`{name}` should be bound exactly once");
        let id = ids.remove(0);
        let ty = self
            .results
            .pat_ty(id)
            .unwrap_or_else(|| panic!("no type for `{name}`"));
        let cx = DisplayCx {
            resolutions,
            registry: &self.registry,
        };
        ty.display(&cx).to_string()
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

#[test]
fn every_example_checks_without_panicking() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../example");
    let mut files = Vec::new();
    collect_xur(&root, &mut files);
    assert!(
        !files.is_empty(),
        "no examples found under {}",
        root.display()
    );
    let registry = Arc::new(xur_std::registry());
    for file in files {
        let loader = Box::new(xur_span::RealFileLoader);
        let natives = Box::new(Arc::clone(&registry));
        let Ok((program, _)) = Program::load(&file, loader, natives, Some(xur_std::PRELUDE)) else {
            continue;
        };
        let items = ItemIndex::new(&program);
        check_program(&program, &items, &registry);
    }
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
