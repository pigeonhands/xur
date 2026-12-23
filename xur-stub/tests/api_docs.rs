//! The stub API (`std::stub::*`) documents itself properly: every function and method says
//! what it takes and returns, in xur's terms. xur.sh's docs pages are built
//! from this (`xur_runtime::doc::dump`), so a registration that can't say
//! what it is shows up there as `name(..)` or `any`.

use xur_runtime::doc::{DocFn, dump};

/// Where `any` is the honest answer: values whose type depends on the
/// program (reflection, formatting arguments, parsed JSON, record fields).
const ANY_ALLOWED: &[&str] = &[
    // Field values and method calls on live game objects.
    "std::stub::il2cpp::Field",
    "std::stub::il2cpp::Method",
    "std::stub::il2cpp::HookContext",
    "std::stub::il2cpp.null",
    // A hooked call's arguments and result, of the hooked function's types.
    "std::stub::hooking::Call",
    "std::stub::coreclr",
    "std::stub::unreal",
    "std::stub::godot",
];

fn problems(owner: &str, f: &DocFn, out: &mut Vec<String>) {
    let at = format!("{owner}.{}", f.name);
    if f.raw {
        out.push(format!(
            "{at}: raw function without a signature (use *_sig)"
        ));
    }
    for (i, p) in f.params.iter().enumerate() {
        if p.name.is_none() {
            out.push(format!("{at}: parameter {i} has no name"));
        }
    }
    let types = f
        .params
        .iter()
        .filter_map(|p| p.ty.as_deref())
        .chain(f.ret.as_deref());
    for ty in types {
        let words: Vec<_> = ty
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .collect();
        if words.contains(&"_") || ty.contains('&') {
            out.push(format!("{at}: unknown or reference type `{ty}`"));
        }
        if words
            .iter()
            .any(|w| matches!(*w, "String" | "Vec" | "Box" | "Arc" | "HashMap"))
        {
            out.push(format!("{at}: Rust type name in `{ty}`"));
        }
        let allowed = ANY_ALLOWED.iter().any(|a| {
            at == *a || at.starts_with(&format!("{a}.")) || at.starts_with(&format!("{a}::"))
        });
        if words.contains(&"any") && !allowed {
            out.push(format!(
                "{at}: `any` in `{ty}` (say what it is, or allowlist it here)"
            ));
        }
    }
}

#[test]
fn every_stub_function_documents_its_signature() {
    let registry = xur_std::registry();
    xur_stub::register_modules(&registry);
    let tree = dump(&registry, &["std::test"]);
    let mut out = Vec::new();
    // std itself is checked by xur-std's own test.
    for m in tree
        .modules
        .iter()
        .filter(|m| m.path.starts_with("std::stub"))
    {
        m.functions
            .iter()
            .for_each(|f| problems(&m.path, f, &mut out));
        for t in &m.types {
            let owner = format!("{}::{}", m.path, t.name);
            t.functions
                .iter()
                .chain(&t.methods)
                .for_each(|f| problems(&owner, f, &mut out));
        }
    }
    assert!(
        out.is_empty(),
        "{} problem(s):\n{}",
        out.len(),
        out.join("\n")
    );
}

/// The type `name` of the module `path`.
#[cfg(all(feature = "hao-runtime", feature = "mono"))]
fn documented_type<'a>(
    tree: &'a xur_runtime::doc::DocTree,
    path: &str,
    name: &str,
) -> &'a xur_runtime::doc::DocType {
    let module = tree.modules.iter().find(|module| module.path == path);
    let module = module.unwrap_or_else(|| panic!("no module {path}"));
    let found = module.types.iter().find(|ty| ty.name == name);
    found.unwrap_or_else(|| panic!("no type {name} in {path}"))
}

#[cfg(all(feature = "hao-runtime", feature = "mono"))]
#[test]
fn a_managed_call_says_it_takes_text() {
    let registry = xur_std::registry();
    xur_stub::register_modules(&registry);
    let tree = dump(&registry, &["std::test"]);
    for (path, object, calls) in [
        (
            "std::stub::coreclr",
            "ManagedObject",
            &[("MethodPtr", "call")][..],
        ),
        (
            "std::stub::mono",
            "Object",
            &[("MethodPtr", "call"), ("Object", "invoke")][..],
        ),
    ] {
        let mut calls = calls.to_vec();
        for name in [
            "call_ptr",
            "call_string",
            "call_float",
            "call_void_f",
            "call_void_f64",
        ] {
            calls.push(("MethodPtr", name));
        }
        for (owner, name) in calls {
            let methods = &documented_type(&tree, path, owner).methods;
            let method = methods.iter().find(|method| method.name == name);
            let method = method.unwrap_or_else(|| panic!("no {path}::{owner}.{name}"));
            let arguments = method.params.iter().find(|param| param.rest);
            let types = arguments.and_then(|param| param.ty.as_deref()).unwrap();
            let takes = |ty: &str| types.split(" | ").any(|part| part == ty);
            assert!(
                takes("str") && takes(object),
                "{path}::{owner}.{name}: {types}"
            );
        }
        // And the runtime makes a string to keep.
        let runtime = documented_type(&tree, path, "Runtime");
        let string = runtime
            .methods
            .iter()
            .find(|method| method.name == "string");
        let string = string.unwrap_or_else(|| panic!("no {path}::Runtime.string"));
        assert_eq!(string.ret.as_deref(), Some(object), "{path}");
    }
}

#[cfg(all(feature = "hao-runtime", feature = "mono"))]
#[test]
fn a_managed_error_has_a_variant_for_a_thrown_exception() {
    let registry = xur_std::registry();
    xur_stub::register_modules(&registry);
    let tree = dump(&registry, &["std::test"]);
    for path in ["std::stub::coreclr", "std::stub::mono"] {
        let error = documented_type(&tree, path, "Error");
        let variants: Vec<String> = error
            .variants
            .iter()
            .map(|variant| {
                let fields: Vec<String> = variant
                    .fields
                    .iter()
                    .map(|field| format!("{}: {}", field.name, field.ty))
                    .collect();
                format!("{}({})", variant.name, fields.join(", "))
            })
            .collect();
        assert_eq!(
            variants,
            [
                "NotInitialized()",
                "NullPointer()",
                "Unsupported()",
                "AlreadyHooked(0: usize)",
                "Clr(0: str)",
                "Memory(0: str)",
                "Managed(type_name: str, message: str)",
            ],
            "{path}"
        );
    }
}
