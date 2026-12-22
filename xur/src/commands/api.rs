//! `xur debug api`: the native modules this build provides.

use std::fmt::Write as _;
use std::io::{self, Write};

use anyhow::Result;
use xur_runtime::doc::{DocFn, DocTree, DocType};

/// The description of every native module a script run by this binary can
/// use: the standard library as it was built.
pub fn tree() -> DocTree {
    xur_runtime::doc::dump(&xur_std::registry(), &[])
}

/// Prints the native API, as a listing or as JSON.
pub fn print(json: bool) -> Result<()> {
    let tree = tree();
    let text = if json {
        let mut json = serde_json::to_string_pretty(&tree)?;
        json.push('\n');
        json
    } else {
        listing(&tree)
    };
    // A closed stdout (`xur debug api | head`) is not a failure.
    match io::stdout().lock().write_all(text.as_bytes()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(error.into()),
        _ => Ok(()),
    }
}

/// `name(first: T, second?: U, ..rest: V) -> R`
pub fn signature(function: &DocFn) -> String {
    let params: Vec<String> = function
        .params
        .iter()
        .map(|param| {
            let dots = if param.rest { ".." } else { "" };
            let optional = if param.optional && !param.rest {
                "?"
            } else {
                ""
            };
            let name = param.name.as_deref().unwrap_or("_");
            match &param.ty {
                Some(ty) => format!("{dots}{name}{optional}: {ty}"),
                None => format!("{dots}{name}{optional}"),
            }
        })
        .collect();
    let params = if function.raw && params.is_empty() {
        "..".to_owned()
    } else {
        params.join(", ")
    };
    match &function.ret {
        Some(ret) if ret != "()" => format!("{}({params}) -> {ret}", function.name),
        _ => format!("{}({params})", function.name),
    }
}

/// The tree as text: one block per module and per built-in type, one line
/// per function, field, variant and method.
pub fn listing(tree: &DocTree) -> String {
    let mut out = String::new();
    for module in &tree.modules {
        let _ = writeln!(out, "\nmodule {}", module.path);
        for function in &module.functions {
            let _ = writeln!(out, "    fn {}", signature(function));
        }
        for ty in &module.types {
            write_type(&mut out, ty);
        }
    }
    for builtin in &tree.builtins {
        let _ = writeln!(out, "\nbuiltin {}", builtin.name);
        for method in &builtin.methods {
            let _ = writeln!(out, "    fn .{}", signature(method));
        }
    }
    for (name, options) in &tree.aliases {
        let _ = writeln!(out, "\ntype {name} = {}", options.join(" | "));
    }
    out
}

fn write_type(out: &mut String, ty: &DocType) {
    let _ = writeln!(out, "    {} {}", ty.kind, ty.name);
    for field in &ty.fields {
        let _ = writeln!(out, "        {}: {}", field.name, field.ty);
    }
    for variant in &ty.variants {
        let fields: Vec<String> = variant
            .fields
            .iter()
            .map(|field| format!("{}: {}", field.name, field.ty))
            .collect();
        if fields.is_empty() {
            let _ = writeln!(out, "        {}", variant.name);
        } else {
            let _ = writeln!(out, "        {} {{ {} }}", variant.name, fields.join(", "));
        }
    }
    for function in &ty.functions {
        let _ = writeln!(out, "        fn {}", signature(function));
    }
    for method in &ty.methods {
        let _ = writeln!(out, "        fn .{}", signature(method));
    }
}
