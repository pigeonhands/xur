use xur_ast::ItemKind;

use super::show::Show;
use super::{parse_errors, parse_ok};
use xur_ast::{Module, NodeIdGen};
use xur_errors::Diag;
use xur_span::{SourceMap, Span};

use crate::parser::{Parser, parse_file};

fn parse_module(src: &str, ids: &mut NodeIdGen) -> (Module, Vec<Diag>) {
    let file = SourceMap::new().add_file("test.xur", src);
    parse_file(&file, ids)
}

fn parse_module_fresh(src: &str) -> (Module, Vec<Diag>) {
    parse_module(src, &mut NodeIdGen::default())
}

fn item(src: &str) -> String {
    parse_ok(src, Parser::parse_item).show()
}

#[test]
fn use_of_script_files() {
    // The base is shown on every tree it applies to.
    assert_eq!(item("use ::proxies;"), "use ::proxies;");
    assert_eq!(item("use ::net::http;"), "use ::net::http;");
    assert_eq!(item("use ::ui::draw_panel;"), "use ::ui::draw_panel;");
    assert_eq!(item("use self::helpers;"), "use self::helpers;");
    assert_eq!(item("use super::util;"), "use super::util;");
    assert_eq!(
        item("use super::super::shared::util;"),
        "use super::super::shared::util;"
    );
    assert_eq!(item("pub use ::proxies::Tab;"), "pub use ::proxies::Tab;");
    // A group directly after the base, and inside a path.
    assert_eq!(item("use ::{proxies, ui};"), "use ::proxies + ::ui;");
    assert_eq!(
        item("use ::proxies::{self, Tab};"),
        "use ::proxies + ::proxies::Tab;"
    );
    assert_eq!(
        item("use self::{a, b::{c, d::{self, e}}};"),
        "use self::a + self::b::c + self::b::d + self::b::d::e;"
    );
    assert_eq!(item("use super::{a, b::c};"), "use super::a + super::b::c;");
}

#[test]
fn use_base_is_recorded_with_its_span() {
    use xur_ast::{FileBase, UseBase};

    let bases = |src: &str| -> Vec<UseBase> {
        let ItemKind::Use(trees) = parse_ok(src, Parser::parse_item).kind else {
            panic!("not a use");
        };
        trees.iter().map(|tree| tree.base).collect()
    };
    assert_eq!(bases("use std::io;"), [UseBase::Scope]);
    let file = |base, start, end| UseBase::File {
        base,
        span: Span::new(start, end),
    };
    assert_eq!(
        bases("use ::a::{b, c};"),
        [file(FileBase::ProjectRoot, 4, 6); 2]
    );
    assert_eq!(
        bases("use self::a;"),
        [file(FileBase::ImporterDirectory, 4, 10)]
    );
    assert_eq!(
        bases("use super::super::a;"),
        [file(FileBase::Parent { levels: 2 }, 4, 18)]
    );
}

#[test]
fn use_renames() {
    assert_eq!(
        item("use std::re::dotnet as dn;"),
        "use std::re::dotnet as dn;"
    );
    assert_eq!(item("use ::ui as draw;"), "use ::ui as draw;");
    assert_eq!(
        item("use ::proxies::{Player, Enemy as Foe};"),
        "use ::proxies::Player + ::proxies::Enemy as Foe;"
    );
    assert_eq!(
        item("use ::{proxies, ui as draw};"),
        "use ::proxies + ::ui as draw;"
    );
    assert_eq!(
        item("use std::mem::{self as memory, Protection as P};"),
        "use std::mem as memory + std::mem::Protection as P;"
    );

    // The tree's name is the rename if there is one; the path's span stops
    // before the `as`, the tree's covers it.
    let ItemKind::Use(trees) = parse_ok("use a::b as c;", Parser::parse_item).kind else {
        panic!("not a use");
    };
    assert_eq!(trees[0].binding().name.as_str(), "c");
    assert_eq!(trees[0].path.span, Span::new(4, 8));
    assert_eq!(trees[0].span, Span::new(4, 13));
    let ItemKind::Use(trees) = parse_ok("use a::b;", Parser::parse_item).kind else {
        panic!("not a use");
    };
    assert_eq!(trees[0].binding().name.as_str(), "b");
}

