//! Script callbacks held by native code (`XurFn`): errors they raise are
//! described with their script location.

use xur_runtime::XurFn;

use super::run_files_with;

/// A registry with `test::callback::describe(f)`: runs `f` and returns `ok`,
/// or the error it raised as `XurFn::describe_error` describes it.
fn registry() -> xur_runtime::Registry {
    let registry = xur_std::registry();
    registry.lazy_module("test::callback", |m| {
        m.named_function(
            "describe",
            &["callback"],
            |callback: XurFn<fn()>| -> String {
                match callback.call() {
                    Ok(()) => "ok".to_owned(),
                    Err(error) => callback.describe_error(&error),
                }
            },
        );
    });
    registry
}

#[test]
fn describe_error_names_the_script_line() {
    let src = r#"use std::io;
use test::callback;

fn main() {
    io::println("{}", callback::describe(|| {}));
    io::println("{}", callback::describe(|| {
        let xs = [1, 2];
        io::println("{}", xs[5]);
    }));
}
"#;
    let printed = run_files_with(registry(), &[("main.xur", src)]).unwrap();
    let mut lines = printed.lines();
    assert_eq!(lines.next(), Some("ok"));
    let described = lines.next().unwrap();
    assert!(described.contains("(at main.xur:8:"), "{described}");
}

#[test]
fn recursion_through_a_callback_hits_the_depth_limit() {
    // Each level calls back into the script from a native method. Run on a
    // stack with room for an unoptimised build's frames, so the depth limit
    // is what stops it.
    let handle = std::thread::Builder::new()
        .stack_size(8 * crate::THREAD_STACK_SIZE)
        .spawn(|| {
            let src = "
                fn deep(n: i64) -> i64 { [n].map(|x| deep(x + 1))[0] }
                fn main() { std::io::println(\"{}\", deep(0)); }";
            super::run(src)
        })
        .unwrap();
    let result = handle.join().unwrap();
    assert!(
        matches!(&result, Err(e) if e.contains("nested more than")),
        "expected a depth-limit error, got {result:?}"
    );
}
