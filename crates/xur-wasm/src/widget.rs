//! Widgets: a script's `web_widget` function, shown by the page as a form
//! built from its parameter types and called with what the user entered.
//!
//! [`schema`] turns the function's signature into a description of the form
//! (one [`Field`] per parameter, struct fields grouped under it, lists as
//! tables, `web::Slider<u8>` as a slider, ...); [`arguments`] turns the
//! form's values, as JSON, back into the values the function takes.

use std::collections::BTreeMap;

use facet::{ScalarType, Shape, StructKind, Type, UserType};
use serde::Serialize;
use serde_json::Value as Json;
use xur::bytecode::{FnSig, TypeSig};
use xur::resolve::{AttrTarget, DefId, DefKind, Resolutions};
use xur::runtime::{IntValue, Record, Registry, Value};
use xur::span::Symbol;

use crate::vfs::SharedFs;
use crate::web::{attrs, inputs};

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

/// The form for a `web_widget` with this signature, with the registered
/// attributes on struct fields (`#[range]`, `#[label]`, ...) read from
/// `resolutions`.
pub fn schema(sig: &FnSig, resolutions: &Resolutions, registry: &Registry) -> Vec<Field> {
    let cx = SchemaCx {
        resolutions,
        registry,
    };
    sig.params
        .iter()
        .map(|param| field(&param.name, &param.ty, &Attrs::default(), &cx))
        .collect()
}

/// What building a form needs: attributes, and the native types' shapes.
struct SchemaCx<'a> {
    resolutions: &'a Resolutions,
    registry: &'a Registry,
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

/// `///` lines as one paragraph.
fn doc(lines: &[&str]) -> Option<String> {
    let text = lines
        .iter()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_owned();
    (!text.is_empty()).then_some(text)
}

/// The control for a value of Rust type `shape`.
fn shape_input(shape: &'static Shape) -> Input {
    if let Some(scalar) = ScalarType::try_from_shape(shape) {
        return match scalar {
            ScalarType::Bool => Input::Bool,
            ScalarType::F32 | ScalarType::F64 => Input::Float,
            ScalarType::Str | ScalarType::String | ScalarType::CowStr | ScalarType::Char => {
                Input::Str
            }
            ScalarType::U8 => int_input("u8", 0.0, u8::MAX as f64),
            ScalarType::U16 => int_input("u16", 0.0, u16::MAX as f64),
            ScalarType::U32 => int_input("u32", 0.0, u32::MAX as f64),
            ScalarType::U64 | ScalarType::USize => int_input("u64", 0.0, u64::MAX as f64),
            ScalarType::I8 => int_input("i8", i8::MIN as f64, i8::MAX as f64),
            ScalarType::I16 => int_input("i16", i16::MIN as f64, i16::MAX as f64),
            ScalarType::I32 => int_input("i32", i32::MIN as f64, i32::MAX as f64),
            ScalarType::I64 | ScalarType::ISize => {
                int_input("i64", i64::MIN as f64, i64::MAX as f64)
            }
            _ => Input::Unsupported {
                ty: shape.type_identifier.to_owned(),
            },
        };
    }
    match shape.ty {
        Type::User(UserType::Enum(en)) => {
            let mut fields = BTreeMap::new();
            let mut docs = BTreeMap::new();
            for v in en.variants {
                if let Some(text) = doc(v.doc) {
                    docs.insert(v.name.to_owned(), text);
                }
                if let Some(settings) = settings(v.data.kind, v.data.fields) {
                    fields.insert(v.name.to_owned(), settings);
                }
            }
            Input::Enum {
                name: shape.type_identifier.to_owned(),
                variants: en.variants.iter().map(|v| v.name.to_owned()).collect(),
                fields,
                docs,
            }
        }
        Type::User(UserType::Struct(st)) if st.kind == StructKind::Struct => Input::Struct {
            name: shape.type_identifier.to_owned(),
            fields: st.fields.iter().map(shape_field).collect(),
        },
        _ => Input::Unsupported {
            ty: shape.type_identifier.to_owned(),
        },
    }
}

fn int_input(ty: &str, min: f64, max: f64) -> Input {
    Input::Int {
        ty: ty.to_owned(),
        min,
        max,
    }
}

fn shape_field(f: &facet::Field) -> Field {
    Field {
        name: f.name.to_owned(),
        label: f.name.replace('_', " "),
        placeholder: None,
        default: None,
        doc: doc(f.doc),
        input: shape_input(f.shape()),
    }
}

/// A variant's settings, as a struct input: its fields, or (a tuple variant
/// around one struct, like `Constants(Constants)`) that struct's.
fn settings(kind: StructKind, fields: &'static [facet::Field]) -> Option<Input> {
    match (kind, fields) {
        (_, []) => None,
        (StructKind::Tuple | StructKind::TupleStruct, [only]) => match shape_input(only.shape()) {
            input @ Input::Struct { .. } => Some(input),
            other => Some(Input::Struct {
                name: String::new(),
                fields: vec![Field {
                    input: other,
                    ..shape_field(only)
                }],
            }),
        },
        _ => Some(Input::Struct {
            name: String::new(),
            fields: fields.iter().map(shape_field).collect(),
        }),
    }
}

