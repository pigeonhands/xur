//! A description of everything a [`Registry`] provides, for generated API
//! docs: every module (lazy ones expanded), its functions with parameter
//! names and types and return types, its types with their fields, variants,
//! methods and Rust doc comments, and the methods of the built-in types.
//!
//! [`dump`] builds a [`DocTree`]; with the `serde` feature it serializes, so
//! a tool can write it out as JSON.

use std::collections::BTreeMap;

use facet::{PointerType, StructType, Type, UserType};

use xur_resolve::{NativeFnId, NativeTypeId};
use xur_span::SpecialIdent;

use crate::BuiltinType;
use crate::TypeDesc;
use crate::registry::{ALIAS_INLINE_MAX, Registry};

/// Everything a registry provides.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct DocTree {
    /// Every module, sorted by path, including modules with no items of
    /// their own (they still group submodules).
    pub modules: Vec<DocModule>,
    /// The methods of built-in values (`str`, `list`, `bytes`, ...).
    pub builtins: Vec<DocBuiltin>,
    /// Named unions signatures show by name (`TypeName`), with the types
    /// each accepts.
    pub aliases: BTreeMap<String, Vec<String>>,
}

/// One module, `std::fs` say.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct DocModule {
    /// The full path, `std::re::pe`.
    pub path: String,
    pub functions: Vec<DocFn>,
    pub types: Vec<DocType>,
}

/// A function or method.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct DocFn {
    pub name: String,
    /// The parameters after the receiver, for a method. Empty for a raw
    /// function that names none (see `raw`).
    pub params: Vec<DocParam>,
    /// The return type, when known.
    pub ret: Option<String>,
    /// Whether it works on Xur values directly: it may take arguments its
    /// `params` don't list, of any type.
    pub raw: bool,
}

/// A parameter.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct DocParam {
    pub name: Option<String>,
    pub ty: Option<String>,
    /// Whether it may be left out (only trailing parameters can be).
    pub optional: bool,
    /// Whether it takes any number of further arguments (the last only).
    pub rest: bool,
}

/// A native type.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct DocType {
    pub name: String,
    /// `struct`, `enum` or `opaque`.
    pub kind: &'static str,
    /// The Rust doc comment on the type, if any.
    pub doc: Option<String>,
    pub fields: Vec<DocField>,
    pub variants: Vec<DocVariant>,
    /// Associated functions, `Type::name(..)`.
    pub functions: Vec<DocFn>,
    /// Methods, `value.name(..)`, without the receiver.
    pub methods: Vec<DocFn>,
}

/// A struct field, or a field of an enum variant.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct DocField {
    pub name: String,
    pub ty: String,
    pub doc: Option<String>,
}

/// An enum variant.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct DocVariant {
    pub name: String,
    pub fields: Vec<DocField>,
    pub doc: Option<String>,
}

/// The methods of one kind of built-in value.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct DocBuiltin {
    /// `str`, `list`, ...
    pub name: String,
    pub methods: Vec<DocFn>,
}

const BUILTINS: [BuiltinType; 12] = [
    BuiltinType::Bool,
    BuiltinType::Int,
    BuiltinType::Float,
    BuiltinType::Str,
    BuiltinType::Tuple,
    BuiltinType::List,
    BuiltinType::Map,
    BuiltinType::Bytes,
    BuiltinType::Ptr,
    BuiltinType::Range,
    BuiltinType::Record,
    BuiltinType::Struct,
];

