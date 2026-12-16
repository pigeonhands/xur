//! `#[mono_proxy]` macro expander — generates a `from_runtime` constructor for
//! a struct that maps to a Mono class, resolving each annotated field to a
//! field offset or a method pointer once up front.
//!
//! ```text
//! #[mono_proxy(asm="RoR2", ns="RoR2", class="HealthComponent")]
//! struct HealthComponent {
//!     #[mono_field="health"] health: mono::FieldOf<f32>   // typed get/set
//!     #[mono_field="body"] body_off: i64                  // raw offset, for deref
//!     #[mono_method(name="set_godMode", params=1)] set_god_mode: mono::MethodPtr
//! }
//! // expands to: HealthComponent::from_runtime(rt) resolving all three, plus a
//! // bound view: `HealthComponent::bind(obj) -> HealthComponentBound` whose
//! // `health` field is a `mono::Field<f32>` bound to `obj`.
//! ```
//!
//! A `#[mono_field]` entry resolves a **byte offset** (via `Runtime.field_offset`)
//! and takes one of two forms, by the field's declared type:
//! - `mono::FieldOf<T>` — a typed offset. The expander also generates a bound
//!   view: `proxy.bind(obj)` returns a `{Proxy}Bound` whose matching field is a
//!   `Field<T>` bound to `obj`, so scripts write `cb.health.set(9.0)` instead of
//!   `obj.write_f32(off, 9.0)`. `bind` is non-mutating — the resolved proxy is an
//!   immutable template reused across objects; rebinding is another `bind` call.
//! - any other type (e.g. `i64`) — the raw offset, for pointer/`deref` access or
//!   hand-typed reads where a `FieldOf<T>` doesn't fit.
//!
//! Method entries store a `mono::MethodPtr` from `Runtime.find_method` and stay
//! on the unbound proxy. Hook auto-wiring is not generated — call `.hook(...)` on
//! a method field directly.

use xur_resolve::macros::{MacroError, MacroExpander, MacroField, MacroTrigger, TriggerKind};

pub(crate) struct MonoProxyExpander;

impl MacroExpander for MonoProxyExpander {
    fn expand(&self, trigger: &MacroTrigger) -> Result<String, MacroError> {
        match &trigger.kind {
            TriggerKind::Struct { name, fields } => expand_struct(name, fields, &trigger.attr_args),
            // Hook auto-wiring is not generated for Mono proxies; an `impl`
            // block carrying the attribute is left untouched.
            TriggerKind::Impl { .. } => Ok(String::new()),
        }
    }
}

enum FieldKind<'a> {
    Field { mono_name: &'a str },
    Method { mono_name: &'a str, params: &'a str },
    Plain,
}

fn expand_struct(
    name: &str,
    fields: &[MacroField],
    attr_args: &[(String, String)],
) -> Result<String, MacroError> {
    let asm = find_arg(attr_args, "asm")
        .ok_or_else(|| MacroError::new("#[mono_proxy] requires `asm` argument"))?;
    let ns = find_arg(attr_args, "ns").unwrap_or("");
    let class = find_arg(attr_args, "class")
        .ok_or_else(|| MacroError::new("#[mono_proxy] requires `class` argument"))?;
    let type_name = if ns.is_empty() {
        class.to_owned()
    } else {
        format!("{ns}.{class}")
    };

    let mut field_inits = Vec::new();
    // `#[mono_field]` entries, as `(field name, element type)`, for the bound view.
    let mut bound_fields = Vec::new();
    for field in fields {
        match classify_field(field) {
            FieldKind::Field { mono_name } => {
                let offset =
                    format!("rt.field_offset(\"{asm}\", \"{type_name}\", \"{mono_name}\")?");
                if field.ty.contains("FieldOf") {
                    // A typed field: resolved once, object-independent, `FieldOf<T>`,
                    // bound to an object for get/set. Element type from the decl.
                    let elem = element_type(&field.ty).ok_or_else(|| {
                        MacroError::new(format!(
                            "#[mono_field] field `{}` typed `FieldOf` needs an element type, got `{}`",
                            field.name, field.ty
                        ))
                    })?;
                    field_inits.push(format!(
                        "            {}: mono::field_of::<{elem}>({offset}),",
                        field.name
                    ));
                    bound_fields.push((field.name.clone(), elem.to_owned()));
                } else {
                    // A raw byte offset (e.g. `i64`), for pointer/`deref` or
                    // hand-typed access where a `FieldOf<T>` doesn't fit.
                    field_inits.push(format!("            {}: {offset},", field.name));
                }
            }
            FieldKind::Method { mono_name, params } => {
                field_inits.push(format!(
                    "            {}: rt.find_method(\"{asm}\", \"{type_name}\", \"{mono_name}\", {params})?,",
                    field.name
                ));
            }
            FieldKind::Plain => {
                field_inits.push(format!(
                    "            {}: {}::default(),",
                    field.name, field.ty
                ));
            }
        }
    }

    let field_inits_str = field_inits.join("\n");
    let mut out = format!(
        r#"impl {name} {{
    fn from_runtime(rt: mono::Runtime) -> Result<{name}> {{
        Ok({name} {{
{field_inits_str}
        }})
    }}
}}"#
    );

    // When the proxy has fields, generate a bound view: `proxy.bind(obj)` returns
    // a `{name}Bound` whose fields are `Field<T>` bound to `obj`. Non-mutating —
    // the resolved proxy is an immutable template reused across objects; rebinding
    // is just another `bind` call. Methods stay on the unbound proxy.
    if !bound_fields.is_empty() {
        let bound = format!("{name}Bound");
        let decls: String = bound_fields
            .iter()
            .map(|(n, t)| format!("    {n}: mono::Field<{t}>\n"))
            .collect();
        let binds: String = bound_fields
            .iter()
            .map(|(n, _)| format!("            {n}: self.{n}.bind(obj),\n"))
            .collect();
        out.push_str(&format!(
            "\n\nstruct {bound} {{\n{decls}}}\n\nimpl {name} {{\n    fn bind(self, obj: mono::Object) -> {bound} {{\n        {bound} {{\n{binds}        }}\n    }}\n}}"
        ));
    }

    Ok(out)
}

/// Extracts `T` from a `FieldOf<T>` field type string, e.g. `mono::FieldOf<f32>`
/// -> `f32`. Returns `None` when the type carries no `<…>`.
fn element_type(ty: &str) -> Option<&str> {
    let start = ty.find('<')? + 1;
    let end = ty.rfind('>')?;
    (start < end).then(|| ty[start..end].trim())
}

fn classify_field(field: &MacroField) -> FieldKind<'_> {
    for attr in &field.attrs {
        match attr.name.as_str() {
            "mono_field" => {
                let mono_name = attr.value_or_name_arg().unwrap_or(field.name.as_str());
                return FieldKind::Field { mono_name };
            }
            "mono_method" => {
                let mono_name = attr.value_or_name_arg().unwrap_or(field.name.as_str());
                let params = attr.arg_or("params", "0");
                return FieldKind::Method { mono_name, params };
            }
            _ => {}
        }
    }
    FieldKind::Plain
}

fn find_arg<'a>(args: &'a [(String, String)], key: &str) -> Option<&'a str> {
    args.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}
