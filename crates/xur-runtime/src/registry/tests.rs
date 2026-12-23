use facet::Facet;

use super::*;
use crate::testing::{TestCx, fn_id};

const TEST_PRELUDE: &str = "\
#[try(unwrap = \"Ok\")]
pub enum Result<T, E = str> { Ok(T) Err(E) }
pub use Result::Ok;
pub use Result::Err;
#[try(unwrap = \"Some\")]
pub enum Option<T> { Some(T) None }
pub use Option::Some;
pub use Option::None;
";

#[derive(Facet, Debug, Clone, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

fn registry() -> Registry {
    let registry = Registry::new();
    registry
        .module("geo::shapes")
        .function("double", |x: i64| x * 2)
        .function("describe", |name: String, n: u8| format!("{name}#{n}"));
    registry
        .module("geo")
        .ty::<Point>()
        .function("new", |x: f64, y: f64| Point { x, y })
        .method("norm", |p: &Point| p.x.hypot(p.y))
        .method_mut("scale", |p: &mut Point, k: f64| {
            p.x *= k;
            p.y *= k;
        });
    registry
}

#[test]
fn decls_describe_the_module_tree() {
    let decls = registry().decls();
    assert_eq!(decls.len(), 1);
    let geo = &decls[0];
    assert_eq!(geo.name, "geo");
    assert_eq!(geo.modules[0].name, "shapes");
    assert_eq!(geo.modules[0].functions[1].name, "describe");
    assert_eq!(geo.types[0].name, "Point");
    assert_eq!(geo.types[0].functions[1].name, "norm");
    assert_eq!(geo.types[0].functions[2].name, "scale");
}

#[test]
fn typed_functions_convert_arguments_and_results() {
    let registry = registry();
    let mut cx = TestCx::new(&registry, TEST_PRELUDE);
    let double = fn_id(&registry, "geo::shapes::double");
    assert_eq!(cx.call(double, &[Value::int(21)]), Ok(Value::int(42)));
    let describe = fn_id(&registry, "geo::shapes::describe");
    assert_eq!(
        cx.call(describe, &[Value::str("p"), Value::int(3)]),
        Ok(Value::str("p#3"))
    );
}

#[test]
fn signatures_record_shapes() {
    let registry = registry();
    let signature = registry
        .function(fn_id(&registry, "geo::shapes::describe"))
        .signature
        .clone()
        .unwrap();
    assert_eq!(signature.params, [String::SHAPE, u8::SHAPE]);
    assert_eq!(signature.ret, String::SHAPE);
}

#[test]
fn a_string_named_return_type_still_produces_an_lsp_hint() {
    // A raw sig with a string-named return (`returns("record")`) must set a
    // return hint — otherwise the LSP can't infer the type. Previously only
    // `.lsp(..)` and shape-typed returns did, so named ones showed nothing.
    let registry = Registry::new();
    registry.module("m").raw_function_sig(
        "mk",
        RawSig::new().returns(TypeDesc::RECORD),
        |_cx, _args| Ok(Value::Unit),
    );
    assert!(matches!(
        registry.function(fn_id(&registry, "m::mk")).return_hint,
        Some(ReturnHint::Xur(XurType::Named("record", &[])))
    ));
}

#[test]
fn signatures_describe_types_without_shapes() {
    use crate::{Opt, OptionalArg, XurStr};
    let registry = Registry::new();
    registry.module("t").named_function(
        "find",
        &["text", "needle", "start"],
        |_t: XurStr, _n: Value, _s: OptionalArg<i64>| -> Opt<XurStr> { Opt(None) },
    );
    let f = registry.function(fn_id(&registry, "t::find"));
    let signature = f.signature.as_ref().unwrap();
    let names: Vec<_> = signature
        .param_types
        .iter()
        .map(|t| registry.type_desc_name(t))
        .collect();
    assert_eq!(names, ["str", "any", "i64"]);
    assert_eq!(signature.required, 2);
    assert_eq!(registry.type_desc_name(&signature.ret_type), "Option<str>");
}