#[test]
fn use_errors() {
    let errors = |src| parse_errors(src, Parser::parse_item);
    // The base is written once, in front: never inside braces or a path.
    assert_eq!(
        errors("use ::{::a};"),
        ["`::` may only start a `use` declaration"]
    );
    assert_eq!(
        errors("use a::{::b};"),
        ["`::` may only start a `use` declaration"]
    );
    assert_eq!(
        errors("use ::{self::a};"),
        ["`self::` may only start a `use` declaration"]
    );
    assert_eq!(
        errors("use a::self::b;"),
        ["`self::` may only start a `use` declaration"]
    );
    assert_eq!(
        errors("use a::{self::b};"),
        ["`self::` may only start a `use` declaration"]
    );
    assert_eq!(
        errors("use a::super::b;"),
        ["`super::` may only start a `use` declaration"]
    );
    assert_eq!(
        errors("use ::{super::a};"),
        ["`super::` may only start a `use` declaration"]
    );
    assert_eq!(
        errors("use ::super::a;"),
        ["`super::` may only start a `use` declaration"]
    );
    assert_eq!(
        errors("use self::super::a;"),
        ["`super::` may only start a `use` declaration"]
    );
    // A `self` with nothing before it names nothing.
    assert_eq!(
        errors("use self;"),
        ["`self` needs a path before it to import"]
    );
    assert_eq!(
        errors("use ::{self};"),
        ["`self` needs a path before it to import"]
    );
    // What must follow a base or an `as`.
    assert_eq!(errors("use super;"), ["expected `::`, found `;`"]);
    assert_eq!(
        errors("use ::;"),
        ["expected one of `{` or identifier, found `;`"]
    );
    assert_eq!(errors("use a as;"), ["expected identifier, found `;`"]);
    assert_eq!(errors("use a as b::c;"), ["expected `;`, found `::`"]);
    // No globs.
    assert_eq!(
        errors("use a::*;"),
        ["expected one of `{` or identifier, found `*`"]
    );
    // Only a file base may be followed directly by a group.
    assert_eq!(errors("use {a, b};"), ["expected identifier, found `{`"]);
}

