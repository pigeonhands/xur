//! Converting between Rust values and Xur values, driven by facet shapes.
//!
//! | Rust                               | Xur                          |
//! | ---------------------------------- | ---------------------------- |
//! | `bool`                             | `bool`                       |
//! | integers                           | integers (range-checked)     |
//! | `f32`, `f64`                       | floats                       |
//! | `String`, `&str`, `char`           | strings                      |
//! | `()`                               | `()`                         |
//! | tuples                             | tuples                       |
//! | `Vec<T>`, arrays, slices           | lists                        |
//! | `Option<T>`, `Result<T, E>`        | the prelude's `Option`, `Result` |
//! | `Vec<u8>`, `&[u8]`, `[u8; N]`      | bytes                        |
//! | registered types                   | native objects               |
//! | other structs and enums            | records, named by a type registered for their shape |
//! | `Box<T>`, `Rc<T>`, `Arc<T>`, `&T` | the value pointed at         |
//! | opaque types of 1, 2, 4 or 8 bytes with no padding, like bitflags | their bits, as an integer |

mod from_value;
mod pointer;
mod to_value;

use std::any::Any;
use std::sync::Arc;

use facet::{Facet, Partial, Peek, ScalarType, Shape};
use xur_resolve::{DefId, NativeTypeId};
use xur_span::Span;

use crate::value::{NativeObject, Record};
use crate::{IntValue, LangItems, Registry, RunResult, RuntimeError, RuntimeErrorKind, Value};

pub(crate) use from_value::{Builder, build};
use from_value::{Direct, convert_scalar};
pub use to_value::peek_to_value;
use to_value::{is_enum_shape, peek_entry_to_value, peek_enum_fields};

/// What conversions need to know about the running program.
pub trait ConvertCx {
    fn lang(&self) -> &LangItems;
    /// The registry, for converting registered types.
    fn registry(&self) -> &Registry;
    /// A thread-safe handle for invoking callbacks, when this context is backed by
    /// a running interpreter. `None` for conversion contexts without one (e.g. test
    /// harnesses), so a callback-taking argument ([`XurFn`](crate::marshal::XurFn))
    /// fails cleanly there. Lets a typed argument capture an invoker during its own
    /// conversion, which only sees `&dyn ConvertCx`.
    fn call_handle(&self) -> Option<Arc<dyn CallHandle>> {
        None
    }
    /// The generic arguments the native call was made with, as in
    /// `type_name::<T>()` or a turbofish such as `bind::<fn(..) -> ..>`. Empty for
    /// contexts without a running interpreter (conversion/test harnesses). Lets a
    /// typed argument read the turbofish during its own conversion, which only
    /// sees `&dyn ConvertCx` (e.g. [`FromArg`](crate::marshal::FromArg) types that
    /// carry a signature). The richer [`Context`](crate::registry::Context)
    /// inherits this.
    fn type_args(&self) -> &[crate::TypeRef] {
        &[]
    }
    /// A `file:line:col` location for `span`, for reporting errors raised inside
    /// a native callback (e.g. an egui draw function) where the span would
    /// otherwise be lost. Empty if it can't be resolved, as in contexts without
    /// a program (conversion/test harnesses). A stored callback
    /// ([`XurFn`](crate::marshal::XurFn)) reaches it through its call handle.
    fn describe_span(&self, span: Span) -> String {
        let _ = span;
        String::new()
    }
    /// The integer a `#[repr(inttype)]` enum variant stands for, if `def` is
    /// one. `None` in contexts without a program (conversion/test
    /// harnesses). An integer parameter takes such a variant as its value,
    /// so one flag converts as a combination of flags does.
    fn repr_value(&self, def: DefId) -> Option<i64> {
        let _ = def;
        None
    }
}

