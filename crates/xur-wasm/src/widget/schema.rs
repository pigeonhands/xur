//! The form for a `web_widget` function, from its signature.

use std::collections::BTreeMap;

use facet::{ScalarType, Shape, StructKind, Type, UserType};
use serde_json::Value as Json;
use xur::bytecode::{FnSig, TypeSig};
use xur::resolve::{AttrTarget, DefId, Resolutions};
use xur::runtime::Registry;

use crate::web::attrs;

use super::{Field, Input, native_shape, short, type_name};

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