#[test]
fn use_and_const() {
    assert_eq!(item("use std;"), "use std;");
    assert_eq!(item("use std::io;"), "use std::io;");
    assert_eq!(item("use std::{io, fs};"), "use std::io + std::fs;");
    assert_eq!(
        item("use a::{b, c::{d, e,}, f::g};"),
        "use a::b + a::c::d + a::c::e + a::f::g;"
    );
    assert_eq!(item("use a::{};"), "use ;");
    // `self` in a group imports the prefix path itself.
    assert_eq!(
        item("use std::mem::{self, Protection};"),
        "use std::mem + std::mem::Protection;"
    );
    assert_eq!(item("use a::b::self;"), "use a::b;");
    assert_eq!(item("use a::{self, b};"), "use a + a::b;");
    assert_eq!(
        item(r#"const math = std::import("./math.xur");"#),
        r#"const math = std::import("./math.xur");"#
    );
    assert_eq!(item("const N: u32 = 4;"), "const N: u32 = 4;");
}

#[test]
fn functions() {
    assert_eq!(
        item("pub fn add(a: u32, b: u32) -> u32 { a + b }"),
        "pub fn add(a: u32, b: u32) -> u32 { (a + b) }"
    );
    assert_eq!(item("fn main() {}"), "fn main() {}");
    assert_eq!(
        item("fn print_name<T>(s: T,) {}"),
        "fn print_name<T>(s: T) {}"
    );
}

#[test]
fn struct_fields_may_be_separated_by_newlines() {
    assert_eq!(
        item("struct CPacked {\n    a: usize\n    b: u32\n}"),
        "struct CPacked { a: usize, b: u32 }"
    );
    assert_eq!(
        item("struct S<T> { pub a: T, b: u32, }"),
        "struct S<T> { pub a: T, b: u32 }"
    );
}

#[test]
fn tuple_and_unit_structs() {
    assert_eq!(item("struct Meters(f64);"), "struct Meters(f64);");
    assert_eq!(item("struct Marker;"), "struct Marker;");
}

#[test]
fn attributes() {
    assert_eq!(item("#[repr(C)] struct A;"), "#[repr(C)] struct A;");
    assert_eq!(
        item(
            "#[repr(align(4))]\n#[endian(Little)]\nstruct B {\n    #[field(offset=100)] c: u32\n}"
        ),
        "#[repr(align(4))] #[endian(Little)] struct B { #[field(offset = 100)] c: u32 }"
    );
    assert_eq!(item("#[doc = \"x\"] use std;"), "#[doc = \"x\"] use std;");
}

#[test]
fn enums() {
    assert_eq!(
        item("pub enum MathError {\n    DivideByZero\n    Overflow\n}"),
        "pub enum MathError { DivideByZero, Overflow }"
    );
    assert_eq!(
        item("enum Shape { Circle(f64) Rect(f64, f64) }"),
        "enum Shape { Circle(f64), Rect(f64, f64) }"
    );
    assert_eq!(
        item("enum Result<T, E> { Ok(T), Err(E), }"),
        "enum Result<T, E> { Ok(T), Err(E) }"
    );
    assert_eq!(
        item("enum Event { Click { x: u32 y: u32 } }"),
        "enum Event { Click { x: u32, y: u32 } }"
    );
}

#[test]
fn impl_blocks() {
    assert_eq!(
        item(
            "impl Shape {\n    pub fn area(self) -> f64 { 1.0 }\n    fn square(side: f64) -> Self { side }\n}"
        ),
        "impl Shape { pub fn area(self) -> f64 { 1.0 } fn square(side: f64) -> Self { side } }"
    );
    assert_eq!(
        item("impl<T> Wrapper<T> { fn get(self, i: u32) -> T { self.inner } }"),
        "impl<T> Wrapper<T> { fn get(self, i: u32) -> T { self.inner } }"
    );
}

#[test]
fn only_functions_in_impl_blocks() {
    assert_eq!(
        parse_errors("impl S { struct T; fn f() {} }", Parser::parse_item),
        ["only functions can be declared in an `impl` block"]
    );
}

#[test]
fn items_nested_in_blocks() {
    assert_eq!(
        item("fn main() { fn helper() {} helper() }"),
        "fn main() { fn helper() {} helper() }"
    );
}

#[test]
fn expected_item() {
    assert_eq!(
        parse_errors("let x = 1;", Parser::parse_item),
        ["expected item, found keyword `let`"]
    );
}

#[test]
fn broken_items_are_skipped() {
    let (module, diags) = parse_module_fresh(
        "fn ok() {}\nfn broken(a u32) { if x { fn inner() {} } }\nstruct AlsoOk;\npub pub fn f() {}",
    );
    let names: Vec<_> = module
        .items
        .iter()
        .map(|item| match &item.kind {
            ItemKind::Fn(f) => f.ident.to_string(),
            ItemKind::Struct(ident, ..) => ident.to_string(),
            _ => "?".to_owned(),
        })
        .collect();
    assert_eq!(names, ["ok", "AlsoOk", "f"]);
    assert_eq!(diags.len(), 2, "{diags:#?}");
}

#[test]
fn lex_and_parse_errors_are_both_reported() {
    let (_, diags) = parse_module_fresh("fn f() { let s = \"\\q\"; $ }");
    let messages: Vec<_> = diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        messages,
        ["unexpected character `$`", "unknown character escape: `q`"]
    );
}

#[test]
fn examples_parse_cleanly() {
    let dir = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../example"));
    let mut count = 0;
    let mut dirs = vec![dir.to_owned()];
    while let Some(d) = dirs.pop() {
        for entry in std::fs::read_dir(&d).expect("read example dir") {
            let path = entry.expect("read example entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "xur") {
                let src = std::fs::read_to_string(&path).expect("read example file");
                let (module, diags) = parse_module_fresh(&src);
                assert!(diags.is_empty(), "errors in {path:?}: {diags:#?}");
                assert!(!module.items.is_empty());
                count += 1;
            }
        }
    }
    assert!(count > 0, "no examples found in {}", dir.display());
}