/// Describes everything `registry` provides, expanding lazy modules. Modules
/// whose path starts with one of `skip` (`std::test`, say) are left out.
pub fn dump(registry: &Registry, skip: &[&str]) -> DocTree {
    let mut modules = Vec::new();
    for root in registry.decls() {
        walk(registry, Vec::new(), root, skip, &mut modules);
    }
    modules.sort_by(|a, b| a.path.cmp(&b.path));
    let builtins = BUILTINS
        .iter()
        .filter_map(|&ty| {
            let mut methods: Vec<_> = registry
                .builtin_methods(ty)
                .iter()
                .filter_map(|name| registry.builtin_method(ty, name))
                .map(|id| describe_fn(registry, id, Receiver::Excluded))
                .collect();
            methods.sort_by(|a, b| a.name.cmp(&b.name));
            (!methods.is_empty()).then(|| DocBuiltin {
                name: ty.to_string(),
                methods,
            })
        })
        .collect();
    DocTree {
        modules,
        builtins,
        aliases: aliases(registry),
    }
}

/// Every named union some signature shows by name, with its options.
fn aliases(registry: &Registry) -> BTreeMap<String, Vec<String>> {
    fn visit(registry: &Registry, desc: &TypeDesc, out: &mut BTreeMap<String, Vec<String>>) {
        match desc {
            TypeDesc::Alias(name, options) => {
                if options.len() > ALIAS_INLINE_MAX {
                    out.entry((*name).to_string()).or_insert_with(|| {
                        options.iter().map(|o| registry.type_desc_name(o)).collect()
                    });
                }
                options.iter().for_each(|o| visit(registry, o, out));
            }
            TypeDesc::Generic(_, items) | TypeDesc::Union(items) | TypeDesc::Tuple(items) => {
                items.iter().for_each(|o| visit(registry, o, out));
            }
            TypeDesc::Fn { params, ret } => {
                params.iter().for_each(|o| visit(registry, o, out));
                visit(registry, ret, out);
            }
            TypeDesc::Callback { ret } => visit(registry, ret, out),
            TypeDesc::Applied(base, args) => {
                visit(registry, base, out);
                args.iter().for_each(|o| visit(registry, o, out));
            }
            TypeDesc::Shape(_)
            | TypeDesc::Name(_)
            | TypeDesc::Param(_)
            | TypeDesc::Native(_)
            | TypeDesc::Never
            | TypeDesc::Unknown => {}
        }
    }
    let mut out = BTreeMap::new();
    for i in 0..registry.function_count() {
        let f = registry.function(NativeFnId(i as u32));
        if let Some(sig) = &f.signature {
            sig.param_types
                .iter()
                .for_each(|t| visit(registry, t, &mut out));
            visit(registry, &sig.ret_type, &mut out);
        }
        if let Some(raw) = &f.raw_sig {
            raw.params
                .iter()
                .for_each(|p| visit(registry, &p.ty, &mut out));
            if let Some(ret) = &raw.ret {
                visit(registry, ret, &mut out);
            }
        }
    }
    out
}

fn walk(
    registry: &Registry,
    mut path: Vec<String>,
    module: xur_resolve::NativeModule,
    skip: &[&str],
    out: &mut Vec<DocModule>,
) {
    path.push(module.name.clone());
    let joined = path.join("::");
    if skip
        .iter()
        .any(|s| joined == *s || joined.starts_with(&format!("{s}::")))
    {
        return;
    }
    let module = if module.lazy {
        registry.expand(&path)
    } else {
        module
    };
    let mut functions: Vec<_> = module
        .functions
        .iter()
        .map(|decl| describe_fn(registry, decl.id, Receiver::None))
        .collect();
    functions.sort_by(|a, b| a.name.cmp(&b.name));
    let mut types: Vec<_> = module
        .types
        .iter()
        .map(|decl| describe_type(registry, decl.id, &decl.functions))
        .collect();
    types.sort_by(|a, b| a.name.cmp(&b.name));
    out.push(DocModule {
        path: joined,
        functions,
        types,
    });
    for child in module.modules {
        walk(registry, path.clone(), child, skip, out);
    }
}

/// Whether a function's signature starts with a receiver to leave out.
#[derive(Clone, Copy, PartialEq)]
enum Receiver {
    /// A function: every parameter is listed.
    None,
    /// A native type's method: the signature's first parameter is `self`.
    Included,
    /// A built-in type's method: the signature has no receiver.
    Excluded,
}

