# xur-jit

[![crates.io](https://img.shields.io/crates/v/xur-jit)](https://crates.io/crates/xur-jit)
[![docs.rs](https://img.shields.io/docsrs/xur-jit)](https://docs.rs/xur-jit)
[![license](https://img.shields.io/crates/l/xur-jit)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

A JIT compiler for the bytecode of the
[Xur](https://github.com/pigeonhands/xur) language, on
[Cranelift](https://docs.rs/cranelift).

It compiles a function together with the functions it calls, so calls between
them are native calls. Numbers, `bool`s and control flow become native code;
strings, lists, structs and other heap values stay the VM's, and compiled code
asks it for each operation on them. A function that uses something the JIT
doesn't compile is left to the interpreter as a whole, with a `Reject` that says
why.

A *pure scalar kernel* — all numbers, `bool`s and control flow, with no heap
value, no call and no op that traps through the VM — can also be lifted out on
its own: `Jit::emit_standalone` compiles it to a standalone,
position-independent machine-code blob with a natural C ABI (`extern "C"
fn(args) -> ret`), callable without the VM.

## Usage

To run programs, use it through `xur-vm`, whose `jit` feature decides which
functions to compile and supplies the helpers their code calls:

```toml
[dependencies]
xur-vm = { version = "0.2", features = ["jit"] }
```

On its own the crate says what it would do with a function. A `FnSource` hands
it the bytecode:

```rust
use std::path::Path;
use std::sync::Arc;

use strum::IntoEnumIterator;
use xur_bytecode::{Function, ItemIndex, fold_copies, lower};
use xur_jit::{FnSource, Helper, Jit, ValueLayout};
use xur_resolve::{DefId, DefKind, Namespace, NativeModule, Program, Res};
use xur_span::{MemoryFileLoader, Symbol};

/// The functions of a program, lowered when the JIT asks for them.
struct Functions<'a> {
    program: &'a Program,
    items: &'a ItemIndex,
}

impl FnSource for Functions<'_> {
    fn get(&self, def: u32) -> Option<Arc<Function>> {
        let (mut function, _) = lower(self.program, self.items, DefId::from_u32(def))?;
        fold_copies(&mut function);
        Some(Arc::new(function))
    }
}

let source = "
    fn double(n: i64) -> i64 { n * 2 }
    fn quadruple(n: i64) -> i64 { double(double(n)) }
    fn whole(x: f64) -> i64 { x as i64 }";
let (program, diagnostics) = Program::load(
    Path::new("main.xur"),
    Box::new(MemoryFileLoader::new([("main.xur", source)])),
    Box::new(Vec::<NativeModule>::new()),
    None,
)
.unwrap();
assert!(diagnostics.is_empty());
let functions = Functions { program: &program, items: &ItemIndex::new(&program) };
let id_of = |name| {
    let resolutions = program.resolutions();
    let root = resolutions.module_def(program.krate.root);
    match resolutions.lookup(root, Namespace::Value, Symbol::intern(name)) {
        Some(Res::Def(DefKind::Fn, id)) => id.as_u32(),
        _ => panic!("`{name}` is a function"),
    }
};

// The VM gives the address of each helper compiled code calls. Nothing is
// compiled here, so none is called.
let helpers: Vec<_> = Helper::iter().map(|helper| (helper.name(), std::ptr::null())).collect();
let jit = Jit::new(&helpers, ValueLayout::of::<u64, Result<u64, String>>()).unwrap();

// A function is compiled together with those it calls.
let verdicts = jit.explain(id_of("quadruple"), &functions);
assert_eq!(verdicts.len(), 2);
assert!(verdicts.iter().all(|(_, verdict)| verdict.is_ok()));

let verdicts = jit.explain(id_of("whole"), &functions);
let reason = verdicts[0].1.as_ref().unwrap_err();
assert_eq!(reason.to_string(), "an `as` cast from f64");
```

`Jit::compile_group` and `Jit::compile_closure` compile, `Jit::emit_standalone`
emits a pure scalar function as a standalone code blob, `JitOptions` sets the
optimisation level and the size of a group, and `Jit::set_ir_sink` hands out the
generated IR. The
[project README](https://github.com/pigeonhands/xur#jit-experimental) describes
the JIT from a script's side: the `#[jit]` attributes, when a function is
compiled, and every reason one is not.

Part of the [Xur](https://github.com/pigeonhands/xur) workspace.
