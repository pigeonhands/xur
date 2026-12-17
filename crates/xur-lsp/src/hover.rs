use xur_ast::{FnRetTy, PatKind, VariantData};
use xur_bytecode::{ItemIndex, ItemRef, type_name};
use xur_resolve::{DefKind, Res, Resolutions};
use xur_runtime::Registry;
use xur_span::SourceMap;

pub fn describe(
    res: Res,
    resolutions: &Resolutions,
    items: &ItemIndex,
    registry: &Registry,
    sm: &SourceMap,
) -> String {
    match res {
        Res::Def(DefKind::Fn, def) => {
            if let Some(ItemRef::Fn { item, .. }) = items.get(def) {
                let name = resolutions.def_path(def);
                let params: Vec<String> = item
                    .decl
                    .inputs
                    .iter()
                    .map(|p| {
                        let ty = type_name(resolutions, &p.ty);
                        if let PatKind::Ident(ident) = &p.pat.kind {
                            format!("{ident}: {ty}")
                        } else {
                            ty
                        }
                    })
                    .collect();
                let ret = match &item.decl.output {
                    FnRetTy::Ty(ty) => format!(" -> {}", type_name(resolutions, ty)),
                    FnRetTy::Default(_) => String::new(),
                };
                format!("fn {name}({}){ret}", params.join(", "))
            } else {
                resolutions.describe(res, sm)
            }
        }
        Res::Def(DefKind::NativeFn(id), def) => {
            let name = resolutions.def_path(def);
            let native_fn = registry.function(id);
            if let Some(sig) = native_fn.signature.as_ref() {
                let params: Vec<String> = sig
                    .param_types
                    .iter()
                    .enumerate()
                    .map(|(i, desc)| {
                        let ty = registry.type_desc_name(desc);
                        if let Some(pname) = native_fn.param_names.get(i)
                            && !pname.is_empty()
                        {
                            return format!("{pname}: {ty}");
                        }
                        ty
                    })
                    .collect();
                let ret = registry.type_desc_name(&sig.ret_type);
                if ret == "()" {
                    format!("fn {name}({})", params.join(", "))
                } else {
                    format!("fn {name}({}) -> {ret}", params.join(", "))
                }
            } else if let Some(raw) = native_fn.raw_sig.as_ref() {
                format!("fn {name}{}", raw_signature(raw, registry))
            } else {
                format!("fn {name}(..)")
            }
        }
        Res::Def(DefKind::Struct | DefKind::NativeType(_), def) => {
            let name = resolutions.defs.get(def).name;
            if let Some(fields) = items.named_fields(def) {
                if fields.is_empty() {
                    format!("struct {name}")
                } else {
                    let fields_str: Vec<String> = fields
                        .iter()
                        .map(|f| {
                            let ty = type_name(resolutions, &f.ty);
                            if let Some(ident) = f.ident {
                                format!("    {ident}: {ty}")
                            } else {
                                format!("    {ty}")
                            }
                        })
                        .collect();
                    format!("struct {name} {{\n{}\n}}", fields_str.join("\n"))
                }
            } else if let Some(fields) = items.fields(def) {
                let types: Vec<String> = fields
                    .iter()
                    .map(|f| type_name(resolutions, &f.ty))
                    .collect();
                format!("struct {name}({})", types.join(", "))
            } else {
                format!("struct {name}")
            }
        }
        Res::Def(DefKind::Variant | DefKind::NativeVariant(_), def) => {
            let data = resolutions.defs.get(def);
            let variant_name = data.name;
            let enum_name = data
                .parent
                .map(|p| resolutions.defs.get(p).name.to_string())
                .unwrap_or_default();
            if let Some(ItemRef::Ctor { data: vdata, .. }) = items.get(def) {
                match vdata {
                    VariantData::Unit => format!("{enum_name}::{variant_name}"),
                    VariantData::Struct(fields) => {
                        let fields_str: Vec<String> = fields
                            .iter()
                            .map(|f| {
                                let ty = type_name(resolutions, &f.ty);
                                if let Some(ident) = f.ident {
                                    format!("{ident}: {ty}")
                                } else {
                                    ty
                                }
                            })
                            .collect();
                        format!(
                            "{enum_name}::{variant_name} {{ {} }}",
                            fields_str.join(", ")
                        )
                    }
                    VariantData::Tuple(fields) => {
                        let types: Vec<String> = fields
                            .iter()
                            .map(|f| type_name(resolutions, &f.ty))
                            .collect();
                        format!("{enum_name}::{variant_name}({})", types.join(", "))
                    }
                }
            } else {
                format!("{enum_name}::{variant_name}")
            }
        }
        Res::Def(DefKind::Enum, def) => {
            let name = resolutions.defs.get(def).name;
            let variants = resolutions.scope_entries(def, xur_resolve::Namespace::Value);
            if variants.is_empty() {
                format!("enum {name}")
            } else {
                let variant_names: Vec<String> = variants
                    .iter()
                    .map(|(sym, _)| format!("    {sym}"))
                    .collect();
                format!("enum {name} {{\n{}\n}}", variant_names.join("\n"))
            }
        }
        _ => resolutions.describe(res, sm),
    }
}

/// The facet `///` doc comment for a hovered reflected type or enum variant, as
/// Markdown prose to render below the signature (outside the code fence). `None`
/// for non-reflected items — user-source types and free functions/methods have no
/// facet shape to read docs from.
pub fn doc_for(res: Res, resolutions: &Resolutions, registry: &Registry) -> Option<String> {
    match res {
        Res::Def(DefKind::NativeType(id), _) => registry.type_doc(id),
        Res::Def(DefKind::NativeVariant(id), def) => {
            let name = resolutions.defs.get(def).name;
            registry.variant_doc(id, name.as_str())
        }
        _ => None,
    }
}

/// `(a: T, b?: U, ..rest: V) -> R` for a raw function's declared signature.
pub fn raw_signature(sig: &xur_runtime::registry::RawSig, registry: &Registry) -> String {
    let params: Vec<String> = sig
        .params
        .iter()
        .map(|p| {
            let dots = if p.rest { ".." } else { "" };
            let opt = if p.optional && !p.rest { "?" } else { "" };
            format!("{dots}{}{opt}: {}", p.name, registry.type_desc_name(&p.ty))
        })
        .collect();
    match &sig.ret {
        Some(ret) => format!(
            "({}) -> {}",
            params.join(", "),
            registry.type_desc_name(ret)
        ),
        None => format!("({})", params.join(", ")),
    }
}