fn new_point(cx: &mut TestCx<'_>, x: f64, y: f64) -> Value {
    let new = fn_id(cx.registry, "geo::Point::new");
    cx.call(new, &[Value::float(x), Value::float(y)]).unwrap()
}

#[test]
fn registered_types_are_native_objects() {
    let registry = registry();
    let mut cx = TestCx::new(&registry, TEST_PRELUDE);
    let point = new_point(&mut cx, 3.0, 4.0);
    let Value::Native(object) = &point else {
        panic!("expected a native object, found {point:?}");
    };
    assert_eq!(object.with(Point::clone), Some(Point { x: 3.0, y: 4.0 }));
    assert_eq!(
        cx.call(fn_id(&registry, "geo::Point::norm"), &[point]),
        Ok(Value::float(5.0))
    );
}

#[test]
fn mutating_methods_change_the_object_in_place() {
    let registry = registry();
    let mut cx = TestCx::new(&registry, TEST_PRELUDE);
    let point = new_point(&mut cx, 1.0, 2.0);
    let alias = point.clone();
    let scale = fn_id(&registry, "geo::Point::scale");
    assert_eq!(cx.call(scale, &[point, Value::float(3.0)]), Ok(Value::Unit));
    let Value::Native(object) = &alias else {
        unreachable!()
    };
    assert_eq!(object.with(Point::clone), Some(Point { x: 3.0, y: 6.0 }));
}

#[test]
fn native_fields_display_and_equality() {
    let registry = registry();
    let mut cx = TestCx::new(&registry, TEST_PRELUDE);
    let (Value::Native(a), Value::Native(b)) =
        (new_point(&mut cx, 1.0, 2.0), new_point(&mut cx, 1.0, 2.0))
    else {
        unreachable!()
    };
    assert_eq!(registry.field(&cx, &a, "y"), Some(Ok(Value::float(2.0))));
    assert_eq!(registry.field(&cx, &a, "z"), None);
    assert_eq!(registry.display(&a), "Point { x: 1.0, y: 2.0 }");
    assert!(registry.native_eq(&a, &b));
}

#[test]
fn native_objects_inside_other_values_are_equal_by_value() {
    let registry = registry();
    let mut cx = TestCx::new(&registry, TEST_PRELUDE);
    let mut list_of = |x: f64| Value::list(vec![new_point(&mut cx, x, 2.0)]);
    assert_eq!(list_of(1.0), list_of(1.0));
    assert_ne!(list_of(1.0), list_of(3.0));
}

#[test]
fn bad_calls_are_runtime_errors() {
    let registry = registry();
    let mut cx = TestCx::new(&registry, TEST_PRELUDE);
    let double = fn_id(&registry, "geo::shapes::double");
    assert_eq!(
        cx.call(double, &[]).unwrap_err().message(),
        "expected 1 argument(s), found 0"
    );
    assert_eq!(
        cx.call(double, &[Value::str("x")]).unwrap_err().message(),
        "expected `i64`, found string"
    );
    // Both are the caller passing the wrong thing.
    for args in [vec![], vec![Value::str("x")]] {
        let kind = cx.call(double, &args).unwrap_err().kind();
        assert_eq!(kind, crate::RuntimeErrorKind::Type);
    }
}

#[test]
fn lazy_modules_are_registered_when_expanded() {
    let registry = Registry::new();
    registry.lazy_module("big::part", |m| {
        m.function("answer", || 42i64);
    });
    let decls = registry.decls();
    assert!(decls[0].modules[0].lazy);
    assert!(decls[0].modules[0].functions.is_empty());

    let expanded = registry.expand(&["big".into(), "part".into()]);
    assert!(!expanded.lazy);
    assert_eq!(expanded.functions[0].name, "answer");
    assert!(!registry.decls()[0].modules[0].lazy);
}

#[test]
fn registries_can_be_shared_between_threads() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Registry>();
}

#[test]
fn lazy_modules_can_fill_in_submodules() {
    let registry = Registry::new();
    registry.lazy_module("lib", |module| {
        module.function("top", || 1i64);
        module.submodule("inner").function("deep", || 2i64);
    });
    assert!(registry.decls()[0].lazy);
    let expanded = registry.expand(&["lib".to_owned()]);
    assert_eq!(expanded.functions[0].name, "top");
    assert_eq!(expanded.modules[0].name, "inner");
    assert_eq!(expanded.modules[0].functions[0].name, "deep");
}