fn describe_fn(registry: &Registry, id: NativeFnId, receiver: Receiver) -> DocFn {
    let f = registry.function(id);
    let skip = usize::from(receiver == Receiver::Included);
    let name_at = |i: usize| {
        f.param_names
            .get(i)
            .filter(|n| !n.is_empty() && n.as_str() != "_")
            .cloned()
    };
    let params = match (&f.signature, &f.raw_sig) {
        (None, Some(raw)) => raw
            .params
            .iter()
            .map(|p| DocParam {
                name: Some(p.name.to_string()),
                ty: Some(registry.type_desc_name(&p.ty)),
                optional: p.optional,
                rest: p.rest,
            })
            .collect(),
        (Some(sig), _) => sig
            .param_types
            .iter()
            .enumerate()
            .skip(skip)
            .map(|(i, ty)| DocParam {
                name: name_at(i),
                ty: Some(registry.type_desc_name(ty)),
                optional: i >= sig.required && !sig.is_rest(i),
                rest: sig.is_rest(i),
            })
            .collect(),
        (None, None) => (skip..f.param_names.len())
            .map(|i| DocParam {
                name: name_at(i),
                ty: None,
                optional: false,
                rest: false,
            })
            .collect(),
    };
    DocFn {
        name: f.name.clone(),
        params,
        ret: registry.native_return_name(id),
        raw: f.signature.is_none() && f.raw_sig.is_none(),
    }
}

fn describe_type(
    registry: &Registry,
    id: NativeTypeId,
    decls: &[xur_resolve::NativeFnDecl],
) -> DocType {
    let shape = registry.type_shape(id);
    let mut functions = Vec::new();
    let mut methods = Vec::new();
    for decl in decls {
        let f = registry.function(decl.id);
        let is_method = match &f.signature {
            // Taking the type, or a reference to it, first.
            Some(sig) => sig.params.first().is_some_and(|first| {
                *first == shape
                    || matches!(first.ty, Type::Pointer(PointerType::Reference(p)) if p.target() == shape)
            }),
            None => f.param_names.first().is_some_and(|n| n == SpecialIdent::SelfValue.as_ref()),
        };
        if is_method {
            methods.push(describe_fn(registry, decl.id, Receiver::Included));
        } else {
            functions.push(describe_fn(registry, decl.id, Receiver::None));
        }
    }
    functions.sort_by(|a, b| a.name.cmp(&b.name));
    methods.sort_by(|a, b| a.name.cmp(&b.name));
    let (kind, fields, variants) = match shape.ty {
        Type::User(UserType::Struct(st)) => ("struct", fields_of(registry, &st), Vec::new()),
        Type::User(UserType::Enum(en)) => (
            "enum",
            Vec::new(),
            en.variants
                .iter()
                .map(|v| DocVariant {
                    name: v.name.to_string(),
                    fields: fields_of(registry, &v.data),
                    doc: doc_text(v.doc),
                })
                .collect(),
        ),
        _ => ("opaque", Vec::new(), Vec::new()),
    };
    DocType {
        name: registry.type_name(id),
        kind,
        doc: doc_text(shape.doc),
        fields,
        variants,
        functions,
        methods,
    }
}

fn fields_of(registry: &Registry, st: &StructType) -> Vec<DocField> {
    st.fields
        .iter()
        .map(|field| DocField {
            name: field.name.to_string(),
            ty: registry.shape_xur_name(field.shape()),
            doc: doc_text(field.doc),
        })
        .collect()
}

