//! `?` traces, child processes, and running every example.

use super::*;

#[test]
fn question_mark_traces_to_main_by_default() {
    let src = "
        fn inner() -> Result<i64, str> { Err(\"boom\") }
        fn middle() -> Result<i64, str> { Ok(inner()? + 1) }
        fn main() -> Result<(), str> { middle()?; Ok(()) }
    ";
    let error = run_for_error(src, true);
    assert_eq!(error.message(), "main returned an error: boom");
    // Innermost `?` first: inner()? inside middle, then middle()? in main.
    assert_eq!(error.notes().len(), 2);
    assert!(
        error.notes().iter().all(|note| note.contains("`?`")),
        "{:?}",
        error.notes()
    );
    // The runtime can turn tracing off.
    assert!(run_for_error(src, false).notes().is_empty());
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn std_process_spawns_and_waits_for_a_child() {
    let src = r#"
        fn main() -> Result<(), str> {
            let io = std::io;
            let child = std::process::spawn("true", [])?;
            io::println("pid > 0: {}", child.pid() > 0);
            io::println("exit code: {}", child.wait()?);
            Ok(())
        }
    "#;
    assert_eq!(run(src), Ok("pid > 0: true\nexit code: 0\n".into()));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn std_process_spawn_reports_a_missing_program() {
    let src = r#"fn main() { std::io::println("{}", std::process::spawn("this-program-does-not-exist", []).is_err()); }"#;
    assert_eq!(run(src), Ok("true\n".into()));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn std_process_kill_stops_a_running_child() {
    let src = r#"
        fn main() -> Result<(), str> {
            let child = std::process::spawn("sleep", ["5"])?;
            let still_running = child.try_wait()?;
            std::io::println("{}", still_running);
            child.kill()?;
            child.wait()?;
            Ok(())
        }
    "#;
    assert_eq!(run(src), Ok("None\n".into()));
}

#[test]
fn test_all_examples() {
    with_repo_cwd(|repo| {
        let main_xur = repo.join("example/main.xur");
        let registry = Arc::new(xur_std::registry());
        let natives = Box::new(Arc::clone(&registry));
        let (program, diags) = Program::load(
            &main_xur,
            Box::new(RealFileLoader),
            natives,
            Some(xur_std::PRELUDE),
        )
        .expect("failed to load example/main.xur");
        assert!(diags.is_empty(), "compile errors: {diags:?}");

        let output = Output::default();
        let vm = Vm::new(program, registry, Box::new(output.clone()));
        let result = vm.run_fn("test_all").expect("no test_all function");
        let printed = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();

        let value =
            result.unwrap_or_else(|e| panic!("test_all failed: {}\n{printed}", e.message()));
        let passed = match value {
            xur_runtime::Value::Int(n) => n
                .to_i64()
                .expect("test_all returned an int that doesn't fit i64"),
            other => panic!("test_all returned {other:?}, expected i64"),
        };
        assert!(
            passed > 10,
            "test_all only ran {passed} examples, expected >10"
        );
    });
}