#[test]
fn spans_are_global_positions() {
    let mut map = SourceMap::new();
    map.add_file("a.xur", "fn a() {}");
    let b = map.add_file("b.xur", "\nfn b() {\n    x y\n}");
    let (module, diags) = parse_file(&b, &mut NodeIdGen::default());
    assert_eq!(module.span, b.span());
    assert_eq!(map.slice(module.items[0].span), "fn b() {\n    x y\n}");
    assert_eq!(map.describe_pos(diags[0].span), "b.xur:3:7");
}

#[test]
fn node_ids_continue_across_files() {
    let mut ids = NodeIdGen::default();
    let (first, _) = parse_module("fn a() {}", &mut ids);
    let (second, _) = parse_module("fn b() {}", &mut ids);
    assert_ne!(first.items[0].id, second.items[0].id);
}

#[test]
fn visitor_reaches_every_path() {
    use xur_ast::visit::{self, Visitor};

    #[derive(Default)]
    struct Paths(Vec<String>);
    impl<'ast> Visitor<'ast> for Paths {
        fn visit_path(&mut self, path: &'ast xur_ast::Path) {
            self.0.push(path.show());
            visit::walk_path(self, path);
        }
    }

    let (module, _) = parse_module_fresh(
        "use std;\n\
         fn f<T>(x: Vec<T>) -> Result<u32, E> {\n\
             let y: u32 = g::<T>(x);\n\
             match y { Ok(v) => v.m::<W>(), A::B => |c: C| c }\n\
         }",
    );
    let mut paths = Paths::default();
    paths.visit_module(&module);
    assert_eq!(
        paths.0,
        [
            "std",
            "Vec<T>",
            "T",
            "Result<u32, E>",
            "u32",
            "E",
            "u32",
            "g<T>",
            "T",
            "x",
            "y",
            "Ok",
            "v",
            "W",
            "A::B",
            "C",
            "c"
        ]
    );
}

/// Collects the names of a module's inner attributes.
fn inner_attr_names(module: &Module) -> Vec<String> {
    module
        .attrs
        .iter()
        .map(|a| a.meta.path.as_ident().unwrap().name.to_string())
        .collect()
}

#[test]
fn inner_attributes_attach_to_the_module() {
    let (module, diags) = parse_module_fresh("#![disable_jit]\nfn main() {}");
    assert_eq!(diags, []);
    assert_eq!(inner_attr_names(&module), ["disable_jit"]);
    assert_eq!(module.items.len(), 1);
    // The inner attribute does not leak onto the first item.
    assert!(module.items[0].attrs.is_empty());
}

#[test]
fn several_inner_attributes() {
    let (module, diags) = parse_module_fresh("#![disable_jit]\n#![disable_auto_jit]\nfn main() {}");
    assert_eq!(diags, []);
    assert_eq!(
        inner_attr_names(&module),
        ["disable_jit", "disable_auto_jit"]
    );
}

#[test]
fn shebang_inner_attr_and_first_item_attr_coexist() {
    // A shebang (skipped by the lexer), then an inner module attribute, then a
    // first item that carries its own outer attribute — all distinct.
    let src = "#!/usr/bin/env xur\n#![disable_jit]\n#[repr(C)] struct S { x: u32 }";
    let (module, diags) = parse_module_fresh(src);
    assert_eq!(diags, []);
    assert_eq!(inner_attr_names(&module), ["disable_jit"]);
    assert_eq!(module.items.len(), 1);
    // The struct keeps `#[repr(C)]`; the module did not steal it.
    let item_attrs: Vec<_> = module.items[0]
        .attrs
        .iter()
        .map(|a| a.meta.path.as_ident().unwrap().name.to_string())
        .collect();
    assert_eq!(item_attrs, ["repr"]);
}

#[test]
fn no_inner_attributes_is_empty() {
    let (module, diags) = parse_module_fresh("fn main() {}");
    assert_eq!(diags, []);
    assert!(module.attrs.is_empty());
}

