use super::*;

fn session(files: &[(&str, &str)]) -> Session {
    let session = Session::default();
    for (path, src) in files {
        session.fs().lock().put(path, src.as_bytes().to_vec());
    }
    session
}

#[test]
fn writing_into_a_missing_folder_names_it() {
    let s = session(&[(
        "/main.xur",
        r#"
        use std::{fs, io};
        fn main() {
            match fs::write_bytes("/out/deep/x.bin", std::bytes::from_list([1])) {
                Err(io::Error::DirectoryDoesNotExist(dir)) => io::println("missing {}", dir),
                Err(e) => io::println("other {}", e),
                Ok(_) => io::println("wrote"),
            }
            fs::create_dir_all("/out/deep").unwrap();
            fs::write_bytes("/out/deep/x.bin", std::bytes::from_list([1])).unwrap();
            io::println("then {}", fs::exists("/out/deep/x.bin"));
        }
        "#,
    )]);
    let out = s.run("/main.xur");
    assert!(out.ok, "{}", out.stderr);
    assert_eq!(out.stdout, "missing /out/deep\nthen true\n");
}

#[test]
fn a_widget_file_can_start_as_the_file_being_viewed() {
    let s = session(&[(
        "/widget/pick.xur",
        r#"
        struct Pick {
            #[current]
            viewed: web::File,
            other: web::File,
        }
        fn web_widget(pick: Pick) -> web::Node { web::text(pick.viewed.name()) }
        "#,
    )]);
    let schema = serde_json::to_value(s.widget_schema("/widget/pick.xur")).unwrap();
    let fields = &schema["params"][0]["input"]["fields"];
    assert_eq!(
        fields[0]["input"],
        serde_json::json!({ "kind": "file", "current": true }),
        "{schema}"
    );
    assert_eq!(
        fields[1]["input"],
        serde_json::json!({ "kind": "file" }),
        "{schema}"
    );
}

#[test]
fn a_widget_file_comes_by_path_or_as_base64() {
    let s = session(&[(
        "/widget/size.xur",
        r#"
        fn web_widget(file: web::File) -> web::Node {
            web::text(std::fmt::format("{} {}", file.name(), file.get().len()))
        }
        "#,
    )]);
    s.fs().lock().put("/data/blob.bin", vec![1, 2, 3, 4, 5]);
    let by_path = s.call_widget(
        "/widget/size.xur",
        &serde_json::json!({ "file": { "name": "blob.bin", "path": "/data/blob.bin" } }),
    );
    assert!(by_path.ok, "{}", by_path.stderr);
    assert_eq!(
        by_path.html,
        ["<span class=\"xw-text\">blob.bin 5</span>".to_owned()]
    );
    let uploaded = s.call_widget(
        "/widget/size.xur",
        &serde_json::json!({ "file": { "name": "up.bin", "base64": "AQID" } }),
    );
    assert!(uploaded.ok, "{}", uploaded.stderr);
    assert_eq!(
        uploaded.html,
        ["<span class=\"xw-text\">up.bin 3</span>".to_owned()]
    );
    let missing = s.call_widget(
        "/widget/size.xur",
        &serde_json::json!({ "file": { "name": "gone", "path": "/gone.bin" } }),
    );
    assert!(
        !missing.ok && missing.stderr.contains("/gone.bin"),
        "{}",
        missing.stderr
    );
}

#[test]
fn calls_a_function_by_name_with_a_value() {
    let s = session(&[(
        "/w.xur",
        r#"
        fn none() { std::io::println("none"); }
        fn one(offset: i64) -> web::Node { web::text(offset + 1) }
        fn two(a: str, b: i64) { std::io::println("{} {}", a, b); }
        "#,
    )]);
    assert_eq!(
        s.call("/w.xur", "none", &serde_json::Value::Null).stdout,
        "none\n"
    );
    let one = s.call("/w.xur", "one", &serde_json::json!(41));
    assert!(one.ok, "{}", one.stderr);
    assert_eq!(one.html, ["<span class=\"xw-text\">42</span>".to_owned()]);
    assert_eq!(
        s.call("/w.xur", "two", &serde_json::json!(["x", 2])).stdout,
        "x 2\n"
    );
    assert_eq!(
        s.call("/w.xur", "two", &serde_json::json!({ "b": 3, "a": "y" }))
            .stdout,
        "y 3\n"
    );
    let missing = s.call("/w.xur", "nope", &serde_json::Value::Null);
    assert!(!missing.ok && missing.stderr.contains("no `nope` function"));
}

#[test]
fn scripts_and_hosts_share_a_dotnet_module() {
    use std::sync::{Arc, Mutex};
    use xur::std::re::dotnet::DotnetModule;

    let shared = Arc::new(Mutex::new(hao::Module::new(
        "Host",
        hao::prelude::ModuleKind::Dll,
        hao::prelude::TargetRuntime::NetCore(9),
    )));
    let s = session(&[(
        "/main.xur",
        r#"
        use std::re::dotnet;
        fn main() {
            let m = host::module();
            m.add_type(dotnet::static_class(m, "App", "Added"));
        }"#,
    )]);
    let handle = DotnetModule::from_shared(Arc::clone(&shared));
    s.registry()
        .module("host")
        .function("module", move || handle.clone());
    let out = s.run("/main.xur");
    assert!(out.ok, "{}{:?}", out.stderr, out.diagnostics);
    // The script's edit is in the host's module.
    let module = shared.lock().unwrap();
    assert!(
        module
            .all_types()
            .iter()
            .any(|t| t.get().full_name() == "App.Added")
    );
}