/// A thread-safe handle for invoking a xur callable (`Value::Fn`/closure) outside
/// the normal execution path — the storable, `Context`-free counterpart to
/// `Context::call`, implemented by the VM's `SharedHandle`. Being a [`ConvertCx`]
/// too, one handle both invokes a callback and marshals its arguments and result.
pub trait CallHandle: ConvertCx + Send + Sync {
    /// Invokes the callable `callee` with `args`. Takes an `Arc<Self>` receiver so
    /// the implementor (the VM's shared state) can hand itself to a fresh
    /// interpreter — this is why `call_handle` can return the shared `Arc` directly,
    /// with no extra wrapper allocation.
    fn call(self: Arc<Self>, callee: &Value, args: &[Value]) -> RunResult<Value>;
    /// [`call`](Self::call), with an `Err(..)` the callable returns made the
    /// error it holds, for callers that have no use for a script's `Result`.
    fn call_raising_err(self: Arc<Self>, callee: &Value, args: &[Value]) -> RunResult<Value>;
    /// Reports `error`, raised by a callable that native code called where no
    /// script is waiting for the result: to the host, or on standard error.
    fn report_error(&self, error: &RuntimeError) {
        eprintln!("error in a callback: {}", error.message());
    }
    /// The callable's declared parameter types, one per parameter (`None` where a
    /// type was left to be inferred); `None` if `callee` isn't callable or its
    /// types are unavailable. For callers that build arguments dynamically.
    fn param_types(&self, callee: &Value) -> Option<Vec<Option<xur_resolve::RtType>>> {
        let _ = callee;
        None
    }
    /// The callable's declared return type; `None` if it declares none, if
    /// `callee` isn't callable or if its types are unavailable.
    fn return_type(&self, callee: &Value) -> Option<xur_resolve::RtType> {
        let _ = callee;
        None
    }
    /// The type `T` when `ty` is `Option<T>` written with its type argument;
    /// `None` for any other type, and for an `Option` whose argument isn't
    /// known.
    fn option_item_type(&self, ty: &xur_resolve::RtType) -> Option<xur_resolve::RtType> {
        let _ = ty;
        None
    }
}

/// Converts a Rust value to a Xur value, cloning it if it is of a
/// registered type.
pub fn to_value<T: Facet<'static>>(cx: &dyn ConvertCx, value: &T) -> RunResult<Value> {
    peek_to_value(cx, Peek::new(value))
}

/// Converts a Rust value to a Xur value, moving it into a native object if
/// it is of a registered type.
///
/// An `i64` or a `bool`, which most native functions that return a number or
/// an answer return, is that Xur value whatever the registry holds: a
/// [`converter`](Registry::converter) for one of them is not asked.
pub fn into_value<T: Facet<'static> + Send + 'static>(
    cx: &dyn ConvertCx,
    value: T,
) -> RunResult<Value> {
    // Which `T` this is is known when it is compiled, so this costs nothing
    // for any other type.
    let any: &dyn Any = &value;
    if let Some(int) = any.downcast_ref::<i64>() {
        return Ok(Value::Int(IntValue::I64(*int)));
    }
    if let Some(on) = any.downcast_ref::<bool>() {
        return Ok(Value::Bool(*on));
    }
    let entry = cx.registry().shape_entry(T::SHAPE);
    match entry.native {
        Some(ty) if is_enum_shape(T::SHAPE) => {
            let (variant, fields) = peek_enum_fields(cx, Peek::new(&value))?;
            let object = NativeObject::new(ty, value);
            Ok(Value::native_enum(crate::value::NativeEnum {
                object: object.into(),
                variant,
                fields,
            }))
        }
        Some(ty) => Ok(Value::native(NativeObject::new(ty, value))),
        // Not a native type: convert by shape, with the entry already found.
        None => peek_entry_to_value(cx, Peek::new(&value), entry),
    }
}

/// Converts a Xur value to a Rust value of type `T`, failing with a runtime
/// error if the value doesn't fit.
pub fn from_value<T: Facet<'static>>(cx: &dyn ConvertCx, value: &Value) -> RunResult<T> {
    // A scalar that isn't a registered native type converts straight into a
    // `T`, through the same table `build` uses, with no `Partial` on the heap.
    if let Some(scalar) = ScalarType::try_from_shape(T::SHAPE)
        && cx.registry().type_of_shape(T::SHAPE).is_none()
    {
        let mut out = None;
        convert_scalar(cx, Direct(&mut out), T::SHAPE, scalar, value)?;
        if let Some(converted) = out {
            return Ok(converted);
        }
    }
    let partial = Partial::alloc_owned::<T>().map_err(reflect_error)?;
    let partial = build(cx, partial, value)?;
    let heap_value = partial.build().map_err(reflect_error)?;
    heap_value.materialize::<T>().map_err(reflect_error)
}