/// The widget attributes on one struct field.
#[derive(Default)]
struct Attrs {
    range: Option<attrs::Range>,
    options: Option<attrs::Options>,
    ordered: Option<attrs::Ordered>,
    label: Option<attrs::Label>,
    placeholder: Option<attrs::Placeholder>,
    default: Option<attrs::Default>,
    current: bool,
}

impl Attrs {
    /// Those on field `index` of struct `def`.
    fn of(resolutions: &Resolutions, def: DefId, index: usize) -> Self {
        let target = AttrTarget::Field(def, index as u32);
        Self {
            range: resolutions.attribute(target, "range").cloned(),
            options: resolutions.attribute(target, "options").cloned(),
            ordered: resolutions.attribute(target, "ordered").cloned(),
            label: resolutions.attribute(target, "label").cloned(),
            placeholder: resolutions.attribute(target, "placeholder").cloned(),
            default: resolutions.attribute(target, "default").cloned(),
            current: resolutions
                .attribute::<attrs::Current>(target, "current")
                .is_some(),
        }
    }

    fn options(&self) -> Vec<String> {
        self.options
            .as_ref()
            .map(|o| o.values.clone())
            .unwrap_or_default()
    }

    fn default_json(&self) -> Option<Json> {
        let d = self.default.as_ref()?;
        if let Some(text) = &d.text {
            Some(Json::from(text.as_str()))
        } else if let Some(n) = d.int {
            Some(Json::from(n))
        } else if let Some(f) = d.float {
            Some(Json::from(f))
        } else {
            d.flag.map(Json::from)
        }
    }
}

fn field(name: &str, ty: &TypeSig, attrs: &Attrs, cx: &SchemaCx) -> Field {
    let input = input(ty, attrs, cx);
    // On a list of enums, `#[default("A, B")]` names the variants it starts with.
    // With `#[ordered]`, in that order.
    let default = match (&input, attrs.default_json()) {
        (Input::List { of, .. }, Some(Json::String(names)))
            if matches!(**of, Input::Enum { .. }) =>
        {
            let mut names: Vec<&str> = names
                .split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .collect();
            if let Some(order) = &attrs.ordered {
                names.sort_by_key(|n| rank(&order.values, n));
            }
            Some(Json::Array(names.into_iter().map(Json::from).collect()))
        }
        (_, default) => default,
    };
    Field {
        name: name.to_owned(),
        label: attrs
            .label
            .as_ref()
            .map_or_else(|| name.to_owned(), |l| l.text.clone()),
        placeholder: attrs.placeholder.as_ref().map(|p| p.text.clone()),
        default,
        doc: None,
        input,
    }
}

/// Where `name` goes in an `#[ordered]` list: its place there, or after
/// every name it lists (a stable sort keeps the rest in their own order).
fn rank(order: &[String], name: &str) -> usize {
    order.iter().position(|o| o == name).unwrap_or(order.len())
}

/// The last segment of a path: `Slider` for `web::Slider`.
fn short(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

fn input(ty: &TypeSig, attrs: &Attrs, cx: &SchemaCx) -> Input {
    match ty {
        TypeSig::Int { name, min, max } => {
            let (lo, hi) = match &attrs.range {
                Some(range) => (range.min, range.max),
                None => (*min as f64, *max as f64),
            };
            Input::Int {
                ty: (*name).to_owned(),
                min: lo,
                max: hi,
            }
        }
        TypeSig::Float { .. } => Input::Float,
        TypeSig::Bool => Input::Bool,
        TypeSig::Str => Input::Str,
        TypeSig::Bytes => Input::Bytes,
        TypeSig::Map => Input::Map,
        TypeSig::List(of) => {
            let mut of = input(of, &Attrs::default(), cx);
            let ordered = match (&mut of, &attrs.ordered) {
                (Input::Enum { variants, .. }, Some(order)) => {
                    variants.sort_by_key(|v| rank(&order.values, v));
                    true
                }
                _ => false,
            };
            Input::List {
                of: Box::new(of),
                ordered,
            }
        }
        TypeSig::Tuple(items) => Input::Tuple {
            items: items
                .iter()
                .map(|ty| input(ty, &Attrs::default(), cx))
                .collect(),
        },
        TypeSig::Struct { def, name, fields } => Input::Struct {
            name: name.clone(),
            fields: fields
                .iter()
                .enumerate()
                .map(|(i, f)| Field {
                    doc: f.doc.clone(),
                    ..field(&f.name, &f.ty, &Attrs::of(cx.resolutions, *def, i), cx)
                })
                .collect(),
        },
        TypeSig::Enum { name, variants, .. } => Input::Enum {
            name: name.clone(),
            variants: variants.iter().map(|v| v.name.clone()).collect(),
            fields: variants
                .iter()
                .filter(|v| !v.unit)
                .map(|v| (v.name.clone(), variant_settings(v, cx)))
                .collect(),
            docs: variants
                .iter()
                .filter_map(|v| Some((v.name.clone(), v.doc.clone()?)))
                .collect(),
        },
        TypeSig::Native { name, args, .. } if name.starts_with("web::") => {
            native_input(short(name), args.first(), attrs)
        }
        // A Rust enum or struct registered by shape (`obf::Protection`).
        TypeSig::Native { def, name, .. }
            if native_shape(cx.resolutions, cx.registry, *def).is_some_and(|shape| {
                matches!(
                    shape.ty,
                    Type::User(UserType::Enum(_)) | Type::User(UserType::Struct(_))
                )
            }) =>
        {
            match shape_input(native_shape(cx.resolutions, cx.registry, *def).unwrap()) {
                Input::Enum {
                    variants,
                    fields,
                    docs,
                    ..
                } => Input::Enum {
                    name: name.clone(),
                    variants,
                    fields,
                    docs,
                },
                Input::Struct { fields, .. } => Input::Struct {
                    name: name.clone(),
                    fields,
                },
                other => other,
            }
        }
        TypeSig::Any => Input::Any,
        TypeSig::Unit | TypeSig::Native { .. } | TypeSig::Recursive { .. } => {
            Input::Unsupported { ty: type_name(ty) }
        }
    }
}

/// A script enum variant's settings, as a struct input: its fields, or (one
/// positional field holding a struct, `Circle(Point)`) that struct's.
fn variant_settings(variant: &xur::bytecode::VariantSig, cx: &SchemaCx) -> Input {
    if let [only] = variant.fields.as_slice()
        && only.name == "0"
        && let TypeSig::Struct { .. } = &only.ty
    {
        return input(&only.ty, &Attrs::default(), cx);
    }
    Input::Struct {
        name: String::new(),
        fields: variant
            .fields
            .iter()
            .enumerate()
            .map(|(i, f)| Field {
                doc: f.doc.clone(),
                ..field(
                    &f.name,
                    &f.ty,
                    &Attrs::of(cx.resolutions, variant.def, i),
                    cx,
                )
            })
            .collect(),
    }
}

/// What filling in a form's values needs: the types, and the workspace's
/// files (for a `web::File` given by path).
struct Cx<'a> {
    registry: &'a Registry,
    fs: &'a SharedFs,
    resolutions: &'a Resolutions,
}

