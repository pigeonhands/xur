//! Sessions as a page uses them: run after run, with limits on what a
//! program may do, and checks that don't run it.

use crate::session::Session;

fn session(files: &[(&str, &str)]) -> Session {
    let session = Session::default();
    for (path, src) in files {
        session.fs().lock().put(path, src.as_bytes().to_vec());
    }
    session
}

/// Runs `work` with the stack the README has a wasm module built with.
fn on_wasm_sized_stack<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn_scoped(scope, work)
            .unwrap()
            .join()
            .unwrap()
    })
}

/// Everything a run reported, as plain text.
fn reported(out: &crate::RunOutput) -> String {
    let messages = out.diagnostics.iter().map(|d| d.message.as_str());
    format!("{}{}", out.stderr, messages.collect::<Vec<_>>().join("\n"))
}

#[test]
fn running_again_and_again_does_not_grow_the_registry() {
    let s = session(&[(
        "/main.xur",
        r#"
        #[repr(u8)] enum Level { Low = 1, High = 2 }
        enum Shape { Dot, Line(i64) }
        struct Point { x: i64 }
        fn main() { std::io::println("{} {}", Level::High as u8, Point { x: 1 }.x); }
        "#,
    )]);
    assert!(s.run("/main.xur").ok);
    let functions = s.registry().function_count();
    for _ in 0..40 {
        let out = s.run("/main.xur");
        assert!(out.ok, "{}", reported(&out));
        assert!(s.check("/main.xur", false).is_empty());
        s.bytecode("/main.xur");
    }
    assert_eq!(s.registry().function_count(), functions);
}

#[test]
fn a_program_that_never_ends_is_stopped_by_the_instruction_budget() {
    let mut s = session(&[(
        "/main.xur",
        "fn main() { std::io::println(\"start\"); let n = 0; while true { n += 1; } }",
    )]);
    s.set_instruction_budget(Some(200_000));
    let out = s.run("/main.xur");
    assert!(!out.ok);
    assert_eq!(out.stdout, "start\n");
    assert!(
        reported(&out).contains("instruction budget"),
        "{}",
        reported(&out)
    );
    // The budget is per run: the next one starts with all of it.
    s.fs().lock().put(
        "/main.xur",
        b"fn main() { std::io::println(\"again\"); }".to_vec(),
    );
    let out = s.run("/main.xur");
    assert!(out.ok, "{}", reported(&out));
}

#[test]
fn endless_recursion_ends_in_an_error_within_a_wasm_sized_stack() {
    let s = session(&[(
        "/main.xur",
        "fn down(n: i64) -> i64 { [n].map(|m| down(m + 1))[0] }\nfn main() { down(0); }",
    )]);
    let out = on_wasm_sized_stack(|| s.run("/main.xur"));
    assert!(!out.ok);
    assert!(
        reported(&out).contains("calls nested more than 1000 deep"),
        "{}",
        reported(&out)
    );
}

#[test]
fn check_reports_what_is_wrong_without_running() {
    let s = session(&[
        (
            "/main.xur",
            "use ::lib;\nfn main() { std::io::println(\"ran\"); let n: i64 = lib::name(); }",
        ),
        ("/lib.xur", "pub fn name() -> str { \"x\" }"),
        ("/mixed.xur", "fn main() { let mixed = [1, \"a\"]; }"),
        (
            "/lowering.xur",
            "struct P { a: i64, b: i64 }\nfn unused() { let p = P { a: 1 }; }\nfn main() {}",
        ),
        ("/broken.xur", "fn main() { missing(); }"),
    ]);
    let found = s.check("/main.xur", false);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].level, "error");
    assert!(found[0].message.contains("expected `i64`"), "{found:?}");
    assert_eq!(found[0].file.as_deref(), Some("/main.xur"));

    assert!(s.check("/mixed.xur", false).is_empty());
    assert_eq!(s.check("/mixed.xur", true).len(), 1);
    let lowering = s.check("/lowering.xur", false);
    assert_eq!(lowering[0].message, "missing field(s) `b`");
    assert_eq!(s.check("/broken.xur", false).len(), 1);
    let missing = s.check("/nowhere.xur", false);
    assert!(missing[0].message.contains("/nowhere.xur"), "{missing:?}");
}

#[test]
fn the_log_level_of_one_run_does_not_carry_to_the_next() {
    let s = session(&[
        (
            "/quiet.xur",
            "use std::log;\nfn main() { log::subscriber().with_max_level(\"error\").init(); log::info(\"hidden\"); }",
        ),
        ("/normal.xur", "fn main() { std::log::info(\"shown\"); }"),
    ]);
    let quiet = s.run("/quiet.xur");
    assert!(quiet.ok && quiet.stderr.is_empty(), "{}", reported(&quiet));
    let normal = s.run("/normal.xur");
    assert!(normal.stderr.contains("shown"), "{}", reported(&normal));
}

#[test]
fn a_negative_count_of_milliseconds_is_no_duration() {
    let s = session(&[("/main.xur", "fn main() { std::time::from_millis(0 - 1); }")]);
    let out = s.run("/main.xur");
    assert!(!out.ok);
    assert!(
        reported(&out).contains("-1 is not a valid duration"),
        "{}",
        reported(&out)
    );
}