/// Builds the native value of the shape-registered type `ty` from a record of
/// its fields — as a script's `Type { .. }` / `Type::Variant(..)` literal
/// produces — by constructing the real Rust value and converting it back to a
/// native object. A type whose shape cannot be held natively (not `Clone`)
/// comes back as a record of the same fields, so construction still succeeds.
pub fn record_to_native(cx: &dyn ConvertCx, ty: NativeTypeId, record: Record) -> RunResult<Value> {
    let shape = cx.registry().type_shape(ty);
    let record = Value::record(record);
    // SAFETY: `shape` is a registered type's shape, which facet can allocate
    // and build a value of.
    let partial = unsafe { Partial::alloc_shape_owned(shape) }.map_err(reflect_error)?;
    let partial = build(cx, partial, &record)?;
    let heap = partial.build().map_err(reflect_error)?;
    peek_to_value(cx, heap.peek())
}

/// A record of the live fields of native `object`, read through its shape —
/// for data operations (JSON, structural printing) that want field name/value
/// pairs rather than the opaque native value. `None` for a type with no
/// reflectable fields (an opaque `ty::<T>` type).
pub fn native_object_to_record(
    cx: &dyn ConvertCx,
    object: &NativeObject,
) -> RunResult<Option<Record>> {
    let registry = cx.registry();
    let Some(ctor) = registry.record_ctor(object.ty, None) else {
        return Ok(None);
    };
    let mut fields = Vec::with_capacity(ctor.fields.len());
    for name in ctor.fields {
        let value = match registry.field(cx, object, name.as_str()) {
            Some(result) => result?,
            None => Value::Unit,
        };
        fields.push((name, value));
    }
    Ok(Some(Record {
        ty: Some(object.ty),
        variant: None,
        fields,
    }))
}

fn mismatch(shape: &Shape, value: &Value) -> RuntimeError {
    type_error(format!("expected `{shape}`, found {}", value.kind()))
}

fn unsupported(shape: &Shape) -> RuntimeError {
    type_error(format!("`{shape}` cannot be converted to a Xur value"))
}

pub fn reflect_error(error: impl std::fmt::Display) -> RuntimeError {
    type_error(format!("conversion failed: {error}"))
}

