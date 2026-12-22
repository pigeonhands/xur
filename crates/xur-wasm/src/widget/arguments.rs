//! The values a `web_widget` function is called with, from its form's values.

use facet::{ScalarType, Shape, StructKind, Type, UserType};
use serde_json::Value as Json;
use xur::bytecode::{FnSig, TypeSig};
use xur::resolve::Resolutions;
use xur::runtime::{IntValue, Record, Registry, Value};
use xur::span::Symbol;

use crate::vfs::SharedFs;
use crate::web::inputs;

use super::{native_shape, short, type_name};

/// What filling in a form's values needs: the types, and the workspace's
/// files (for a `web::File` given by path).
struct Cx<'a> {
    registry: &'a Registry,
    fs: &'a SharedFs,
    resolutions: &'a Resolutions,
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
pub(super) fn hex(text: &str) -> Result<Vec<u8>, String> {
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
pub(super) fn base64(text: &str) -> Result<Vec<u8>, String> {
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
