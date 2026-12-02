//! Widgets: a script's `web_widget` function, shown by the page as a form
//! built from its parameter types and called with what the user entered.
//!
//! [`schema`] turns the function's signature into a description of the form
//! (one [`Field`] per parameter, struct fields grouped under it, lists as
//! tables, `web::Slider<u8>` as a slider, ...); [`arguments`] turns the
//! form's values, as JSON, back into the values the function takes.

use serde::Serialize;
use serde_json::Value as Json;
use xur::bytecode::{FnSig, TypeSig};
use xur::resolve::{AttrTarget, DefId, Resolutions};
use xur::runtime::{Registry, Value};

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
    /// Rows that can be added and removed, each an `of`.
    List {
        of: Box<Input>,
    },
    Tuple {
        items: Vec<Input>,
    },
    /// A group of fields.
    Struct {
        name: String,
        fields: Vec<Field>,
    },
    /// One of an enum's unit variants.
    Enum {
        name: String,
        variants: Vec<String>,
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
pub fn schema(sig: &FnSig, resolutions: &Resolutions) -> Vec<Field> {
    sig.params
        .iter()
        .map(|param| field(&param.name, &param.ty, &Attrs::default(), resolutions))
        .collect()
}

/// The widget attributes on one struct field.
#[derive(Default)]
struct Attrs {
    range: Option<attrs::Range>,
    options: Option<attrs::Options>,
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

fn field(name: &str, ty: &TypeSig, attrs: &Attrs, resolutions: &Resolutions) -> Field {
    Field {
        name: name.to_owned(),
        label: attrs
            .label
            .as_ref()
            .map_or_else(|| name.to_owned(), |l| l.text.clone()),
        placeholder: attrs.placeholder.as_ref().map(|p| p.text.clone()),
        default: attrs.default_json(),
        input: input(ty, attrs, resolutions),
    }
}

/// The last segment of a path: `Slider` for `web::Slider`.
fn short(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

fn input(ty: &TypeSig, attrs: &Attrs, resolutions: &Resolutions) -> Input {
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
        TypeSig::List(of) => Input::List {
            of: Box::new(input(of, &Attrs::default(), resolutions)),
        },
        TypeSig::Tuple(items) => Input::Tuple {
            items: items
                .iter()
                .map(|ty| input(ty, &Attrs::default(), resolutions))
                .collect(),
        },
        TypeSig::Struct { def, name, fields } => Input::Struct {
            name: name.clone(),
            fields: fields
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    field(
                        &f.name,
                        &f.ty,
                        &Attrs::of(resolutions, *def, i),
                        resolutions,
                    )
                })
                .collect(),
        },
        TypeSig::Enum { name, variants, .. } if variants.iter().all(|v| v.unit) => Input::Enum {
            name: name.clone(),
            variants: variants.iter().map(|v| v.name.clone()).collect(),
        },
        TypeSig::Native { name, args, .. } if name.starts_with("web::") => {
            native_input(short(name), args.first(), attrs)
        }
        TypeSig::Any => Input::Any,
        TypeSig::Unit
        | TypeSig::Enum { .. }
        | TypeSig::Native { .. }
        | TypeSig::Recursive { .. } => Input::Unsupported { ty: type_name(ty) },
    }
}

/// What filling in a form's values needs: the types, and the workspace's
/// files (for a `web::File` given by path).
struct Cx<'a> {
    registry: &'a Registry,
    fs: &'a SharedFs,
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
    sig: &FnSig,
    values: &Json,
) -> Result<Vec<Value>, String> {
    let cx = Cx { registry, fs };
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
            Ok(Value::int(n as i64))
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
            let chosen = string(json);
            let variant = variants
                .iter()
                .find(|v| v.name == chosen && v.unit)
                .ok_or_else(|| format!("{chosen:?} isn't one of {name}'s variants"))?;
            Ok(Value::adt(variant.def, Vec::new()))
        }
        TypeSig::Native { name, args, .. } if name.starts_with("web::") => {
            native(cx, short(name), args.first(), json)
        }
        TypeSig::Unit => Ok(Value::Unit),
        other => Err(format!("a form can't fill in a {}", type_name(other))),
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
        let Input::List { of } = &fields[2].input else {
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
