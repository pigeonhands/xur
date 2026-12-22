use super::arguments::{base64, hex};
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