#[test]
fn shape_xur_name_maps_rust_types() {
    let registry = registry();
    assert_eq!(registry.shape_xur_name(String::SHAPE), "str");
    assert_eq!(registry.shape_xur_name(bool::SHAPE), "bool");
    assert_eq!(registry.shape_xur_name(i64::SHAPE), "i64");
    assert_eq!(registry.shape_xur_name(f64::SHAPE), "f64");
    assert_eq!(registry.shape_xur_name(<Vec<String>>::SHAPE), "list<str>");
    assert_eq!(registry.shape_xur_name(<Vec<u8>>::SHAPE), "bytes");
    assert_eq!(registry.shape_xur_name(<()>::SHAPE), "()");
    // Generic types keep their type arguments.
    assert_eq!(
        registry.shape_xur_name(<Result<Vec<String>, String>>::SHAPE),
        "Result<list<str>, str>",
    );
    assert_eq!(
        registry.shape_xur_name(<Option<String>>::SHAPE),
        "Option<str>"
    );
    // Registered types use their xur name.
    assert_eq!(registry.shape_xur_name(Point::SHAPE), "Point");
    // shape_type_param extracts generic arguments.
    assert_eq!(
        registry.shape_type_param(<Result<Vec<String>, String>>::SHAPE, 0),
        Some("list<str>".into()),
    );
    assert_eq!(
        registry.shape_type_param(<Result<Vec<String>, String>>::SHAPE, 1),
        Some("str".into()),
    );
    assert_eq!(
        registry.shape_type_param(<Option<i64>>::SHAPE, 0),
        Some("i64".into()),
    );
    assert_eq!(registry.shape_type_param(String::SHAPE, 0), None);
}

#[test]
fn named_methods_put_self_first() {
    #[derive(Facet, Clone)]
    struct Counter {
        n: i64,
    }
    let registry = Registry::new();
    registry
        .module("t")
        .ty::<Counter>()
        .named_method("add", &["by"], |c: &Counter, by: i64| c.n + by);
    registry.builtin(BuiltinType::Str).named_method(
        "repeat_n",
        &["times"],
        |s: &str, times: i64| s.repeat(times as usize),
    );
    let add = registry.function(fn_id(&registry, "t::Counter::add"));
    assert_eq!(add.param_names, ["self", "by"]);
    let repeat = registry
        .builtin_method(BuiltinType::Str, "repeat_n")
        .unwrap();
    assert_eq!(registry.function(repeat).param_names, ["times"]);
}

#[test]
fn type_shapes_carry_doc_comments() {
    /// A thing with a size.
    #[derive(Facet, Clone)]
    struct Box2 {
        /// How big it is.
        size: i64,
    }
    let registry = Registry::new();
    registry.module("t").ty::<Box2>();
    let id = registry.type_id_by_name("Box2").unwrap();
    let shape = registry.type_shape(id);
    assert_eq!(shape.doc, [" A thing with a size."]);
    let Type::User(UserType::Struct(st)) = shape.ty else {
        panic!("a struct");
    };
    assert_eq!(st.fields[0].doc, [" How big it is."]);
}

#[test]
fn type_doc_and_variant_doc_read_facet_comments() {
    /// A greeting mood.
    #[derive(Facet, Clone)]
    #[repr(u8)]
    enum Mood {
        /// Feeling good.
        Happy,
        Plain,
    }
    let registry = Registry::new();
    registry.module("t").ty::<Mood>();
    let id = registry.type_id_by_name("Mood").unwrap();
    // Type-level and documented-variant docs come through, joined and trimmed.
    assert_eq!(registry.type_doc(id).as_deref(), Some("A greeting mood."));
    assert_eq!(
        registry.variant_doc(id, "Happy").as_deref(),
        Some("Feeling good.")
    );
    // Undocumented and unknown variants yield None.
    assert_eq!(registry.variant_doc(id, "Plain"), None);
    assert_eq!(registry.variant_doc(id, "Nope"), None);
}