fn native_input(name: &str, arg: Option<&TypeSig>, attrs: &Attrs) -> Input {
    match name {
        "Slider" => {
            let float = matches!(arg, Some(TypeSig::Float { .. }));
            let (min, max, step) = match (&attrs.range, arg) {
                (Some(range), _) => (range.min, range.max, range.step),
                (None, Some(TypeSig::Int { min, max, .. })) if max - min <= 1000 => {
                    (*min as f64, *max as f64, None)
                }
                (None, _) if float => (0.0, 1.0, None),
                (None, _) => (0.0, 100.0, None),
            };
            let step = step.unwrap_or(if float { (max - min) / 100.0 } else { 1.0 });
            Input::Slider {
                float,
                min,
                max,
                step,
            }
        }
        "TextArea" => Input::TextArea,
        "Password" => Input::Password,
        "Select" => Input::Select {
            options: attrs.options(),
        },
        "Radio" => Input::Radio {
            options: attrs.options(),
        },
        "Color" => Input::Color,
        "Date" => Input::Date,
        "File" => Input::File {
            current: attrs.current,
        },
        "Hex" => Input::Hex,
        other => Input::Unsupported {
            ty: format!("web::{other}"),
        },
    }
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

/// The values to call `web_widget` with, from the form's values: a JSON
/// object keyed by parameter name.
pub fn arguments(
    registry: &Registry,
    fs: &SharedFs,
    resolutions: &Resolutions,
    sig: &FnSig,
    values: &Json,
) -> Result<Vec<Value>, String> {
    let cx = Cx {
        registry,
        fs,
        resolutions,
    };
    let cx = &cx;
    sig.params
        .iter()
        .map(|param| {
            let json = values.get(&param.name).unwrap_or(&Json::Null);
            value(cx, &param.ty, json).map_err(|error| format!("{}: {error}", param.name))
        })
        .collect()
}

fn value(cx: &Cx, ty: &TypeSig, json: &Json) -> Result<Value, String> {
    match ty {
        TypeSig::Int { name, min, max } => {
            let n = json
                .as_i64()
                .map(i128::from)
                .or_else(|| json.as_u64().map(i128::from))
                .or_else(|| json.as_str().and_then(|s| s.trim().parse().ok()))
                .ok_or_else(|| format!("expected a whole number, got {json}"))?;
            if n < *min || n > *max {
                return Err(format!("{n} doesn't fit in a {name} ({min} to {max})"));
            }
            // Only the unsigned 64-bit types hold more than an `i64` does.
            Ok(match i64::try_from(n) {
                Ok(n) => Value::int(n),
                Err(_) => Value::Int(IntValue::U64(n as u64)),
            })
        }
        TypeSig::Float { .. } => json
            .as_f64()
            .or_else(|| json.as_str().and_then(|s| s.trim().parse().ok()))
            .map(Value::float)
            .ok_or_else(|| format!("expected a number, got {json}")),
        TypeSig::Bool => json
            .as_bool()
            .map(Value::Bool)
            .ok_or_else(|| format!("expected true or false, got {json}")),
        TypeSig::Str => Ok(Value::str(&string(json))),
        TypeSig::Bytes => hex(&string(json)).map(Value::bytes),
        TypeSig::Map | TypeSig::Any => any(json),
        TypeSig::List(of) => {
            let items = json.as_array().map(Vec::as_slice).unwrap_or_default();
            let items = items
                .iter()
                .enumerate()
                .map(|(i, item)| value(cx, of, item).map_err(|e| format!("row {}: {e}", i + 1)))
                .collect::<Result<_, _>>()?;
            Ok(Value::list(items))
        }
        TypeSig::Tuple(tys) => {
            let items = json.as_array().map(Vec::as_slice).unwrap_or_default();
            let items = tys
                .iter()
                .enumerate()
                .map(|(i, ty)| value(cx, ty, items.get(i).unwrap_or(&Json::Null)))
                .collect::<Result<_, _>>()?;
            Ok(Value::tuple(items))
        }
        TypeSig::Struct { def, fields, .. } => {
            let fields = fields
                .iter()
                .map(|field| {
                    let json = json.get(&field.name).unwrap_or(&Json::Null);
                    value(cx, &field.ty, json).map_err(|e| format!("{}: {e}", field.name))
                })
                .collect::<Result<_, _>>()?;
            Ok(Value::adt(*def, fields))
        }
        TypeSig::Enum { variants, name, .. } => {
            // A variant's name, or `{ variant, fields }` for one with data.
            let (chosen, settings) = match json {
                Json::Object(o) => (
                    o.get("variant").map(string).unwrap_or_default(),
                    o.get("fields").cloned().unwrap_or(Json::Null),
                ),
                other => (string(other), Json::Null),
            };
            let variant = variants
                .iter()
                .find(|v| v.name == chosen)
                .ok_or_else(|| format!("{chosen:?} isn't one of {name}'s variants"))?;
            let fields = match variant.fields.as_slice() {
                // `Circle(Point)`: the settings are the struct's fields.
                [only] if only.name == "0" && matches!(only.ty, TypeSig::Struct { .. }) => {
                    vec![value(cx, &only.ty, &settings).map_err(|e| format!("{chosen}: {e}"))?]
                }
                fields => fields
                    .iter()
                    .map(|f| {
                        let json = settings.get(&f.name).unwrap_or(&Json::Null);
                        value(cx, &f.ty, json).map_err(|e| format!("{chosen}.{}: {e}", f.name))
                    })
                    .collect::<Result<_, _>>()?,
            };
            Ok(Value::adt(variant.def, fields))
        }
        TypeSig::Native { name, args, .. } if name.starts_with("web::") => {
            native(cx, short(name), args.first(), json)
        }
        TypeSig::Native { def, .. }
            if native_shape(cx.resolutions, cx.registry, *def).is_some() =>
        {
            shape_value(
                cx.registry,
                native_shape(cx.resolutions, cx.registry, *def).unwrap(),
                json,
            )
        }
        TypeSig::Unit => Ok(Value::Unit),
        other => Err(format!("a form can't fill in a {}", type_name(other))),
    }
}

/// The whole numbers a Rust integer type holds, or `None` for a scalar
/// that is not an integer a form fills in.
fn integer_range(scalar: ScalarType) -> Option<(i128, i128)> {
    Some(match scalar {
        ScalarType::U8 => (0, u8::MAX as i128),
        ScalarType::U16 => (0, u16::MAX as i128),
        ScalarType::U32 => (0, u32::MAX as i128),
        ScalarType::U64 | ScalarType::USize => (0, u64::MAX as i128),
        ScalarType::I8 => (i8::MIN as i128, i8::MAX as i128),
        ScalarType::I16 => (i16::MIN as i128, i16::MAX as i128),
        ScalarType::I32 => (i32::MIN as i128, i32::MAX as i128),
        ScalarType::I64 | ScalarType::ISize => (i64::MIN as i128, i64::MAX as i128),
        _ => return None,
    })
}

/// A form value as a Rust scalar. A value left out or left blank is zero
/// (false, the empty string); one of the wrong kind, or a number the type cannot hold,
/// is an error.
fn scalar_value(scalar: ScalarType, shape: &'static Shape, json: &Json) -> Result<Value, String> {
    // A text box nothing was typed in sends the empty string.
    let left_out = json.is_null() || json.as_str().is_some_and(|text| text.trim().is_empty());
    match scalar {
        ScalarType::Bool => match json.as_bool() {
            Some(flag) => Ok(Value::Bool(flag)),
            None if left_out => Ok(Value::Bool(false)),
            None => Err(format!("expected true or false, got {json}")),
        },
        ScalarType::F32 | ScalarType::F64 => {
            let number = json
                .as_f64()
                .or_else(|| json.as_str().and_then(|s| s.trim().parse().ok()));
            match number {
                Some(number) => Ok(Value::float(number)),
                None if left_out => Ok(Value::float(0.0)),
                None => Err(format!("expected a number, got {json}")),
            }
        }
        ScalarType::Str | ScalarType::String | ScalarType::CowStr | ScalarType::Char => {
            Ok(Value::str(&string(json)))
        }
        integer => {
            let Some((min, max)) = integer_range(integer) else {
                return Err(format!("a form can't fill in a {}", shape.type_identifier));
            };
            let number = json
                .as_i64()
                .map(i128::from)
                .or_else(|| json.as_u64().map(i128::from))
                .or_else(|| json.as_str().and_then(|s| s.trim().parse().ok()));
            let number = match number {
                Some(number) => number,
                None if left_out => 0,
                None => return Err(format!("expected a whole number, got {json}")),
            };
            if number < min || number > max {
                let name = shape.type_identifier;
                return Err(format!("{number} doesn't fit in a {name} ({min} to {max})"));
            }
            Ok(match i64::try_from(number) {
                Ok(number) => Value::int(number),
                Err(_) => Value::Int(IntValue::U64(number as u64)),
            })
        }
    }
}

/// A form value as a value of Rust type `shape`: a scalar, or a record of
/// the type (with its variant, for an enum), which the native function it's
/// passed to converts. A field left out is zero.
fn shape_value(registry: &Registry, shape: &'static Shape, json: &Json) -> Result<Value, String> {
    if let Some(scalar) = ScalarType::try_from_shape(shape) {
        return scalar_value(scalar, shape, json);
    }
    let fields_of =
        |fields: &'static [facet::Field], json: &Json| -> Result<Vec<(Symbol, Value)>, String> {
            fields
                .iter()
                .map(|f| {
                    let json = json.get(f.name).unwrap_or(&Json::Null);
                    let value = shape_value(registry, f.shape(), json)
                        .map_err(|e| format!("{}: {e}", f.name))?;
                    Ok((Symbol::intern(f.name), value))
                })
                .collect()
        };
    let record = |variant: Option<&str>, fields| {
        Value::Record(
            Record {
                ty: registry.type_of_shape(shape),
                variant: variant.map(Symbol::intern),
                fields,
            }
            .into(),
        )
    };
    match shape.ty {
        Type::User(UserType::Enum(en)) => {
            let (chosen, settings) = match json {
                Json::Object(o) => (
                    o.get("variant").map(string).unwrap_or_default(),
                    o.get("fields").cloned().unwrap_or(Json::Null),
                ),
                other => (string(other), Json::Null),
            };
            let variant = match en.variants.iter().find(|v| v.name == chosen) {
                Some(v) => v,
                // Nothing chosen yet: the first variant.
                None if chosen.is_empty() => {
                    en.variants.first().ok_or("an enum with no variants")?
                }
                None => {
                    return Err(format!(
                        "{chosen:?} isn't one of {}'s variants",
                        shape.type_identifier
                    ));
                }
            };
            let fields = match (variant.data.kind, variant.data.fields) {
                // `Constants(Constants)`: the settings are the struct's fields.
                (StructKind::Tuple | StructKind::TupleStruct, [only])
                    if matches!(only.shape().ty, Type::User(UserType::Struct(_))) =>
                {
                    vec![(
                        Symbol::intern(only.name),
                        shape_value(registry, only.shape(), &settings)?,
                    )]
                }
                (_, fields) => fields_of(fields, &settings)?,
            };
            Ok(record(Some(variant.name), fields))
        }
        Type::User(UserType::Struct(st)) => Ok(record(None, fields_of(st.fields, json)?)),
        _ => Err(format!("a form can't fill in a {}", shape.type_identifier)),
    }
}

