//! A type a native signature names is the one registered in the function's
//! own module, when modules register different types under one name.

use std::path::Path;
use std::sync::Arc;

use facet::Facet;
use xur_resolve::{ItemIndex, NativeTypeId, Program};
use xur_runtime::registry::RawSig;
use xur_runtime::{TypeDesc, Value};
use xur_span::MemoryFileLoader;

use super::Checked;
use crate::check_program;
use crate::ty::Ty;

#[derive(Facet, Debug, Clone, PartialEq)]
struct Thing {
    n: u32,
}

#[derive(Facet, Debug, Clone, PartialEq)]
struct Limit {
    max: u32,
}

/// Checks `src` with the modules `first` and `second`, each registering a
/// `Thing` of its own and a `make` whose signature returns `Thing` by name.
fn check(src: &str) -> Checked {
    let registry = Arc::new(xur_std::registry());
    let returns_thing = || RawSig::new().returns(TypeDesc::Name("Thing"));
    let mut first = registry.module("first");
    first.ty::<Thing>();
    first.raw_function_sig("make", returns_thing(), |_, _| Ok(Value::Unit));
    let mut second = registry.module("second");
    second.ty_named::<Limit>("Thing");
    second.raw_function_sig("make", returns_thing(), |_, _| Ok(Value::Unit));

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
    Checked {
        program,
        registry,
        results,
    }
}

fn native_type_of(checked: &Checked, variable: &str) -> NativeTypeId {
    match checked.results.pat_ty(checked.var_id(variable)) {
        Some(Ty::Native(id)) => *id,
        other => panic!("`{variable}` is {other:?}"),
    }
}

#[test]
fn a_named_type_is_the_one_in_the_functions_module() {
    let checked = check("fn main() { let a = first::make(); let b = second::make(); }");
    let registry = &checked.registry;
    let first = registry.type_id_in("first", "Thing").unwrap();
    let second = registry.type_id_in("second", "Thing").unwrap();
    assert_ne!(first, second);
    assert_eq!(native_type_of(&checked, "a"), first);
    assert_eq!(native_type_of(&checked, "b"), second);
}