#[test]
fn dyn_values_describe_themselves() {
    use crate::desc::{Int, ListOf, T, Tuple2};
    use crate::{Dyn, Opt};
    let registry = Registry::new();
    registry
        .builtin(BuiltinType::List)
        .named_method(
            "first_of",
            &["fallback"],
            |list: &[Value], fallback: Dyn<T>| {
                Opt(Some(Dyn::<T>::new(
                    list.first().cloned().unwrap_or(fallback.0),
                )))
            },
        )
        .method("pairs", |_list: &[Value]| -> Dyn<ListOf<Tuple2<Int, T>>> {
            Dyn::new(Value::list(Vec::new()))
        });
    let describe = |name: &str| {
        let id = registry.builtin_method(BuiltinType::List, name).unwrap();
        let f = registry.function(id);
        let sig = f.signature.as_ref().unwrap();
        let params: Vec<_> = sig
            .param_types
            .iter()
            .map(|t| registry.type_desc_name(t))
            .collect();
        (params, registry.type_desc_name(&sig.ret_type))
    };
    assert_eq!(
        describe("first_of"),
        (vec!["T".to_string()], "Option<T>".to_string())
    );
    assert_eq!(describe("pairs"), (vec![], "list<(i64, T)>".to_string()));
}

crate::one_of! {
    #[allow(dead_code)]
    enum Small {
        Int(i64),
        Text(crate::XurStr),
    }
}

crate::one_of! {
    #[allow(dead_code)]
    enum Many {
        A(i64),
        B(f64),
        C(bool),
        D(crate::XurStr),
    }
}

crate::one_of! {
    #[allow(dead_code)]
    enum ManyArg as "Plenty" {
        A(i64),
        B(f64),
        C(bool),
        D(crate::XurStr),
    }
}

#[test]
fn long_named_unions_show_their_name() {
    use crate::OneOf;
    let registry = Registry::new();
    registry
        .module("t")
        .named_function("small", &["x"], |_x: OneOf<Small>| ())
        .named_function("many", &["x"], |_x: OneOf<Many>| ())
        .named_function("plenty", &["x"], |_x: OneOf<ManyArg>| ());
    let param = |name: &str| {
        let f = registry.function(fn_id(&registry, name));
        registry.type_desc_name(&f.signature.as_ref().unwrap().param_types[0])
    };
    assert_eq!(param("t::small"), "i64 | str");
    assert_eq!(param("t::many"), "Many");
    assert_eq!(param("t::plenty"), "Plenty");
    let tree = crate::doc::dump(&registry, &[]);
    assert_eq!(tree.aliases["Many"], ["i64", "f64", "bool", "str"]);
}

#[test]
fn enums_only_convert_from_their_own_values() {
    use crate::convert::{from_value, into_value};

    #[derive(Facet, Debug, Clone, Copy, PartialEq)]
    #[repr(u8)]
    enum Builder {
        New,
        Append,
    }
    #[derive(Facet, Debug, Clone, Copy, PartialEq)]
    #[repr(u8)]
    enum List {
        New,
        Add,
    }

    let registry = Registry::new();
    let mut m = registry.module("t");
    m.ty::<Builder>();
    m.ty::<List>();
    let cx = TestCx::new(&registry, TEST_PRELUDE);

    let list_new = into_value(&cx, List::New).unwrap();
    assert_eq!(from_value::<List>(&cx, &list_new), Ok(List::New));
    // Same variant name, different enum.
    assert!(from_value::<Builder>(&cx, &list_new).is_err());
}

#[test]
fn type_functions_are_found_by_name_and_the_first_registration_wins() {
    let registry = registry();
    registry
        .module("geo")
        .ty::<Point>()
        .method("norm", |p: &Point| p.x + p.y);
    let ty = registry
        .type_id_by_name("Point")
        .expect("Point is registered");
    let norm = registry.type_function(ty, "norm").expect("norm exists");
    assert_eq!(registry.function(norm).name, "norm");
    assert_eq!(
        registry.type_function_sym(ty, Symbol::intern("norm")),
        Some(norm)
    );
    let mut cx = TestCx::new(&registry, TEST_PRELUDE);
    let point = new_point(&mut cx, 3.0, 4.0);
    // The first `norm` (hypot), not the later one (sum).
    assert_eq!(cx.call(norm, &[point]), Ok(Value::float(5.0)));
    assert!(registry.type_function(ty, "missing").is_none());
}