/// An error for a value of the wrong type, or one that doesn't fit the type
/// asked for.
pub(crate) fn type_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::of_kind(RuntimeErrorKind::Type, message)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use xur_resolve::Program;
    use xur_span::MemoryFileLoader;

    use super::*;
    use crate::value::{FloatValue, IntValue};
    use xur_span::Symbol;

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
        label: String,
    }

    #[derive(Facet, Debug, Clone, PartialEq)]
    struct Label {
        text: String,
    }

    #[derive(Facet, Debug, Clone, PartialEq)]
    #[repr(C)]
    enum Shape {
        Empty,
        Circle(f64),
        Rect { w: u32, h: u32 },
    }

    #[derive(Facet, Debug, Clone, PartialEq)]
    struct Drawing {
        shape: Shape,
        data: Vec<u8>,
        magic: [u8; 2],
    }

    /// Registers `Point`; `Label` stays unregistered.
    pub(super) struct Cx(pub(super) LangItems, pub(super) Registry);

    impl ConvertCx for Cx {
        fn lang(&self) -> &LangItems {
            &self.0
        }

        fn registry(&self) -> &Registry {
            &self.1
        }
    }

    pub(super) fn cx() -> Cx {
        let loader = MemoryFileLoader::new([("main.xur", "")]);
        let (program, _) = Program::load(
            Path::new("main.xur"),
            Box::new(loader),
            Box::new(Vec::new()),
            Some(TEST_PRELUDE),
        )
        .unwrap();
        let registry = Registry::new();
        registry.module("geo").ty::<Point>();
        registry.module("geo").ty::<Drawing>();
        Cx(program.lang_items().expect("the test prelude"), registry)
    }

    fn round_trip<T: Facet<'static> + PartialEq + std::fmt::Debug>(value: T) -> Value {
        let cx = cx();
        let converted = to_value(&cx, &value).unwrap();
        assert_eq!(from_value::<T>(&cx, &converted).unwrap(), value);
        converted
    }

    #[test]
    fn scalars() {
        assert_eq!(round_trip(true), Value::Bool(true));
        assert_eq!(round_trip(42u8), Value::Int(IntValue::U8(42)));
        assert_eq!(round_trip(-7i64), Value::int(-7));
        assert_eq!(round_trip(1.5f64), Value::float(1.5));
        assert_eq!(round_trip(String::from("hi")), Value::str("hi"));
        assert_eq!(round_trip('x'), Value::str("x"));
        assert_eq!(round_trip(()), Value::Unit);
    }

    #[test]
    fn integer_widths_preserved() {
        let cx = cx();
        let v = to_value(&cx, &42u64).unwrap();
        assert!(matches!(v, Value::Int(IntValue::U64(42))));
        let v = to_value(&cx, &-1i8).unwrap();
        assert!(matches!(v, Value::Int(IntValue::I8(-1))));
        assert_eq!(
            from_value::<u64>(&cx, &Value::Int(IntValue::U64(u64::MAX))).unwrap(),
            u64::MAX
        );
    }

    #[test]
    fn compound_values() {
        assert_eq!(
            round_trip(vec![1u32, 2]),
            Value::list(vec![
                Value::Int(IntValue::U32(1)),
                Value::Int(IntValue::U32(2))
            ])
        );
        assert_eq!(
            round_trip((1i32, String::from("a"))),
            Value::tuple(vec![Value::Int(IntValue::I32(1)), Value::str("a")])
        );
        let lang = cx().0;
        assert_eq!(
            round_trip(Some(3u8)),
            Value::adt(lang.some, vec![Value::Int(IntValue::U8(3))])
        );
        assert_eq!(round_trip(None::<u8>), Value::adt(lang.none, vec![]));
        assert_eq!(
            round_trip(Err::<u8, String>("bad".into())),
            Value::adt(lang.err, vec![Value::str("bad")])
        );
    }

    #[test]
    fn byte_vectors_are_bytes() {
        assert_eq!(round_trip(vec![1u8, 255]), Value::bytes(vec![1, 255]));
    }

    #[test]
    fn registered_types_become_native_objects() {
        let point = Point {
            x: 1.0,
            label: "p".into(),
        };
        let cx = cx();
        let value = into_value(&cx, point.clone()).unwrap();
        let Value::Native(object) = &value else {
            panic!("expected a native object, found {value:?}");
        };
        assert_eq!(object.with(Point::clone), Some(point.clone()));
        assert_eq!(from_value::<Point>(&cx, &value).unwrap(), point);
        // Nested in other data, they are cloned in and out.
        let list = to_value(&cx, &vec![point.clone()]).unwrap();
        assert_eq!(from_value::<Vec<Point>>(&cx, &list).unwrap(), [point]);
    }

    #[test]
    fn other_structs_become_records() {
        let value = round_trip(Label { text: "l".into() });
        let Value::Record(record) = value else {
            panic!("expected a record, found {value:?}");
        };
        assert_eq!(record.field(Symbol::intern("text")), Some(&Value::str("l")));
    }

    #[test]
    fn out_of_range_integers_are_errors() {
        let error = from_value::<u8>(&cx(), &Value::Int(IntValue::I32(300))).unwrap_err();
        assert_eq!(error.message(), "300 does not fit in `u8`");
    }

    #[test]
    fn mismatched_values_are_errors() {
        let error = from_value::<u32>(&cx(), &Value::str("1")).unwrap_err();
        assert_eq!(error.message(), "expected `u32`, found string");
        let error = from_value::<Vec<u32>>(&cx(), &Value::int(1)).unwrap_err();
        assert_eq!(error.message(), "expected `Vec<u32>`, found integer");
    }

    #[test]
    fn enums_become_records_with_their_variant() {
        let value = round_trip(Shape::Rect { w: 2, h: 3 });
        let Value::Record(record) = &value else {
            panic!("expected a record, found {value:?}");
        };
        assert_eq!(record.variant, Some(Symbol::intern("Rect")));
        assert_eq!(
            record.field(Symbol::intern("h")),
            Some(&Value::Int(IntValue::U32(3)))
        );
        round_trip(Shape::Empty);
        round_trip(Shape::Circle(1.5));
    }

    #[test]
    fn shape_types_become_native_objects() {
        let cx = cx();
        let drawing = Drawing {
            shape: Shape::Circle(2.0),
            data: vec![1, 2],
            magic: *b"MZ",
        };
        let value = to_value(&cx, &drawing).unwrap();
        // Registered by shape only, yet held natively (as the live Rust value).
        let Value::Native(object) = &value else {
            panic!("expected a native object, found {value:?}");
        };
        assert_eq!(object.ty, cx.1.type_of_shape(Drawing::SHAPE).unwrap());
        // Fields are read lazily through the shape.
        let magic = cx.1.field(&cx, object, "magic").unwrap().unwrap();
        assert_eq!(magic, Value::bytes(b"MZ".to_vec()));
        // And it round-trips back to the Rust value.
        assert_eq!(from_value::<Drawing>(&cx, &value).unwrap(), drawing);
    }

    #[test]
    fn converters_replace_the_conversion_of_a_shape() {
        let cx = cx();
        cx.1.converter(Label::SHAPE, |_, peek| {
            let label: &Label = peek.get().map_err(reflect_error)?;
            Ok(Value::str(&label.text.to_uppercase()))
        });
        let label = Label { text: "hi".into() };
        assert_eq!(to_value(&cx, &label), Ok(Value::str("HI")));
    }

    #[test]
    fn an_i64_and_a_bool_are_the_same_moved_or_borrowed() {
        let cx = cx();
        for int in [i64::MIN, -1, 0, i64::MAX] {
            assert_eq!(into_value(&cx, int), to_value(&cx, &int));
            assert_eq!(into_value(&cx, int), Ok(Value::Int(IntValue::I64(int))));
        }
        for on in [true, false] {
            assert_eq!(into_value(&cx, on), to_value(&cx, &on));
        }
    }

    #[test]
    fn the_first_converter_for_a_shape_is_kept() {
        let cx = cx();
        cx.1.converter(Label::SHAPE, |_, _| Ok(Value::str("first")));
        cx.1.converter(Label::SHAPE, |_, _| Ok(Value::str("second")));
        let label = Label { text: "hi".into() };
        assert_eq!(to_value(&cx, &label), Ok(Value::str("first")));
        assert_eq!(into_value(&cx, label), Ok(Value::str("first")));
    }

    #[test]
    fn the_first_native_type_for_a_shape_is_kept() {
        let cx = cx();
        let first = cx.1.type_of_shape(Point::SHAPE).unwrap();
        cx.1.module("other").ty::<Point>();
        assert_eq!(cx.1.type_of_shape(Point::SHAPE), Some(first));
        let point = Point {
            x: 1.0,
            label: "a".into(),
        };
        let Ok(Value::Native(object)) = into_value(&cx, point) else {
            panic!("expected a native object");
        };
        assert_eq!(object.ty, first);
    }

    #[test]
    fn scalars_convert_without_a_registration() {
        let cx = cx();
        assert_eq!(into_value(&cx, 7i64), Ok(Value::Int(IntValue::I64(7))));
        assert_eq!(into_value(&cx, 7u8), Ok(Value::Int(IntValue::U8(7))));
        assert_eq!(into_value(&cx, 7usize), Ok(Value::Int(IntValue::Usize(7))));
        assert_eq!(
            into_value(&cx, 1.5f32),
            Ok(Value::Float(FloatValue::F32(1.5)))
        );
        assert_eq!(into_value(&cx, true), Ok(Value::Bool(true)));
        assert_eq!(into_value(&cx, 'x'), Ok(Value::str("x")));
        assert_eq!(into_value(&cx, String::from("s")), Ok(Value::str("s")));
        assert_eq!(to_value(&cx, &"s"), Ok(Value::str("s")));
    }

    #[test]
    fn scalars_convert_from_xur_values_as_build_does() {
        let cx = cx();
        let int = |i: i64| Value::Int(IntValue::I64(i));
        assert_eq!(from_value::<i64>(&cx, &int(-7)), Ok(-7));
        assert_eq!(from_value::<u8>(&cx, &int(200)), Ok(200u8));
        assert_eq!(from_value::<usize>(&cx, &Value::ptr(16)), Ok(16usize));
        assert_eq!(
            from_value::<u32>(&cx, &Value::Int(IntValue::U8(3))),
            Ok(3u32)
        );
        assert_eq!(
            from_value::<f64>(&cx, &Value::Float(FloatValue::F64(1.5))),
            Ok(1.5)
        );
        assert_eq!(
            from_value::<f32>(&cx, &Value::Float(FloatValue::F64(2.5))),
            Ok(2.5f32)
        );
        assert_eq!(from_value::<bool>(&cx, &Value::Bool(true)), Ok(true));
        assert_eq!(from_value::<char>(&cx, &Value::str("x")), Ok('x'));
        assert_eq!(
            from_value::<String>(&cx, &Value::str("s")),
            Ok("s".to_string())
        );
        assert_eq!(from_value::<()>(&cx, &Value::Unit), Ok(()));

        let error = |result: RunResult<_>| result.map_err(|e: RuntimeError| e.to_string());
        assert_eq!(
            error(from_value::<u8>(&cx, &int(300)).map(|_| ())),
            Err("300 does not fit in `u8`".to_string())
        );
        assert!(
            error(from_value::<i64>(&cx, &Value::Float(FloatValue::F64(1.0))).map(|_| ()))
                .unwrap_err()
                .contains("expected `i64`")
        );
        assert!(
            error(from_value::<f64>(&cx, &int(1)).map(|_| ()))
                .unwrap_err()
                .contains("expected `f64`")
        );
        assert!(
            error(from_value::<char>(&cx, &Value::str("xy")).map(|_| ()))
                .unwrap_err()
                .contains("expected `char`")
        );
        // A non-scalar still takes the general path.
        assert_eq!(
            from_value::<Vec<i64>>(&cx, &Value::list(vec![int(1), int(2)])),
            Ok(vec![1, 2])
        );
    }

    #[test]
    fn small_opaque_values_without_padding_are_their_bits() {
        #[derive(Facet)]
        #[facet(opaque)]
        #[expect(dead_code, reason = "read only as raw bytes")]
        struct Flags(u16);
        #[derive(Facet)]
        #[facet(opaque)]
        #[expect(dead_code, reason = "read only as raw bytes")]
        struct Wide(u64);
        let cx = cx();
        assert!(matches!(
            to_value(&cx, &Flags(0x0102)),
            Ok(Value::Int(IntValue::U16(0x0102)))
        ));
        assert!(matches!(
            to_value(&cx, &Wide(u64::MAX)),
            Ok(Value::Int(IntValue::U64(u64::MAX)))
        ));
    }

    #[test]
    fn opaque_values_with_padding_are_not_read_as_bits() {
        // Four bytes, one of them padding that was never written.
        #[derive(Facet)]
        #[facet(opaque)]
        #[expect(dead_code, reason = "read only as raw bytes")]
        struct Padded(u8, u16);
        // Three bytes: no integer has this size.
        #[derive(Facet)]
        #[facet(opaque)]
        #[expect(dead_code, reason = "read only as raw bytes")]
        struct Odd([u8; 3]);
        let cx = cx();
        assert_eq!(size_of::<Padded>(), 4);
        assert!(to_value(&cx, &Padded(1, 2)).is_err());
        assert!(to_value(&cx, &Odd([1, 2, 3])).is_err());
    }
}
