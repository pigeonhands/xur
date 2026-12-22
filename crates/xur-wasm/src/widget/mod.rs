//! Widgets: a script's `web_widget` function, shown by the page as a form
//! built from its parameter types and called with what the user entered.
//!
//! [`schema`] turns the function's signature into a description of the form
//! (one [`Field`] per parameter, struct fields grouped under it, lists as
//! tables, `web::Slider<u8>` as a slider, ...); [`arguments`] turns the
//! form's values, as JSON, back into the values the function takes.

use std::collections::BTreeMap;

use facet::Shape;
use serde::Serialize;
use serde_json::Value as Json;
use xur::bytecode::TypeSig;
use xur::resolve::{DefId, DefKind, Resolutions};
use xur::runtime::Registry;

mod arguments;
mod schema;
#[cfg(test)]
mod tests;

pub use arguments::arguments;
pub use schema::schema;

/// The function a widget script defines.
pub const WIDGET_FN: &str = "web_widget";

/// One form field: a parameter, or a field of a struct.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Field {
    pub name: String,
    /// What to call it: `#[label("...")]`, or its name.
    pub label: String,
    /// `#[placeholder("...")]`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// `#[default(...)]`, as the JSON value the control starts with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Json>,
    /// What it's for: its `///` doc comment (a script's or a Rust type's).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    pub input: Input,
}

/// The control for a value, by its type.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Input {
    /// A whole number in `min..=max` (the type's range, or `#[range]`).
    Int {
        ty: String,
        min: f64,
        max: f64,
    },
    Float,
    Bool,
    Str,
    /// `bytes`, typed as hex.
    Bytes,
    /// A map from strings to values, edited as JSON.
    Map,
    /// Rows that can be added and removed, each an `of`. A list of enums is
    /// `ordered` by `#[ordered]`: its variants are in that order, and a
    /// variant ticked goes in its place rather than last.
    List {
        of: Box<Input>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        ordered: bool,
    },
    Tuple {
        items: Vec<Input>,
    },
    /// A group of fields.
    Struct {
        name: String,
        fields: Vec<Field>,
    },
    /// One of an enum's variants: a script enum's unit variants, or any of
    /// a Rust enum's. A variant with data has its settings in `fields` (a
    /// struct input); its form value is `{ "variant", "fields" }`, a unit
    /// variant's is its name.
    Enum {
        name: String,
        variants: Vec<String>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        fields: BTreeMap<String, Input>,
        /// Each documented variant's doc comment.
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        docs: BTreeMap<String, String>,
    },
    Slider {
        float: bool,
        min: f64,
        max: f64,
        step: f64,
    },
    TextArea,
    Password,
    Select {
        options: Vec<String>,
    },
    Radio {
        options: Vec<String>,
    },
    Color,
    Date,
    /// A workspace file (`{ name, path }`) or an upload (`{ name, base64 }`);
    /// `current` starts it as the file being viewed (`#[current]`).
    File {
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        current: bool,
    },
    Hex,
    /// Any JSON value.
    Any,
    /// A type a form can't fill in, such as an enum variant with data.
    Unsupported {
        ty: String,
    },
}

/// The shape of a native type registered by shape (a Rust enum or struct).
fn native_shape(
    resolutions: &Resolutions,
    registry: &Registry,
    def: DefId,
) -> Option<&'static Shape> {
    match resolutions.definitions().get(def).kind {
        DefKind::NativeType(id) => Some(registry.type_shape(id)),
        _ => None,
    }
}

/// The last segment of a path: `Slider` for `web::Slider`.
fn short(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

fn type_name(ty: &TypeSig) -> String {
    match ty {
        TypeSig::Unit => "()".to_owned(),
        TypeSig::Struct { name, .. }
        | TypeSig::Enum { name, .. }
        | TypeSig::Native { name, .. }
        | TypeSig::Recursive { name, .. } => name.clone(),
        other => format!("{other:?}"),
    }
}