#[test]
fn builtin_methods_are_found_by_name_and_listed_sorted() {
    let registry = Registry::new();
    registry
        .builtin(BuiltinType::List)
        .function("zeta", |_: i64| 0_i64)
        .function("alpha", |_: i64| 0_i64);
    assert!(registry.builtin_method(BuiltinType::List, "zeta").is_some());
    assert_eq!(
        registry.builtin_method_sym(BuiltinType::List, Symbol::intern("alpha")),
        registry.builtin_method(BuiltinType::List, "alpha"),
    );
    assert!(registry.builtin_method(BuiltinType::Str, "alpha").is_none());
    assert_eq!(
        registry.builtin_methods(BuiltinType::List),
        ["alpha", "zeta"]
    );
}

#[test]
fn every_change_advances_the_epoch() {
    let registry = Registry::new();
    let before = registry.epoch();
    registry.module("m").function("f", |x: i64| x);
    assert!(registry.epoch() > before);
}

#[test]
fn comparing_two_objects_in_opposite_orders_on_two_threads_finishes() {
    let registry = std::sync::Arc::new(registry());
    let ty = registry.type_of_shape(Point::SHAPE).unwrap();
    let object = || std::sync::Arc::new(NativeObject::new(ty, Point { x: 1.0, y: 2.0 }));
    let (left, right) = (object(), object());
    let (sender, receiver) = std::sync::mpsc::channel();
    for (a, b) in [(left.clone(), right.clone()), (right, left)] {
        let registry = std::sync::Arc::clone(&registry);
        let sender = sender.clone();
        std::thread::spawn(move || {
            for _ in 0..20_000 {
                assert!(registry.native_eq(&a, &b));
            }
            let _ = sender.send(());
        });
    }
    for _ in 0..2 {
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("both threads finished");
    }
}

/// Runs `work` on another thread, failing the test if it hasn't finished in
/// a few seconds (a hang or a deadlock).
fn finishes<R: Send + 'static>(work: impl FnOnce() -> R + Send + 'static) -> R {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the work finished")
}

#[test]
fn a_method_called_on_an_object_from_inside_one_of_its_methods_is_an_error() {
    let message = finishes(|| {
        let registry = registry();
        // Holds the object while it calls `callback` with it, as a method
        // taking a callback does.
        registry
            .module("geo")
            .ty_existing::<Point>()
            .raw_function("apply", |cx, args| {
                let [Value::Native(object), callback] = args else {
                    return Err(RuntimeError::new("expected a point and a function"));
                };
                object
                    .with(|_: &Point| cx.call(callback, &[args[0].clone()]))
                    .expect("the object is a point")
            });
        let mut cx = TestCx::new(&registry, TEST_PRELUDE);
        let point = new_point(&mut cx, 3.0, 4.0);
        let apply = fn_id(&registry, "geo::Point::apply");
        let norm = fn_id(&registry, "geo::Point::norm");
        let scale = fn_id(&registry, "geo::Point::scale");
        // Reading the object while it is held is refused too.
        let Value::Native(object) = &point else {
            unreachable!()
        };
        let held = object.with(|_: &Point| {
            (
                registry.field(&cx, object, "x"),
                registry.display(object),
                object.try_with(|p: &Point| p.x).is_err(),
                object.try_with_peek(|_| ()).is_err(),
            )
        });
        assert!(matches!(held, Some((Some(Err(_)), _, true, true))));
        assert_eq!(held.unwrap().1, "<Point>");
        // Afterwards the object is free again.
        assert_eq!(
            cx.call(norm, std::slice::from_ref(&point)),
            Ok(Value::float(5.0))
        );
        let scaled = cx.call(apply, &[point.clone(), Value::NativeFn(scale)]);
        assert!(scaled.is_err());
        cx.call(apply, &[point, Value::NativeFn(norm)])
            .unwrap_err()
            .into_message()
    });
    assert_eq!(
        message,
        "`Point` is in use: one of its methods is still running"
    );
}

