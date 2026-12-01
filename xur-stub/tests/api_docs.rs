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