#[test]
fn a_file_is_written_where_it_was_created_and_not_where_it_was_opened() {
    let s = session(&[
        ("/kept.txt", "kept"),
        (
            "/main.xur",
            r#"
            use std::{fs, io};
            fn main() {
                let created = fs::File::create("/new.txt").unwrap();
                created.write("one ").unwrap();
                created.write("two").unwrap();
                io::println("{}", fs::read_to_string("/new.txt").unwrap());
                // Opened for reading, as on disk.
                let opened = fs::File::open("/kept.txt").unwrap();
                io::println("{}", opened.write("more").is_err());
                io::println("{}", fs::read_to_string("/kept.txt").unwrap());
            }
            "#,
        ),
    ]);
    let out = s.run("/main.xur");
    assert!(out.ok, "{}", reported(&out));
    assert_eq!(out.stdout, "one two\ntrue\nkept\n");
}

#[test]
fn the_bytecode_listing_is_the_code_the_vm_runs() {
    use xur::bytecode::{ItemIndex, ItemRef};
    let source = "fn pick(a: i64, b: i64) -> i64 { let c = a; let d = c; d + b }";
    let s = session(&[("/main.xur", source)]);
    let listing = s.bytecode("/main.xur").text;

    let registry = std::sync::Arc::new(xur::std::registry());
    let (program, _) = xur::resolve::Program::load(
        std::path::Path::new("/main.xur"),
        Box::new(xur::span::MemoryFileLoader::new([("/main.xur", source)])),
        Box::new(std::sync::Arc::clone(&registry)),
        Some(xur::std::PRELUDE),
    )
    .unwrap();
    let items = ItemIndex::new(&program);
    let def = items
        .iter()
        .find_map(|(def, item)| match item {
            ItemRef::Fn { module, .. } if module == program.krate.root => Some(def),
            _ => None,
        })
        .unwrap();
    let (mut function, _) = xur::bytecode::lower(&program, &items, def).unwrap();
    xur::bytecode::fold_copies(&mut function);
    xur::bytecode::hoist_constants(&mut function);
    let run = xur::bytecode::display_function(&function, program.resolutions()).to_string();
    assert_eq!(listing, format!("{run}\n"));
}

#[test]
fn a_form_fills_in_the_whole_range_of_a_u64() {
    let s = session(&[(
        "/widget/w.xur",
        "fn web_widget(big: u64) -> web::Node { std::io::println(\"{}\", big); web::text(\"ok\") }",
    )]);
    let values = serde_json::json!({ "big": 18446744073709551615u64 });
    let out = s.call_widget("/widget/w.xur", &values);
    assert!(out.ok, "{}", reported(&out));
    assert_eq!(out.stdout, "18446744073709551615\n");
}

#[test]
fn a_form_value_of_the_wrong_kind_for_a_rust_type_is_an_error() {
    let s = session(&[(
        "/widget/w.xur",
        r#"
        use std::re::dotnet::obf;
        fn web_widget(mode: obf::Mode, flow: obf::ControlFlow) -> web::Node { web::text("ok") }
        "#,
    )]);
    let schema = s.widget_schema("/widget/w.xur");
    assert!(schema.ok, "{:?}", schema.error);
    let values = serde_json::json!({ "mode": "NoSuchMode", "flow": {} });
    let out = s.call_widget("/widget/w.xur", &values);
    assert!(!out.ok);
    assert!(out.stderr.contains("NoSuchMode"), "{}", reported(&out));
}

/// A widget whose options are a Rust type with boolean fields.
const CONSTANTS_WIDGET: &str = r#"
    use std::re::dotnet::obf;
    fn web_widget(protections: [obf::Protection]) -> web::Node { web::text("ok") }
"#;

#[test]
fn a_field_of_a_rust_type_left_out_of_a_form_is_zero() {
    let s = session(&[("/widget/w.xur", CONSTANTS_WIDGET)]);
    let values = serde_json::json!({ "protections": [
        { "variant": "Constants", "fields": { "strings": true } },
    ]});
    let out = s.call_widget("/widget/w.xur", &values);
    assert!(out.ok, "{}", reported(&out));
}

#[test]
fn a_field_of_a_rust_type_given_the_wrong_kind_of_value_is_an_error() {
    let s = session(&[("/widget/w.xur", CONSTANTS_WIDGET)]);
    let values = serde_json::json!({ "protections": [
        { "variant": "Constants", "fields": { "strings": "yes please" } },
    ]});
    let out = s.call_widget("/widget/w.xur", &values);
    assert!(!out.ok);
    assert!(
        out.stderr.contains("strings: expected true or false"),
        "{}",
        reported(&out)
    );
}

#[test]
fn a_directory_in_the_session_is_imported_as_a_module() {
    let s = session(&[
        (
            "/app/main.xur",
            "use ::geometry;\nuse ::geometry::shapes;\nfn main() { std::io::println(\"{} {}\", geometry::name(), shapes::sides()); }",
        ),
        ("/geometry/lib.xur", "pub fn name() -> str { \"geometry\" }"),
        ("/geometry/shapes.xur", "pub fn sides() -> i64 { 4 }"),
        (
            "/dynamic.xur",
            "fn main() { let g = std::import(\"/geometry\"); std::io::println(\"{}\", g.name()); }",
        ),
    ]);
    let out = s.run("/app/main.xur");
    assert!(out.ok, "{}", reported(&out));
    assert_eq!(out.stdout, "geometry 4\n");
    let out = s.run("/dynamic.xur");
    assert!(out.ok, "{}", reported(&out));
    assert_eq!(out.stdout, "geometry\n");
}