fn native(cx: &Cx, name: &str, arg: Option<&TypeSig>, json: &Json) -> Result<Value, String> {
    let registry = cx.registry;
    let inner = match name {
        "Slider" => value(cx, arg.unwrap_or(&TypeSig::Any), json)?,
        "Hex" => Value::bytes(hex(&string(json))?),
        "File" => {
            let name = json
                .get("name")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_owned();
            // A workspace file comes as its path (read here, in the worker,
            // so the page doesn't copy it); an upload as base64.
            let data = match json.get("path").and_then(Json::as_str) {
                Some(path) => cx
                    .fs
                    .lock()
                    .read(path)
                    .map_err(|e| format!("{path}: {e}"))?,
                None => base64(json.get("base64").and_then(Json::as_str).unwrap_or(""))?,
            };
            return inputs::make_file(registry, name, data)
                .ok_or_else(|| "no web::File type".into());
        }
        _ if inputs::is_input(name) => Value::str(&string(json)),
        other => return Err(format!("a form can't fill in a web::{other}")),
    };
    inputs::make(registry, name, inner).ok_or_else(|| format!("no web::{name} type"))
}

/// A JSON value as text: strings as they are, `null` as nothing.
fn string(json: &Json) -> String {
    match json {
        Json::String(s) => s.clone(),
        Json::Null => String::new(),
        other => other.to_string(),
    }
}

