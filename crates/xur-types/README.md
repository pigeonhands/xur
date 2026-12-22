# xur-types

[![crates.io](https://img.shields.io/crates/v/xur-types)](https://crates.io/crates/xur-types)
[![docs.rs](https://img.shields.io/docsrs/xur-types)](https://docs.rs/xur-types)
[![license](https://img.shields.io/crates/l/xur-types)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

Static type inference for the [Xur](https://github.com/pigeonhands/xur)
language.

Xur checks types as values arrive at runtime, so a program needs no static
types to run. This crate infers them for tools: every expression and
pattern gets a type, and where the program writes a type, a value that
cannot be one is reported.

## Usage

```rust
use std::path::Path;
use std::sync::Arc;

use xur_resolve::{ItemIndex, Program};
use xur_span::MemoryFileLoader;
use xur_types::DisplayCx;

let source = "fn greeting() { \"hello\" }\nfn main() { let text = greeting(); }";
let registry = Arc::new(xur_std::registry());
let (program, diags) = Program::load(
    Path::new("main.xur"),
    Box::new(MemoryFileLoader::new([("main.xur", source)])),
    Box::new(Arc::clone(&registry)),
    Some(xur_std::PRELUDE),
)
.unwrap();
assert!(diags.is_empty());

let items = ItemIndex::new(&program);
let types = xur_types::check_program(&program, &items, &registry);
assert!(types.errors.is_empty());

// The type of the variable `text`, which the program never writes.
let resolutions = program.resolutions();
let (binding, _) = resolutions
    .local_bindings()
    .find(|(_, name)| name.name.as_str() == "text")
    .unwrap();
let cx = DisplayCx {
    resolutions,
    natives: &registry,
};
let ty = types.pat_ty(binding).unwrap();
assert_eq!(ty.display(&cx).to_string(), "str");
```

## Native functions

The checker asks a `NativeSignatures` what the native functions and types
of the program are: a function's parameters and return type, a type's
fields and methods. The runtime's registry (`xur_runtime::Registry`, as
above) is one; implement the trait to check a program against signatures
from anywhere else:

```rust
use xur_resolve::{NativeFnId, NativeTypeId, PrimTy};
use xur_types::{BuiltinReceiver, NativeSignature, NativeSignatures, NativeTy};

/// One native function, `shout(text: str) -> str`.
struct Host;

impl NativeSignatures for Host {
    fn function(&self, _function: NativeFnId) -> NativeSignature {
        let text = NativeTy::Prim(PrimTy::Str);
        NativeSignature::typed([("text", text.clone())], text)
    }
    fn type_name(&self, _ty: NativeTypeId) -> String {
        unreachable!("the host has no types")
    }
    fn type_named(&self, _name: &str) -> Option<NativeTypeId> {
        None
    }
    fn type_fields(&self, _ty: NativeTypeId) -> Option<Vec<String>> {
        None
    }
    fn type_field(&self, _ty: NativeTypeId, _name: &str) -> Option<NativeTy> {
        None
    }
    fn type_methods(&self, _ty: NativeTypeId) -> Vec<String> {
        Vec::new()
    }
    fn type_function(&self, _ty: NativeTypeId, _name: &str) -> Option<NativeFnId> {
        None
    }
    fn builtin_method(&self, _receiver: BuiltinReceiver, _name: &str) -> Option<NativeFnId> {
        None
    }
    fn builtin_methods(&self, _receiver: BuiltinReceiver) -> Vec<String> {
        Vec::new()
    }
}

let signature = Host.function(NativeFnId(0));
assert_eq!(signature.param_names, ["text"]);
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace; the `xur`
crate re-exports it.
