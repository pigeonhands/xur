//! The kind of each error the VM raises itself.

use std::path::Path;
use std::sync::Arc;

use xur_resolve::Program;
use xur_runtime::RuntimeErrorKind;
use xur_span::MemoryFileLoader;

use super::Output;
use crate::Vm;

/// The kind of the error `main` of `src` stops with.
fn kind_of(src: &str) -> RuntimeErrorKind {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let vm = Vm::new(program, registry, Box::new(Output::default()));
    vm.run_main().unwrap_err().kind()
}

#[test]
fn errors_have_a_kind() {
    use RuntimeErrorKind::*;
    let no_match = "fn main() { match 3 { 1 => {}, 2 => {} } }";
    assert_eq!(kind_of(no_match), NoMatch);
    assert_eq!(kind_of("fn main() { let Some(x) = None; }"), NoMatch);
    assert_eq!(kind_of("fn main() { let x: str = 1; }"), Type);
    assert_eq!(kind_of("fn main() { 1 + \"a\"; }"), Type);
    assert_eq!(kind_of("fn main() { let f = 1; f(); }"), Type);
    assert_eq!(kind_of("fn main() { [1].nope(); }"), Type);
    assert_eq!(
        kind_of("fn f(a: i64) {} fn main() { let g = f; g(); }"),
        Type
    );
    assert_eq!(kind_of("fn main() { let zero = 0; 1 / zero; }"), Arithmetic);
    assert_eq!(kind_of("fn main() { let zero = 0; 1 % zero; }"), Arithmetic);
    assert_eq!(kind_of("fn main() { [1, 2][5]; }"), Index);
    assert_eq!(kind_of("fn main() { [1, 2][0..9]; }"), Index);
    assert_eq!(
        kind_of("fn main() { let m = #{\"a\": 1}; m[\"b\"]; }"),
        Index
    );
    let import = "fn main() { let name = \"missing.xur\"; std::import(name); }";
    assert_eq!(kind_of(import), Import);
    let recursion = "fn f() { f() } fn main() { f() }";
    let handle = std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK_SIZE)
        .spawn(move || kind_of(recursion))
        .unwrap();
    assert_eq!(handle.join().unwrap(), DepthExceeded);
}
