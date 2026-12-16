//! `#[mono_proxy]` macro expander — generates a `from_runtime` constructor for
//! a struct that maps to a Mono class, resolving each annotated field to a
//! field offset or a method pointer once up front.
//!
//! ```text
//! #[mono_proxy(asm="RoR2", ns="RoR2", class="HealthComponent")]
//! struct HealthComponent {
//!     #[mono_field="health"] health_off: i64
//!     #[mono_method(name="set_godMode", params=1)] set_god_mode: mono::MethodPtr
//! }
//! // expands to: HealthComponent::from_runtime(rt) resolving both.
//! ```
//!
//! Unlike `#[il2cpp_proxy]`, field entries store the **byte offset** (an `i64`
//! from `Runtime.field_offset`) rather than a field handle, matching the Mono
//! binding's offset-based object access. Method entries store a
//! `mono::MethodPtr` from `Runtime.find_method`. Hook auto-wiring is not
//! generated — call `.hook(...)` on a method field directly.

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
    for field in fields {
        match classify_field(field) {
            FieldKind::Field { mono_name } => {
                field_inits.push(format!(
                    "            {}: rt.field_offset(\"{asm}\", \"{type_name}\", \"{mono_name}\")?,",
                    field.name
                ));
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
    Ok(format!(
        r#"impl {name} {{
    fn from_runtime(rt: mono::Runtime) -> Result<{name}> {{
        Ok({name} {{
{field_inits_str}
        }})
    }}
}}"#
    ))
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