#[test]
fn scripts_read_and_edit_method_bodies() {
    let s = session(&[(
        "/main.xur",
        r#"
        use std::io;
        use std::re::dotnet;
        use std::re::dotnet::{ConsoleMethod, WellKnownModule};

        fn main() -> Result<()> {
            let sig = dotnet::sig;
            let m = dotnet::new("Edit");
            m.add_assembly_ref(WellKnownModule::SystemConsole);
            let write_line = m.import_well_known_method(ConsoleMethod::WriteLineStr)?;
            let e = dotnet::il::emitter();
            e.ldstr("hi");
            e.call(write_line);
            e.ret();
            let main = dotnet::public_static_method("Main", sig::method_static(sig::void(), []), e.finish());
            let program = dotnet::static_class(m, "App", "Program");
            let entry = program.add_method(main);
            m.add_type(program);

            io::println("{}", dotnet::method_name(ConsoleMethod::WriteLineStr));
            let body = entry.body().unwrap();
            io::println("calls {}", body.find_calls(ConsoleMethod::WriteLineStr).len());

            let first = dotnet::il::emitter();
            first.ldstr("first");
            first.call(write_line);
            body.insert(0, first.finish());
            entry.set_body(body);

            let edited = entry.body().unwrap();
            io::println("{} {}", edited.size(), edited.find_calls(ConsoleMethod::WriteLineStr).len());
            let at = edited.at(2).unwrap();
            io::println("{} {} {}", at.offset, at.opcode, at.operand);
            io::println("{}", edited.instructions()[1]);
            // Rows (and so tokens) are numbered once a module is written or loaded.
            let back = dotnet::parse(m.write()?)?;
            for ty in back.all_types() {
                for method in ty.methods() {
                    io::println("0x{:x}", method.token());
                }
            }
            Ok(())
        }"#,
    )]);
    let out = s.run("/main.xur");
    assert!(out.ok, "{}{:?}", out.stderr, out.diagnostics);
    assert_eq!(
        out.stdout,
        "System.Console::WriteLine\ncalls 1\n5 2\n10 ldstr \"hi\"\nIL_0005: call void System.Console::WriteLine(string)\n0x6000001\n"
    );
}

#[test]
fn hosts_add_modules_through_the_registry() {
    let s = session(&[(
        "/main.xur",
        "fn main() { std::io::println(\"{}\", host::greeting()); }",
    )]);
    s.registry()
        .module("host")
        .function("greeting", || "hello from the page".to_owned());
    let out = s.run("/main.xur");
    assert!(out.ok, "{}{:?}", out.stderr, out.diagnostics);
    assert_eq!(out.stdout, "hello from the page\n");
}

#[test]
fn runs_dont_see_each_others_output() {
    let s = session(&[
        (
            "/a.xur",
            "fn main() { web::show(\"a\"); web::emit(\"a\", 1); }",
        ),
        ("/b.xur", "fn main() { web::show(\"b\"); }"),
    ]);
    let a = s.run("/a.xur");
    assert_eq!((a.html.len(), a.events.len()), (1, 1));
    let b = s.run("/b.xur");
    assert_eq!(b.html, ["b".to_owned()]);
    assert!(b.events.is_empty());
}

#[test]
fn runs_hello_world() {
    let s = session(&[(
        "/main.xur",
        "fn main() { std::io::println(\"hi {}\", 1 + 1); std::io::eprintln(\"e\"); }",
    )]);
    let out = s.run("main.xur");
    assert!(out.ok, "{:?}", out.diagnostics);
    assert_eq!(out.stdout, "hi 2\n");
    assert_eq!(out.stderr, "e\n");
}

#[test]
fn imports_from_the_filesystem() {
    let s = session(&[
        (
            "/main.xur",
            "const lib = std::import(\"./lib/math.xur\");\nfn main() { std::io::println(\"{}\", lib::double(21)); }",
        ),
        ("/lib/math.xur", "pub fn double(x: i64) -> i64 { x * 2 }"),
    ]);
    let out = s.run("/main.xur");
    assert!(out.ok, "{:?}", out.diagnostics);
    assert_eq!(out.stdout, "42\n");
}

#[test]
fn use_loads_files_and_directories_from_the_filesystem() {
    let s = session(&[
        (
            "/main.xur",
            "use ::lib::math;\nuse ::plugins::first;\nuse ::plugins::first::helper as h;\n\
             fn main() {\n\
                 let again = std::import(\"plugins/first\");\n\
                 std::io::println(\"{} {} {} {}\", math::double(21), first::run(), h::name(), again == first);\n\
             }",
        ),
        ("/lib/math.xur", "pub fn double(x: i64) -> i64 { x * 2 }"),
        (
            "/plugins/first/lib.xur",
            "use self::helper;\nuse super::super::lib::math;\npub fn run() -> i64 { math::double(helper::seven()) }",
        ),
        (
            "/plugins/first/helper.xur",
            "pub fn seven() -> i64 { 7 }\npub fn name() -> str { \"helper\" }",
        ),
    ]);
    let out = s.run("/main.xur");
    assert!(out.ok, "{:?}", out.diagnostics);
    assert_eq!(out.stdout, "42 14 helper true\n");
}