#[test]
fn an_object_in_use_on_another_thread_is_waited_for() {
    let ty = registry().type_of_shape(Point::SHAPE).unwrap();
    let object = std::sync::Arc::new(NativeObject::new(ty, Point { x: 1.0, y: 2.0 }));
    let other = std::sync::Arc::clone(&object);
    let (started, has_started) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        other.with_mut(|p: &mut Point| {
            started.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            p.x = 7.0;
        })
    });
    has_started.recv().unwrap();
    assert_eq!(object.try_with(|p: &Point| p.x), Ok(Some(7.0)));
    holder.join().unwrap();
}

#[test]
fn a_method_that_changes_its_receiver_refuses_a_copy_built_from_a_record() {
    let registry = registry();
    let mut cx = TestCx::new(&registry, TEST_PRELUDE);
    // A point held as a record of its fields rather than as the Rust value.
    let record = Value::record(crate::Record {
        ty: registry.type_of_shape(Point::SHAPE),
        variant: None,
        fields: vec![
            (Symbol::intern("x"), Value::float(3.0)),
            (Symbol::intern("y"), Value::float(4.0)),
        ],
    });
    // A method that only reads works on a copy built from the fields.
    let norm = fn_id(&registry, "geo::Point::norm");
    assert_eq!(
        cx.call(norm, std::slice::from_ref(&record)),
        Ok(Value::float(5.0))
    );
    // One that changes the receiver would change only the copy.
    let scale = fn_id(&registry, "geo::Point::scale");
    assert_eq!(
        cx.call(scale, &[record, Value::float(2.0)])
            .unwrap_err()
            .message(),
        "a method that changes a `Point` was called on a record of one: \
         the change would be made to a copy and lost"
    );
    // A value that isn't a point at all is still a type mismatch.
    assert_eq!(
        cx.call(scale, &[Value::int(1), Value::float(2.0)])
            .unwrap_err()
            .message(),
        "expected `Point`, found integer"
    );
}

#[test]
fn an_enums_functions_are_registered_once() {
    use xur_resolve::NativeProvider;
    let registry = registry();
    let first = registry.register_enum_builtins(xur_resolve::DefId::from_u32(7));
    let (count, epoch) = (registry.function_count(), registry.epoch());
    let again = registry.register_enum_builtins(xur_resolve::DefId::from_u32(7));
    assert_eq!(registry.function_count(), count);
    assert_eq!(registry.epoch(), epoch);
    let ids = |decls: &[NativeFnDecl]| {
        decls
            .iter()
            .map(|d| (d.name.clone(), d.id))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&first), ids(&again));
    // Another enum gets its own.
    let other = registry.register_enum_builtins(xur_resolve::DefId::from_u32(8));
    assert_eq!(registry.function_count(), count + other.len());
    assert_ne!(ids(&first), ids(&other));
}

#[test]
fn the_epoch_changes_only_once_a_change_can_be_seen() {
    let registry = std::sync::Arc::new(registry());
    let before = registry.epoch();
    let reading = registry.read();
    let writer = {
        let registry = std::sync::Arc::clone(&registry);
        std::thread::spawn(move || {
            registry.module("late").function("answer", || 42i64);
        })
    };
    // The writer is waiting for this reader. Until it gets in, nothing a
    // reader can see has changed, so a lookup cached now must stay valid.
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(registry.epoch(), before);
    drop(reading);
    writer.join().unwrap();
    assert_ne!(registry.epoch(), before);
}