/// Any JSON as a xur value: objects become maps.
fn any(json: &Json) -> Result<Value, String> {
    Ok(match json {
        Json::Null => Value::Unit,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::int(i),
            None => Value::float(n.as_f64().unwrap_or(f64::NAN)),
        },
        Json::String(s) => Value::str(s),
        Json::Array(items) => Value::list(items.iter().map(any).collect::<Result<_, _>>()?),
        Json::Object(entries) => Value::map(
            entries
                .iter()
                .map(|(k, v)| Ok((Value::str(k), any(v)?)))
                .collect::<Result<_, String>>()?,
        )
        .map_err(|e| e.message().to_owned())?,
    })
}

/// Bytes from hex text; spaces and a `0x` prefix are allowed.
fn hex(text: &str) -> Result<Vec<u8>, String> {
    let digits: String = text
        .trim()
        .trim_start_matches("0x")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if !digits.len().is_multiple_of(2) {
        return Err("hex needs two digits per byte".into());
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&digits[i..i + 2], 16)
                .map_err(|_| format!("{:?} isn't hex", &digits[i..i + 2]))
        })
        .collect()
}

/// Standard base64 (as browsers' `btoa` and `FileReader` produce).
fn base64(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in text
        .bytes()
        .filter(|c| !c.is_ascii_whitespace() && *c != b'=')
    {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err("the file's data isn't base64".into()),
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Session;

    const PEOPLE: &str = r#"
        struct ListItem {
            name: str,
            age: u8,
        }

        struct WebOpts {
            #[range(0, 10)]
            #[label("How many")]
            value: web::Slider<u8>,

            #[placeholder("say something")]
            str_value: str,

            list_items: [ListItem],
        }

        fn web_widget(args: WebOpts) -> web::Node {
            let list_items = args.list_items.map(|x| [x.name, x.age]);
            web::card("widget", web::col([
                web::kv([("value", args.value.get()), ("str_value", args.str_value)]),
                web::table(["name", "age"], list_items),
            ]))
        }
    "#;

    fn session(src: &str) -> Session {
        let session = Session::default();
        session
            .fs()
            .lock()
            .put("/widget/w.xur", src.as_bytes().to_vec());
        session
    }

    #[test]
    fn schema_of_the_people_widget() {
        let schema = session(PEOPLE).widget_schema("/widget/w.xur");
        assert!(schema.ok, "{:?}", schema.error);
        let [param] = schema.params.as_slice() else {
            panic!()
        };
        assert_eq!(param.name, "args");
        let Input::Struct { fields, .. } = &param.input else {
            panic!("{:?}", param.input)
        };
        assert_eq!(fields[0].label, "How many");
        assert_eq!(
            fields[0].input,
            Input::Slider {
                float: false,
                min: 0.0,
                max: 10.0,
                step: 1.0
            }
        );
        assert_eq!(fields[1].placeholder.as_deref(), Some("say something"));
        assert_eq!(fields[1].input, Input::Str);
        let Input::List { of, .. } = &fields[2].input else {
            panic!()
        };
        let Input::Struct { fields: item, .. } = &**of else {
            panic!()
        };
        assert_eq!(
            item[1].input,
            Input::Int {
                ty: "u8".into(),
                min: 0.0,
                max: 255.0
            }
        );
    }

    #[test]
    fn calls_the_people_widget() {
        let values = serde_json::json!({ "args": {
            "value": 7,
            "str_value": "<hi>",
            "list_items": [{ "name": "ann", "age": 30 }, { "name": "bo", "age": "4" }],
        }});
        let out = session(PEOPLE).call_widget("/widget/w.xur", &values);
        assert!(out.ok, "{}", out.stderr);
        let html = out.html.last().unwrap();
        assert!(html.contains("<th>value</th><td>7</td>"), "{html}");
        assert!(html.contains("&lt;hi&gt;"), "{html}");
        assert!(html.contains("<td>ann</td><td>30</td>") && html.contains("<td>bo</td><td>4</td>"));
    }

    #[test]
    fn bad_values_are_reported() {
        let values = serde_json::json!({ "args": {
            "value": 300, "str_value": "", "list_items": [],
        }});
        let out = session(PEOPLE).call_widget("/widget/w.xur", &values);
        assert!(!out.ok);
        assert!(
            out.stderr.contains("args: value: 300 doesn't fit in a u8"),
            "{}",
            out.stderr
        );
    }

    const PROTECTIONS: &str = r#"
        use std::re::dotnet::obf;
        struct Opts {
            #[default("Constants, ControlFlow")]
            protections: [obf::Protection],
            mode: obf::Mode,
        }
        fn web_widget(opts: Opts) -> web::Node {
            let o = obf::new();
            let names = [];
            for p in opts.protections {
                o.add(p);
                names.push(obf::name(p));
            }
            web::text(names.join(", "))
        }
    "#;

    #[test]
    fn a_list_of_rust_enums_lists_every_variant() {
        let schema = session(PROTECTIONS).widget_schema("/widget/w.xur");
        assert!(schema.ok, "{:?}", schema.error);
        let Input::Struct { fields, .. } = &schema.params[0].input else {
            panic!()
        };
        assert_eq!(
            fields[0].default,
            Some(serde_json::json!(["Constants", "ControlFlow"]))
        );
        let Input::List { of, .. } = &fields[0].input else {
            panic!("{:?}", fields[0].input)
        };
        let Input::Enum {
            variants,
            fields: settings,
            docs,
            ..
        } = &**of
        else {
            panic!("{of:?}")
        };
        for v in [
            "Constants",
            "ControlFlow",
            "TypeScramble",
            "Mba",
            "ConstantPool",
        ] {
            assert!(variants.iter().any(|x| x == v), "{v} in {variants:?}");
        }
        // Constants(Constants): its settings are the struct's fields.
        let Some(Input::Struct {
            fields: constants, ..
        }) = settings.get("Constants")
        else {
            panic!("{settings:?}")
        };
        let names: Vec<_> = constants.iter().map(|f| f.name.as_str()).collect();
        for name in ["strings", "numbers", "arrays"] {
            assert!(names.contains(&name), "{name} in {names:?}");
        }
        assert_eq!(constants[0].input, Input::Bool);
        assert!(constants[0].doc.is_some());
        // ControlFlow { mode }: a nested enum.
        let Some(Input::Struct { fields: cf, .. }) = settings.get("ControlFlow") else {
            panic!()
        };
        assert!(matches!(&cf[0].input, Input::Enum { variants, .. } if variants.len() >= 2));
        // Mba(Mba): a settings struct with no fields.
        assert!(matches!(
            settings.get("Mba"),
            Some(Input::Struct { fields, .. }) if fields.is_empty()
        ));
        assert!(docs.get("Mba").is_some_and(|d| d.contains("Boolean")));
        // A unit-only Rust enum on its own.
        assert!(matches!(&fields[1].input, Input::Enum { variants, .. } if variants.len() >= 2));
    }

    #[test]
    fn rust_enum_values_reach_the_native_function() {
        let values = serde_json::json!({ "opts": {
            "protections": [
                { "variant": "Constants", "fields": { "strings": true, "numbers": false, "arrays": false } },
                { "variant": "ControlFlow", "fields": { "mode": "Switch" } },
                "TypeScramble",
            ],
            "mode": "Switch",
        }});
        let out = session(PROTECTIONS).call_widget("/widget/w.xur", &values);
        assert!(out.ok, "{}", out.stderr);
        let html = out.html.last().unwrap();
        assert!(
            html.contains("constants, control-flow, typescramble"),
            "{html}"
        );
    }

    const SHAPES: &str = r#"
        use std::fmt;
        struct Point { x: f64, y: f64 }
        enum Shape { Empty, Circle(f64), Rect { w: f64, h: f64 }, At(Point) }
        enum Expr { Num(i64), Neg(Expr) }
        struct Opts {
            shape: Shape,
            shapes: [Shape],
            expr: Expr,
        }
        fn area(s: Shape) -> str {
            match s {
                Shape::Empty => "empty",
                Shape::Circle(r) => fmt::format("circle {}", r * r * 3.0),
                Shape::Rect { w, h } => fmt::format("rect {}", w * h),
                Shape::At(p) => fmt::format("at {},{}", p.x, p.y),
            }
        }
        fn web_widget(opts: Opts) -> web::Node {
            let all = [area(opts.shape)];
            for s in opts.shapes {
                all.push(area(s));
            }
            web::text(all.join("; "))
        }
    "#;

    #[test]
    fn ordered_lists_of_enums_follow_their_order() {
        let src = r#"
            use std::re::dotnet::obf;
            enum Pass { A, B, C, D }
            struct Opts {
                #[ordered("C", "A", "Nope")]
                #[default("A, D, C")]
                passes: [Pass],
                #[ordered("ControlFlow", "Constants")]
                #[default("Constants, ControlFlow")]
                protections: [obf::Protection],
                plain: [Pass],
            }
            fn web_widget(opts: Opts) -> web::Node { web::text("x") }
        "#;
        let schema = session(src).widget_schema("/widget/w.xur");
        assert!(schema.ok, "{:?}", schema.error);
        let Input::Struct { fields, .. } = &schema.params[0].input else {
            panic!()
        };
        let variants = |f: &Field| match &f.input {
            Input::List { of, ordered } => match &**of {
                Input::Enum { variants, .. } => (variants.clone(), *ordered),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        };
        // Those it names first, in its order (an unknown name is skipped);
        // the rest after, in their own.
        assert_eq!(
            variants(&fields[0]),
            (vec!["C".into(), "A".into(), "B".into(), "D".into()], true)
        );
        assert_eq!(fields[0].default, Some(serde_json::json!(["C", "A", "D"])));
        let (protections, ordered) = variants(&fields[1]);
        assert!(ordered);
        assert_eq!(protections[..2], ["ControlFlow", "Constants"]);
        assert!(protections.len() > 2);
        assert_eq!(
            fields[1].default,
            Some(serde_json::json!(["ControlFlow", "Constants"]))
        );
        // Without it, as declared.
        assert_eq!(
            variants(&fields[2]),
            (vec!["A".into(), "B".into(), "C".into(), "D".into()], false)
        );
    }

    #[test]
    fn script_enums_with_data_have_their_fields() {
        let schema = session(SHAPES).widget_schema("/widget/w.xur");
        assert!(schema.ok, "{:?}", schema.error);
        let Input::Struct { fields, .. } = &schema.params[0].input else {
            panic!()
        };
        let Input::Enum {
            variants,
            fields: settings,
            ..
        } = &fields[0].input
        else {
            panic!("{:?}", fields[0].input)
        };
        assert_eq!(variants, &["Empty", "Circle", "Rect", "At"]);
        assert!(!settings.contains_key("Empty"));
        let field_names = |v: &str| match settings.get(v) {
            Some(Input::Struct { fields, .. }) => {
                fields.iter().map(|f| f.name.clone()).collect::<Vec<_>>()
            }
            other => panic!("{v}: {other:?}"),
        };
        assert_eq!(field_names("Circle"), ["0"]);
        assert_eq!(field_names("Rect"), ["w", "h"]);
        // At(Point): the struct's own fields.
        assert_eq!(field_names("At"), ["x", "y"]);
        assert!(
            matches!(&fields[1].input, Input::List { of, .. } if matches!(**of, Input::Enum { .. }))
        );
        // Expr inside itself can't be filled in; the rest of it can.
        let Input::Enum { fields: expr, .. } = &fields[2].input else {
            panic!("{:?}", fields[2].input)
        };
        let Some(Input::Struct { fields: neg, .. }) = expr.get("Neg") else {
            panic!()
        };
        assert!(matches!(neg[0].input, Input::Unsupported { .. }));
    }

    #[test]
    fn script_docs_reach_the_form() {
        let src = r#"
            enum Shape {
                /// Nothing at all.
                Empty,
                Rect {
                    /// Its width.
                    w: f64,
                    h: f64,
                },
            }
            struct Opts {
                /// What to draw.
                shape: Shape,
            }
            fn web_widget(opts: Opts) -> web::Node { web::text("x") }
        "#;
        let schema = session(src).widget_schema("/widget/w.xur");
        assert!(schema.ok, "{:?}", schema.error);
        let Input::Struct { fields, .. } = &schema.params[0].input else {
            panic!()
        };
        assert_eq!(fields[0].doc.as_deref(), Some("What to draw."));
        let Input::Enum {
            docs,
            fields: settings,
            ..
        } = &fields[0].input
        else {
            panic!()
        };
        assert_eq!(
            docs.get("Empty").map(String::as_str),
            Some("Nothing at all.")
        );
        assert!(!docs.contains_key("Rect"));
        let Some(Input::Struct { fields: rect, .. }) = settings.get("Rect") else {
            panic!()
        };
        assert_eq!(rect[0].doc.as_deref(), Some("Its width."));
    }

    #[test]
    fn script_enum_values_reach_the_widget() {
        let values = serde_json::json!({ "opts": {
            "shape": { "variant": "Rect", "fields": { "w": 2, "h": 3 } },
            "shapes": [
                "Empty",
                { "variant": "Circle", "fields": { "0": 1 } },
                { "variant": "At", "fields": { "x": 1, "y": 2 } },
            ],
            "expr": { "variant": "Num", "fields": { "0": 4 } },
        }});
        let out = session(SHAPES).call_widget("/widget/w.xur", &values);
        assert!(out.ok, "{}", out.stderr);
        let html = out.html.last().unwrap();
        assert!(html.contains("rect 6; empty; circle 3; at 1,2"), "{html}");
    }

    #[test]
    fn every_input_type() {
        let src = r#"
            enum Mode { Fast, Slow }
            struct Opts {
                notes: web::TextArea,
                secret: web::Password,

                #[options("hex", "text")]
                view: web::Select,

                #[options("a", "b")]
                pick: web::Radio,

                colour: web::Color,
                day: web::Date,
                data: web::Hex,
                file: web::File,
                ratio: web::Slider<f64>,
                mode: Mode,
                on: bool,

                #[default(3)]
                n: i32,
            }
            fn web_widget(o: Opts, extra: f64) -> web::Node {
                web::text(std::fmt::format("{} {} {} {} {} {} {} {}:{} {} {} {} {} {}",
                    o.notes.get(), o.secret.get(), o.view.get(), o.pick.get(), o.colour.get(),
                    o.day.get(), o.data.get().to_hex(), o.file.name(), o.file.get().len(),
                    o.ratio.get(), o.mode, o.on, o.n, extra))
            }
        "#;
        let session = session(src);
        let schema = session.widget_schema("/widget/w.xur");
        assert!(schema.ok, "{:?}", schema.error);
        let Input::Struct { fields, .. } = &schema.params[0].input else {
            panic!()
        };
        let kinds: Vec<_> = fields
            .iter()
            .map(|f| {
                serde_json::to_value(&f.input).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "text_area",
                "password",
                "select",
                "radio",
                "color",
                "date",
                "hex",
                "file",
                "slider",
                "enum",
                "bool",
                "int"
            ]
        );
        assert_eq!(
            fields[2].input,
            Input::Select {
                options: vec!["hex".into(), "text".into()]
            }
        );
        assert_eq!(fields[11].default, Some(serde_json::json!(3)));

        let values = serde_json::json!({ "extra": 1.5, "o": {
            "notes": "a\nb", "secret": "pw", "view": "hex", "pick": "b", "colour": "#ff0000",
            "day": "2026-12-02", "data": "4d5a", "file": { "name": "x.bin", "base64": "TVqQ" },
            "ratio": 0.25, "mode": "Slow", "on": true, "n": 3,
        }});
        let out = session.call_widget("/widget/w.xur", &values);
        assert!(out.ok, "{}", out.stderr);
        assert!(
            out.html
                .last()
                .unwrap()
                .contains("pw hex b #ff0000 2026-12-02 4d5a x.bin:3 0.25 Slow true 3 1.5"),
            "{:?}",
            out.html
        );
    }

    #[test]
    fn bad_attributes_are_reported() {
        let src = r#"
            struct Opts {
                #[range("low", "high")]
                n: web::Slider<u8>,
            }
            fn web_widget(o: Opts) -> web::Node { web::text(o.n.get()) }
        "#;
        let schema = session(src).widget_schema("/widget/w.xur");
        assert!(!schema.ok);
        assert!(
            schema
                .diagnostics
                .iter()
                .any(|d| d.message.starts_with("invalid `#[range]`")),
            "{:?}",
            schema.diagnostics
        );
    }

    #[test]
    fn no_web_widget() {
        let schema = session("fn main() {}").widget_schema("/widget/w.xur");
        assert!(!schema.ok);
        assert_eq!(
            schema.error.as_deref(),
            Some("it has no `web_widget` function")
        );
    }

    #[test]
    fn hex_and_base64() {
        assert_eq!(hex("0x4d 5A").unwrap(), [0x4d, 0x5a]);
        assert!(hex("abc").is_err());
        assert_eq!(base64("TVo=").unwrap(), b"MZ");
        assert_eq!(base64("aGVsbG8gd29ybGQ=").unwrap(), b"hello world");
    }
}