/// Joins a doc comment's lines (each with its leading space) into text.
pub(crate) fn doc_text(lines: &[&str]) -> Option<String> {
    let text = lines
        .iter()
        .map(|line| line.strip_prefix(' ').unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use facet::Facet;

    use super::*;
    use crate::{OptionalArg, Rest, XurStr};

    /// A counter.
    #[derive(Facet, Clone)]
    struct Counter {
        /// The count.
        n: i64,
    }

    fn registry() -> Registry {
        let registry = Registry::new();
        registry.module("app").named_function(
            "greet",
            &["name", "times"],
            |n: XurStr, _t: OptionalArg<i64>| n.to_string(),
        );
        registry
            .module("app")
            .ty::<Counter>()
            .named_function("new", &["n"], |n: i64| Counter { n })
            .named_method("add", &["by"], |c: &Counter, by: i64| c.n + by)
            .named_function("double", &["c"], |c: &Counter| c.n * 2);
        registry.lazy_module("app::later", |m| {
            m.named_function("go", &["x"], |x: f64| x);
        });
        registry.module("app").raw_function_sig(
            "format",
            crate::registry::RawSig::new()
                .param("template", TypeDesc::STR)
                .rest("args", TypeDesc::ANY)
                .returns(TypeDesc::STR),
            |_, _| Ok(crate::Value::Unit),
        );
        registry.lazy_module("app::test", |m| {
            m.function("hidden", || 1i64);
        });
        registry.builtin(BuiltinType::Str).named_method(
            "shout",
            &["suffix"],
            |s: &str, suffix: XurStr| format!("{}{}", s.to_uppercase(), &*suffix),
        );
        registry
    }

    #[test]
    fn dumps_modules_functions_types_and_builtins() {
        let tree = dump(&registry(), &["app::test"]);
        let paths: Vec<_> = tree.modules.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths, ["app", "app::later"]);

        let app = &tree.modules[0];
        let format = &app.functions[0];
        assert_eq!(format.name, "format");
        assert!(!format.raw);
        assert_eq!(format.ret.as_deref(), Some("str"));
        assert!(format.params[1].rest);
        let greet = &app.functions[1];
        assert_eq!(greet.name, "greet");
        assert_eq!(
            greet.params,
            [
                DocParam {
                    name: Some("name".into()),
                    ty: Some("str".into()),
                    optional: false,
                    rest: false,
                },
                DocParam {
                    name: Some("times".into()),
                    ty: Some("i64".into()),
                    optional: true,
                    rest: false,
                },
            ]
        );
        assert_eq!(greet.ret.as_deref(), Some("str"));

        let counter = &app.types[0];
        assert_eq!(counter.kind, "struct");
        assert_eq!(counter.doc.as_deref(), Some("A counter."));
        assert_eq!(counter.fields[0].ty, "i64");
        assert_eq!(counter.fields[0].doc.as_deref(), Some("The count."));
        assert_eq!(counter.functions[0].name, "new");
        // A function taking `&Counter` first is a method too.
        assert_eq!(counter.methods[1].name, "double");
        assert!(counter.methods[1].params.is_empty());
        let add = &counter.methods[0];
        assert_eq!(add.name, "add");
        assert_eq!(add.params.len(), 1);
        assert_eq!(add.params[0].name.as_deref(), Some("by"));

        assert_eq!(tree.modules[1].functions[0].name, "go");

        let str_methods = &tree
            .builtins
            .iter()
            .find(|b| b.name == "str")
            .unwrap()
            .methods;
        assert_eq!(str_methods[0].name, "shout");
        assert_eq!(str_methods[0].params[0].name.as_deref(), Some("suffix"));
    }

    #[test]
    fn a_rest_parameter_is_shown_as_one() {
        let registry = Registry::new();
        registry.module("app").named_function(
            "sum",
            &["first", "others"],
            |first: i64, others: Rest<i64>| first + others.0.len() as i64,
        );
        let tree = dump(&registry, &[]);
        assert_eq!(
            tree.modules[0].functions[0].params[1],
            DocParam {
                name: Some("others".into()),
                ty: Some("i64".into()),
                optional: false,
                rest: true,
            }
        );
    }
}