#[test]
fn a_function_is_complete_when_it_is_first_handed_out() {
    let registry = registry();
    registry.module("geo").raw_function_sig(
        "origin",
        RawSig::new().returns(TypeDesc::of::<Point>()),
        |cx, _| crate::convert::into_value(cx, Point { x: 0.0, y: 0.0 }),
    );
    // Holding a function doesn't get in the way of registering more.
    let held = registry.function(fn_id(&registry, "geo::origin"));
    assert!(held.raw_sig.is_some());
    assert!(matches!(held.return_hint, Some(ReturnHint::Shape(_))));
    registry
        .module("geo")
        .raw_function_sig("nothing", RawSig::new(), |_, _| Ok(Value::Unit));
    let nothing = registry.function(fn_id(&registry, "geo::nothing"));
    assert!(matches!(
        nothing.return_hint,
        Some(ReturnHint::Xur(XurType::Unit))
    ));
}

#[derive(Facet, Debug, Clone, PartialEq)]
struct Thing {
    n: u32,
}

#[derive(Facet, Debug, Clone, PartialEq)]
struct Limit {
    max: u32,
}

#[test]
fn an_attribute_is_found_in_the_module_its_path_names() {
    use xur_resolve::{AttrInput, AttrLit, AttributeKind, NativeProvider};
    let registry = Registry::new();
    registry
        .module("first")
        .register_attribute::<crate::DisableJit>("mark", AttributeKind::Module);
    registry.lazy_module("second::inner", |m| {
        m.register_attribute::<Limit>("mark", AttributeKind::Field);
    });
    assert_eq!(
        registry.attribute_kind(&["first", "mark"]),
        Some(AttributeKind::Module)
    );
    assert_eq!(
        registry.attribute_kind(&["second", "inner", "mark"]),
        Some(AttributeKind::Field)
    );
    assert_eq!(registry.attribute_kind(&["second", "mark"]), None);
    assert_eq!(registry.attribute_kind(&["first", "other"]), None);
    // A bare name is the first attribute registered under it.
    assert_eq!(
        registry.attribute_kind(&["mark"]),
        Some(AttributeKind::Module)
    );

    let input = AttrInput {
        pairs: vec![("max".into(), AttrLit::Int(9))],
        ..AttrInput::default()
    };
    let parsed = registry
        .parse_attribute(&["second", "inner", "mark"], &input)
        .expect("the attribute is registered")
        .expect("the arguments parse");
    assert_eq!(parsed.downcast_ref::<Limit>(), Some(&Limit { max: 9 }));
}

#[test]
fn a_bare_attribute_name_is_the_first_one_registered() {
    use xur_resolve::{AttributeKind, NativeProvider};
    let registry = Registry::new();
    // `early` is created first, but `late` registers the attribute first.
    registry.module("early");
    registry
        .module("late")
        .register_attribute::<Limit>("mark", AttributeKind::Field);
    registry
        .module("early")
        .register_attribute::<crate::DisableJit>("mark", AttributeKind::Module);
    assert_eq!(
        registry.attribute_kind(&["mark"]),
        Some(AttributeKind::Field)
    );
}

#[test]
fn types_are_found_by_name_and_by_module() {
    let registry = Registry::new();
    registry.module("first").ty::<Thing>();
    registry.lazy_module("second", |m| {
        m.ty_named::<Limit>("Thing");
        m.repr_enum("Mode", &[("On", 1)]);
    });
    let first = registry.type_id_by_name("Thing").unwrap();
    assert_eq!(registry.type_of_shape(Thing::SHAPE), Some(first));
    assert_eq!(registry.type_id_in("first", "Thing"), Some(first));
    // The same name in another module is another type.
    let second = registry.type_id_in("second", "Thing").unwrap();
    assert_eq!(registry.type_of_shape(Limit::SHAPE), Some(second));
    assert_ne!(first, second);
    // The bare name stays the first registered.
    assert_eq!(registry.type_id_by_name("Thing"), Some(first));
    assert!(registry.type_id_by_name("Mode").is_some());
    assert_eq!(registry.type_id_in("first", "Mode"), None);
    assert_eq!(registry.type_id_in("nowhere", "Thing"), None);
    assert_eq!(registry.type_id_by_name("Missing"), None);
}

#[test]
fn a_type_or_module_that_is_not_there_can_be_asked_for_without_a_panic() {
    let registry = registry();
    let mut geo = registry.module("geo");
    assert!(geo.try_ty_existing::<Point>().is_some());
    assert!(geo.try_ty_existing::<Thing>().is_none());
    assert!(registry.try_expand(&["geo".to_owned()]).is_some());
    assert!(registry.try_expand(&["nowhere".to_owned()]).is_none());
}