#[test]
fn the_project_root_is_the_root_of_the_filesystem() {
    let s = session(&[
        (
            "/demos/shapes/main.xur",
            "use ::shared::greeting;\nuse self::local;\n\
             fn main() { std::io::println(\"{} {}\", greeting(), local::name()); }",
        ),
        (
            "/demos/shapes/local.xur",
            "pub fn name() -> str { \"shapes\" }",
        ),
        (
            "/demos/shapes/shared.xur",
            "pub fn greeting() -> str { \"wrong\" }",
        ),
        ("/shared.xur", "pub fn greeting() -> str { \"hello\" }"),
    ]);
    let out = s.run("demos/shapes/main.xur");
    assert!(out.ok, "{:?}", out.diagnostics);
    assert_eq!(out.stdout, "hello shapes\n");
    // The other ways of loading a program agree.
    let bytecode = s.bytecode("/demos/shapes/main.xur");
    assert!(
        bytecode.diagnostics.is_empty(),
        "{:?}",
        bytecode.diagnostics
    );
}

#[test]
fn a_missing_used_file_is_located() {
    let s = session(&[("/main.xur", "use ::lib::nowhere;\nfn main() {}")]);
    let out = s.run("/main.xur");
    assert!(!out.ok);
    let diag = &out.diagnostics[0];
    assert_eq!(diag.message, "unresolved import `::lib::nowhere`");
    assert_eq!(diag.file.as_deref(), Some("/main.xur"));
    assert_eq!((diag.from, diag.to), (6, 9));
}

#[test]
fn scripts_read_and_write_files() {
    let s = session(&[(
        "/main.xur",
        r#"
        use std::{fs, io};
        fn main() -> Result<(), io::Error> {
            let data = fs::read("samples/in.bin")?;
            fs::create_dir_all("out")?;
            fs::write_bytes("out/copy.bin", data)?;
            fs::write("notes.txt", "done")?;
            Ok(())
        }"#,
    )]);
    s.fs().lock().put("/samples/in.bin", vec![0x4d, 0x5a]);
    let out = s.run("/main.xur");
    assert!(out.ok, "{:?} {}", out.diagnostics, out.stderr);
    let paths: Vec<_> = out.changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, ["/notes.txt", "/out/copy.bin"]);
    assert_eq!(s.fs().lock().read("/out/copy.bin").unwrap(), [0x4d, 0x5a]);
}

#[test]
fn compile_errors_are_located() {
    let s = session(&[("/main.xur", "fn main() {\n    let x = ;\n}")]);
    let out = s.run("/main.xur");
    assert!(!out.ok);
    let d = out.diagnostics.first().expect("a diagnostic");
    assert_eq!(d.level, "error");
    assert_eq!(d.file.as_deref(), Some("/main.xur"));
    assert!(d.from >= 12 && d.from <= d.to, "{d:?}");
    assert!(d.rendered.contains("main.xur"), "{}", d.rendered);
}

#[test]
fn runtime_errors_are_reported() {
    let s = session(&[("/main.xur", "fn main() { std::panic(\"boom\"); }")]);
    let out = s.run("/main.xur");
    assert!(!out.ok);
    let all = format!(
        "{}{}",
        out.stderr,
        out.diagnostics
            .iter()
            .map(|d| d.rendered.as_str())
            .collect::<String>()
    );
    assert!(all.contains("boom"), "{all}");
}

#[test]
fn missing_entry() {
    let out = Session::default().run("/nope.xur");
    assert!(!out.ok);
    assert!(out.stderr.contains("/nope.xur"));
}

#[test]
fn time_and_log_work_without_a_host() {
    let s = session(&[(
        "/main.xur",
        r#"
        use std::{log, time};
        fn main() {
            let t = time::now();
            log::debug("hidden");
            log::subscriber().with_max_level(log::Level::Debug).init();
            log::debug("shown {}", 1);
            let _ = t.elapsed().millis();
        }"#,
    )]);
    let out = s.run("/main.xur");
    assert!(out.ok, "{:?} {}", out.diagnostics, out.stderr);
    assert!(!out.stderr.contains("hidden"));
    assert!(out.stderr.contains("shown 1"), "{}", out.stderr);
}

#[test]
fn inspects_stages() {
    let s = session(&[("/main.xur", "fn main() { let x = 1; }")]);
    assert!(s.tokens("/main.xur").text.contains("<ident>"));
    assert!(s.ast("/main.xur").text.contains("Fn"));
    let bytecode = s.bytecode("/main.xur");
    assert!(bytecode.diagnostics.is_empty());
    assert!(bytecode.text.contains("main"), "{}", bytecode.text);
}