#[test]
fn error_in_one_impl_method_keeps_the_rest_of_the_impl() {
    let (module, diags) = parse_module_fresh(
        "impl P {
            fn a(self) {}
            fn (self) { let x = 1; }
            fn b(self) {}
            fn c(self x) {}
            fn d(self) {}
        }
        fn after() {}",
    );
    assert_eq!(diags.len(), 2, "{diags:#?}");
    assert_eq!(module.items.len(), 2);
    let ItemKind::Impl(imp) = &module.items[0].kind else {
        panic!("expected an impl");
    };
    let names: Vec<_> = imp
        .items
        .iter()
        .map(|item| match &item.kind {
            ItemKind::Fn(function) => function.ident.to_string(),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(names, ["a", "b", "d"]);
}

#[test]
fn a_byte_order_mark_before_the_program_is_skipped() {
    let (module, diags) = parse_module_fresh("\u{feff}fn main() {}");
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(module.items.len(), 1);
    // Positions still count the mark's three bytes.
    assert_eq!(module.items[0].span, Span::new(3, 15));
    let (module, diags) = parse_module_fresh("\u{feff}#!/usr/bin/env xur\nfn main() {}");
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(module.items.len(), 1);
    // Only at the very start.
    let (_, diags) = parse_module_fresh("fn main() {}\u{feff}");
    assert_eq!(diags.len(), 1);
}

#[test]
fn a_closing_angle_bracket_may_touch_an_equals_sign() {
    assert_eq!(
        item("fn f() { let x: List<Option<u8>>= make(); }"),
        item("fn f() { let x: List<Option<u8>> = make(); }")
    );
    assert_eq!(
        item("const C: List<u8>= [];"),
        item("const C: List<u8> = [];")
    );
    assert_eq!(
        item("struct S<T!=str, U=List<T>> { t: T }"),
        item("struct S<T! = str, U = List<T>> { t: T }")
    );
    // `>=` is still a comparison where no list is being closed.
    assert_eq!(item("fn f() { a >= b }"), "fn f() { (a >= b) }");
    assert_eq!(item("fn f() { a != b }"), "fn f() { (a != b) }");
}

#[test]
fn parsers_can_share_one_run_of_node_ids() {
    let mut source_map = xur_span::SourceMap::new();
    let first = source_map.add_file("a.xur", "fn a() { 1 }");
    let second = source_map.add_file("b.xur", "2 + 3");

    let mut parser = Parser::with_ids(&first, NodeIdGen::default());
    let module = parser.parse_module();
    let (node_ids, diags) = parser.into_parts();
    assert!(diags.is_empty());

    let mut parser = Parser::with_ids(&second, node_ids);
    let expr = parser.parse_expr().unwrap();
    let (mut node_ids, diags) = parser.into_parts();
    assert!(diags.is_empty());

    // Every id of the second tree is past every id of the first.
    assert!(module.items[0].id < expr.id);
    assert!(expr.id < node_ids.next_id());
    assert_eq!(expr.span, Span::new(second.start, second.end()));
}

#[test]
fn the_visitor_reaches_attributes_and_variant_values() {
    use xur_ast::visit::{self, Visitor};

    #[derive(Default)]
    struct Seen {
        attributes: Vec<String>,
        literals: Vec<i128>,
    }

    impl<'ast> Visitor<'ast> for Seen {
        fn visit_attribute(&mut self, attribute: &'ast xur_ast::Attribute) {
            let name = attribute
                .meta
                .path
                .as_ident()
                .expect("a one-word attribute");
            self.attributes.push(name.name.to_string());
        }

        fn visit_expr(&mut self, expr: &'ast xur_ast::Expr) {
            if let xur_ast::ExprKind::Lit(lit) = &expr.kind
                && let xur_ast::LitKind::Int(value) = lit.kind
            {
                self.literals.push(value);
            }
            visit::walk_expr(self, expr);
        }
    }

    let (module, diags) = parse_module_fresh(
        "#![on_module]\n\
         #[on_enum] #[repr(u8)] enum E { #[on_variant] A = 4, B = 2 + 3 }\n\
         #[on_struct] struct S { #[on_field] x: i64 }\n\
         impl S { #[on_method] fn f(self) { fn inner() {} } }",
    );
    assert!(diags.is_empty(), "{diags:#?}");
    let mut seen = Seen::default();
    seen.visit_module(&module);
    assert_eq!(
        seen.attributes,
        [
            "on_module",
            "on_enum",
            "repr",
            "on_variant",
            "on_struct",
            "on_field",
            "on_method"
        ]
    );
    assert_eq!(seen.literals, [4, 2, 3]);
}