#[test]
#[should_panic(expected = "must be registered before methods are added to it")]
fn adding_methods_to_an_unregistered_type_says_so() {
    registry().module("geo").ty_existing::<Thing>();
}

#[test]
fn the_registry_and_its_functions_can_be_debug_printed() {
    let registry = registry();
    let shown = format!("{registry:?}");
    assert!(
        shown.starts_with("Registry { functions: 5, types: 1, modules: 2"),
        "{shown}"
    );
    let norm = registry.function(fn_id(&registry, "geo::Point::norm"));
    let shown = format!("{norm:?}");
    assert!(shown.starts_with("NativeFn { name: \"norm\""), "{shown}");
    assert!(format!("{:?}", registry.module("geo")).starts_with("ModuleBuilder"));
}

crate::one_of! {
    #[allow(dead_code)]
    enum Scale {
        Factor(f64),
        Point(Point),
    }
}

#[test]
fn a_value_no_option_of_a_union_takes_names_the_options_and_the_value() {
    use crate::OneOf;
    let registry = registry();
    registry
        .module("t")
        .function("small", |_x: OneOf<Small>| ())
        .function("many", |_x: OneOf<Many>| ())
        .function("scale", |_x: OneOf<Scale>| ());
    let mut cx = TestCx::new(&registry, TEST_PRELUDE);
    let mut refused = |name: &str, value: Value| {
        let error = cx.call(fn_id(&registry, name), &[value]).unwrap_err();
        assert_eq!(error.kind(), crate::RuntimeErrorKind::Type);
        error.into_message()
    };
    assert_eq!(
        refused("t::small", Value::float(1.5)),
        "expected i64 or str, found float"
    );
    assert_eq!(
        refused("t::many", Value::list(vec![])),
        "expected i64, f64, bool or str, found list"
    );
    // Registered types go by their Xur names.
    assert_eq!(
        refused("t::scale", Value::str("big")),
        "expected f64 or Point, found string"
    );
}

#[test]
fn a_rest_parameter_takes_every_remaining_argument() {
    use crate::Rest;
    let registry = registry();
    registry
        .module("m")
        .function("sum", |first: i64, others: Rest<i64>| {
            first + others.0.iter().sum::<i64>()
        });
    registry
        .module("geo")
        .ty::<Point>()
        .method("count", |_: &Point, values: Rest<Value>| {
            values.0.len() as i64
        });
    let mut cx = TestCx::new(&registry, TEST_PRELUDE);

    let sum = fn_id(&registry, "m::sum");
    let ints = |values: &[i64]| values.iter().map(|&v| Value::int(v)).collect::<Vec<_>>();
    assert_eq!(cx.call(sum, &ints(&[1])), Ok(Value::int(1)));
    assert_eq!(cx.call(sum, &ints(&[1, 2])), Ok(Value::int(3)));
    assert_eq!(cx.call(sum, &ints(&[1; 40])), Ok(Value::int(40)));
    assert_eq!(
        cx.call(sum, &[]).unwrap_err().message(),
        "expected at least 1 argument(s), found 0"
    );
    let wrong = [Value::int(1), Value::int(2), Value::str("x")];
    assert_eq!(
        cx.call(sum, &wrong).unwrap_err().kind(),
        crate::RuntimeErrorKind::Type
    );

    let point = new_point(&mut cx, 3.0, 4.0);
    let count = fn_id(&registry, "geo::Point::count");
    assert_eq!(
        cx.call(count, std::slice::from_ref(&point)),
        Ok(Value::int(0))
    );
    let mixed = [point, Value::int(1), Value::str("x")];
    assert_eq!(cx.call(count, &mixed), Ok(Value::int(2)));
}

#[test]
#[should_panic(expected = "a `Rest` parameter must be a native function's last")]
fn a_rest_parameter_before_another_is_refused() {
    use crate::Rest;
    Registry::new()
        .module("m")
        .function("f", |_: Rest<i64>, last: i64| last);
}
