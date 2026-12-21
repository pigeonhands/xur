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
//! | opaque types up to 8 bytes, like bitflags | their bits, as an integer |

use std::sync::Arc;

use facet::{
    Def, Facet, Partial, Peek, ScalarType, Shape, ShapeLayout, StructKind, StructType, Type,
    UserType,
};
use xur_resolve::NativeTypeId;
use xur_span::{Span, Symbol};

use crate::registry::ShapeEntry;
use crate::value::{Adt, FloatValue, IntValue, NativeObject, Record, lock};
use crate::{LangItems, Registry, RunResult, RuntimeError, Value};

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
    /// The callable's declared parameter types, one per parameter (`None` where a
    /// type was left to be inferred); `None` if `callee` isn't callable or its
    /// types are unavailable. For callers that build arguments dynamically.
    fn param_types(&self, callee: &Value) -> Option<Vec<Option<xur_resolve::RtType>>> {
        let _ = callee;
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
pub fn into_value<T: Facet<'static> + Send + 'static>(
    cx: &dyn ConvertCx,
    value: T,
) -> RunResult<Value> {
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
        convert_scalar(Direct(&mut out), T::SHAPE, scalar, value)?;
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

/// Converts the value `peek` looks at, as [`to_value`] does.
pub fn peek_to_value(cx: &dyn ConvertCx, peek: Peek<'_, 'static>) -> RunResult<Value> {
    let entry = cx.registry().shape_entry(peek.shape());
    peek_entry_to_value(cx, peek, entry)
}

/// [`peek_to_value`] with what the registry holds for the value's shape
/// already looked up, so each conversion searches the registry once.
fn peek_entry_to_value(
    cx: &dyn ConvertCx,
    peek: Peek<'_, 'static>,
    entry: ShapeEntry,
) -> RunResult<Value> {
    let shape = peek.shape();
    let registry = cx.registry();
    if let Some(ty) = entry.native {
        if let Some(object) = registry.object_from_peek(ty, peek) {
            if is_enum_shape(shape) {
                let (variant, fields) = peek_enum_fields(cx, peek)?;
                return Ok(Value::native_enum(crate::value::NativeEnum {
                    object: object.into(),
                    variant,
                    fields,
                }));
            }
            return Ok(Value::native(object));
        }
        // Registered native, but the value can't be held as one: a borrowing
        // type has no record form (an error), while a merely non-`Clone` type
        // falls through to the record representation below (still tagged with
        // this type, so it stays nominally typed).
        if registry.is_borrowing(ty) {
            return Err(unsupported(shape));
        }
    }
    if let Some(convert) = entry.converter {
        return convert(cx, peek);
    }
    if let Some(scalar) = peek.scalar_type() {
        return scalar_to_value(peek, scalar);
    }
    if shape == <Vec<u8>>::SHAPE {
        let bytes: &Vec<u8> = peek.get().map_err(reflect_error)?;
        return Ok(Value::bytes(bytes.clone()));
    }
    if let Some(bytes) = peek.as_bytes() {
        return Ok(Value::bytes(bytes.to_vec()));
    }
    let lang = cx.lang();
    match shape.def {
        Def::Option(_) => {
            return Ok(match peek.into_option().map_err(reflect_error)?.value() {
                Some(inner) => Value::adt(lang.some, vec![peek_to_value(cx, inner)?]),
                None => Value::adt(lang.none, Vec::new()),
            });
        }
        Def::Result(_) => {
            let result = peek.into_result().map_err(reflect_error)?;
            return Ok(match (result.ok(), result.err()) {
                (Some(ok), _) => Value::adt(lang.ok, vec![peek_to_value(cx, ok)?]),
                (_, Some(err)) => Value::adt(lang.err, vec![peek_to_value(cx, err)?]),
                (None, None) => unreachable!("a result is either ok or err"),
            });
        }
        Def::List(_) | Def::Array(_) | Def::Slice(_) => {
            let items = peek.into_list_like().map_err(reflect_error)?;
            if let Some(bytes) = items.as_bytes() {
                return Ok(Value::bytes(bytes.to_vec()));
            }
            let items = items
                .iter()
                .map(|item| peek_to_value(cx, item))
                .collect::<RunResult<_>>()?;
            return Ok(Value::list(items));
        }
        _ => {}
    }
    let ty = entry.native;
    let record = |variant: Option<&str>, fields: &[facet::Field], values: Vec<Value>| {
        let fields = fields
            .iter()
            .map(|field| Symbol::intern(field.name))
            .zip(values)
            .collect();
        Value::record(Record {
            ty,
            variant: variant.map(Symbol::intern),
            fields,
        })
    };
    match shape.ty {
        Type::User(UserType::Struct(StructType { kind, fields, .. })) => {
            let peek = peek.into_struct().map_err(reflect_error)?;
            let values = (0..fields.len())
                .map(|i| peek_to_value(cx, peek.field(i).map_err(reflect_error)?))
                .collect::<RunResult<Vec<_>>>()?;
            Ok(match kind {
                StructKind::Tuple => Value::tuple(values),
                StructKind::Unit | StructKind::Struct | StructKind::TupleStruct => {
                    record(None, fields, values)
                }
            })
        }
        Type::User(UserType::Enum(_)) => {
            let peek = peek.into_enum().map_err(reflect_error)?;
            let variant = peek.active_variant().map_err(reflect_error)?;
            let fields = variant.data.fields;
            let values = (0..fields.len())
                .map(|i| match peek.field(i).map_err(reflect_error)? {
                    Some(field) => peek_to_value(cx, field),
                    None => Err(unsupported(shape)),
                })
                .collect::<RunResult<Vec<_>>>()?;
            Ok(record(Some(variant.name), fields, values))
        }
        Type::User(UserType::Opaque) => opaque_bits(peek).ok_or_else(|| unsupported(shape)),
        _ => Err(unsupported(shape)),
    }
}

fn is_enum_shape(shape: &'static Shape) -> bool {
    matches!(shape.ty, Type::User(UserType::Enum(_)))
}

fn peek_enum_fields(
    cx: &dyn ConvertCx,
    peek: Peek<'_, 'static>,
) -> RunResult<(Symbol, Vec<(Symbol, Value)>)> {
    let peek = peek.into_enum().map_err(reflect_error)?;
    let variant = peek.active_variant().map_err(reflect_error)?;
    let fields: Vec<(Symbol, Value)> = (0..variant.data.fields.len())
        .map(|i| {
            let field_name = Symbol::intern(variant.data.fields[i].name);
            match peek.field(i).map_err(reflect_error)? {
                Some(field) => Ok((field_name, peek_to_value(cx, field)?)),
                None => Err(unsupported(peek.shape())),
            }
        })
        .collect::<RunResult<_>>()?;
    Ok((Symbol::intern(variant.name), fields))
}

/// The bits of a small opaque value, such as a set of bitflags, which is
/// all of it that can be shown.
fn opaque_bits(peek: Peek<'_, 'static>) -> Option<Value> {
    let ShapeLayout::Sized(layout) = peek.shape().layout else {
        return None;
    };
    let size = layout.size();
    if !matches!(size, 1 | 2 | 4 | 8) {
        return None;
    }
    let mut bits = [0u8; 8];
    // SAFETY: the value is `layout.size()` initialised bytes; a type this
    // small with no visible fields is a plain integer, like bitflags.
    let raw = unsafe { std::slice::from_raw_parts(peek.data().as_byte_ptr(), size) };
    bits[..raw.len()].copy_from_slice(raw);
    let int = match size {
        1 => IntValue::U8(bits[0]),
        2 => IntValue::U16(u16::from_ne_bytes([bits[0], bits[1]])),
        4 => IntValue::U32(u32::from_ne_bytes([bits[0], bits[1], bits[2], bits[3]])),
        8 => IntValue::U64(u64::from_ne_bytes(bits)),
        _ => return None,
    };
    Some(Value::Int(int))
}

fn scalar_to_value(peek: Peek<'_, 'static>, scalar: ScalarType) -> RunResult<Value> {
    fn get<T: Facet<'static> + Copy>(peek: Peek<'_, 'static>) -> RunResult<T> {
        peek.get::<T>().copied().map_err(reflect_error)
    }
    Ok(match scalar {
        ScalarType::Unit => Value::Unit,
        ScalarType::Bool => Value::Bool(get(peek)?),
        ScalarType::Char => Value::str(get::<char>(peek)?.encode_utf8(&mut [0; 4])),
        ScalarType::Str | ScalarType::String | ScalarType::CowStr => {
            Value::str(peek.as_str().ok_or_else(|| unsupported(peek.shape()))?)
        }
        ScalarType::F32 => Value::Float(FloatValue::F32(get(peek)?)),
        ScalarType::F64 => Value::Float(FloatValue::F64(get(peek)?)),
        ScalarType::U8 => Value::Int(IntValue::U8(get(peek)?)),
        ScalarType::U16 => Value::Int(IntValue::U16(get(peek)?)),
        ScalarType::U32 => Value::Int(IntValue::U32(get(peek)?)),
        ScalarType::U64 => Value::Int(IntValue::U64(get(peek)?)),
        ScalarType::U128 => {
            let v = get::<u128>(peek)?;
            let v = u64::try_from(v)
                .map_err(|_| RuntimeError::new(format!("{v} does not fit in a Xur integer")))?;
            Value::Int(IntValue::U64(v))
        }
        ScalarType::USize => Value::Int(IntValue::Usize(get::<usize>(peek)?)),
        ScalarType::I8 => Value::Int(IntValue::I8(get(peek)?)),
        ScalarType::I16 => Value::Int(IntValue::I16(get(peek)?)),
        ScalarType::I32 => Value::Int(IntValue::I32(get(peek)?)),
        ScalarType::I64 => Value::Int(IntValue::I64(get(peek)?)),
        ScalarType::I128 => {
            let v = get::<i128>(peek)?;
            let v = i64::try_from(v)
                .map_err(|_| RuntimeError::new(format!("{v} does not fit in a Xur integer")))?;
            Value::Int(IntValue::I64(v))
        }
        ScalarType::ISize => Value::Int(IntValue::Isize(get::<isize>(peek)?)),
        _ => return Err(unsupported(peek.shape())),
    })
}

/// A value of some Rust type under construction.
pub(crate) type Builder = Partial<'static, false>;

/// Fills in the value under construction in `partial` from `value`.
pub(crate) fn build(cx: &dyn ConvertCx, partial: Builder, value: &Value) -> RunResult<Builder> {
    let shape = partial.shape();
    let registry = cx.registry();
    if let Some(ty) = registry.type_of_shape(shape) {
        match value {
            Value::Native(object) if object.ty == ty => {
                return registry.set_object(partial, object);
            }
            Value::NativeEnum(ne) if ne.object.ty == ty => {
                return registry.set_object(partial, &ne.object);
            }
            // A record fallback of this very type (a non-`Clone` shape kept as a
            // record): build it structurally from its fields, below.
            Value::Record(record) if record.ty == Some(ty) => {}
            _ => return Err(mismatch(shape, value)),
        }
    }
    if let Some(scalar) = ScalarType::try_from_shape(shape) {
        return set_scalar(partial, scalar, value);
    }
    // A `Vec<u8>` takes bytes, or a list of byte values.
    if shape == <Vec<u8>>::SHAPE {
        let bytes = match value {
            Value::Bytes(bytes) => lock(bytes).clone(),
            Value::List(items) => lock(items)
                .iter()
                .map(|item| match item {
                    Value::Int(i) => u8::try_from(i.to_i128())
                        .map_err(|_| RuntimeError::new(format!("{i} does not fit in `u8`"))),
                    other => Err(mismatch(u8::SHAPE, other)),
                })
                .collect::<RunResult<_>>()?,
            _ => return Err(mismatch(shape, value)),
        };
        return partial.set(bytes).map_err(reflect_error);
    }
    let lang = cx.lang();
    match (&shape.def, value) {
        (Def::Option(_), Value::Adt(adt)) if adt.ctor == lang.some => {
            return build_inner(cx, partial.begin_some(), adt);
        }
        (Def::Option(_), Value::Adt(adt)) if adt.ctor == lang.none => {
            return partial.set_default().map_err(reflect_error);
        }
        (Def::Result(_), Value::Adt(adt)) if adt.ctor == lang.ok => {
            return build_inner(cx, partial.begin_ok(), adt);
        }
        (Def::Result(_), Value::Adt(adt)) if adt.ctor == lang.err => {
            return build_inner(cx, partial.begin_err(), adt);
        }
        (Def::Option(_) | Def::Result(_), _) => return Err(mismatch(shape, value)),
        (Def::List(_), Value::List(items)) => {
            let mut partial = partial.init_list().map_err(reflect_error)?;
            for item in lock(items).iter() {
                let element = partial.begin_list_item().map_err(reflect_error)?;
                partial = build(cx, element, item)?.end().map_err(reflect_error)?;
            }
            return Ok(partial);
        }
        (Def::List(_), _) => return Err(mismatch(shape, value)),
        _ => {}
    }
    match (shape.ty, value) {
        (Type::User(UserType::Struct(st)), Value::Tuple(items)) if st.kind == StructKind::Tuple => {
            if items.len() != st.fields.len() {
                return Err(mismatch(shape, value));
            }
            build_fields(cx, partial, items.iter())
        }
        (Type::User(UserType::Enum(_)), Value::Record(record)) => {
            let Some(variant) = record.variant else {
                return Err(mismatch(shape, value));
            };
            // A value of another registered enum doesn't convert just because
            // it has a variant of the same name (`ArrayListMethod::New` isn't a
            // `StringBuilderMethod::New`).
            if let (Some(have), Some(want)) = (record.ty, registry.type_of_shape(shape))
                && have != want
            {
                return Err(mismatch(shape, value));
            }
            let mut partial = partial
                .select_variant_named(variant.as_str())
                .map_err(reflect_error)?;
            let fields = partial
                .selected_variant()
                .map(|variant| variant.data.fields)
                .unwrap_or_default();
            for (i, field) in fields.iter().enumerate() {
                let value = record.field(Symbol::intern(field.name)).ok_or_else(|| {
                    RuntimeError::new(format!("missing field `{}` for `{shape}`", field.name))
                })?;
                let inner = partial.begin_nth_field(i).map_err(reflect_error)?;
                partial = build(cx, inner, value)?.end().map_err(reflect_error)?;
            }
            Ok(partial)
        }
        (Type::User(UserType::Struct(st)), Value::Record(record))
            if st.kind != StructKind::Tuple =>
        {
            let values = st
                .fields
                .iter()
                .map(|field| {
                    record.field(Symbol::intern(field.name)).ok_or_else(|| {
                        RuntimeError::new(format!("missing field `{}` for `{shape}`", field.name))
                    })
                })
                .collect::<RunResult<Vec<_>>>()?;
            build_fields(cx, partial, values.into_iter())
        }
        _ => Err(mismatch(shape, value)),
    }
}

/// Builds the single field of a `Some`, `Ok` or `Err`, entered with `begin`.
fn build_inner(
    cx: &dyn ConvertCx,
    begin: Result<Builder, facet::ReflectError>,
    adt: &Adt,
) -> RunResult<Builder> {
    let inner = begin.map_err(reflect_error)?;
    build(cx, inner, &adt.fields[0])?
        .end()
        .map_err(reflect_error)
}

fn build_fields<'v>(
    cx: &dyn ConvertCx,
    mut partial: Builder,
    values: impl Iterator<Item = &'v Value>,
) -> RunResult<Builder> {
    for (i, value) in values.enumerate() {
        let field = partial.begin_nth_field(i).map_err(reflect_error)?;
        partial = build(cx, field, value)?.end().map_err(reflect_error)?;
    }
    Ok(partial)
}

fn set_scalar(partial: Builder, scalar: ScalarType, value: &Value) -> RunResult<Builder> {
    let shape = partial.shape();
    convert_scalar(partial, shape, scalar, value)
}

/// Where [`convert_scalar`] puts the Rust value it converts a Xur value to.
trait ScalarSink {
    type Out;
    fn put<V: Facet<'static>>(self, value: V) -> RunResult<Self::Out>;
}

impl ScalarSink for Builder {
    type Out = Builder;
    fn put<V: Facet<'static>>(self, value: V) -> RunResult<Builder> {
        self.set(value).map_err(reflect_error)
    }
}

/// A sink that stores the converted value straight into a `T`. It is left
/// `None` when the value converted is not a `T`, which happens only if
/// `ScalarType` reports a shape as a scalar it is not; the caller then takes
/// the general path.
struct Direct<'a, T>(&'a mut Option<T>);

impl<T: 'static> ScalarSink for Direct<'_, T> {
    type Out = ();
    fn put<V: Facet<'static>>(self, value: V) -> RunResult<()> {
        let mut value = Some(value);
        if let Some(slot) = (&mut value as &mut dyn std::any::Any).downcast_mut::<Option<T>>() {
            *self.0 = slot.take();
        }
        Ok(())
    }
}

/// Converts `value` to the Rust scalar `scalar` (of shape `shape`) and puts it
/// in `sink`: the one table both [`build`] and [`from_value`] convert scalars by.
fn convert_scalar<S: ScalarSink>(
    sink: S,
    shape: &Shape,
    scalar: ScalarType,
    value: &Value,
) -> RunResult<S::Out> {
    macro_rules! int {
        ($ty:ty) => {{
            let wide = match *value {
                Value::Int(i) => i.to_i128(),
                Value::Ptr(p) => p as i128,
                _ => return Err(mismatch(shape, value)),
            };
            let int = <$ty>::try_from(wide).map_err(|_| {
                RuntimeError::new(format!("{wide} does not fit in `{}`", stringify!($ty)))
            })?;
            sink.put(int)
        }};
    }
    match (scalar, value) {
        (ScalarType::Unit, Value::Unit) => sink.put(()),
        (ScalarType::Bool, &Value::Bool(b)) => sink.put(b),
        (ScalarType::String, Value::Str(s)) => sink.put(s.to_string()),
        (ScalarType::Char, Value::Str(s)) if s.chars().count() == 1 => {
            sink.put(s.chars().next().expect("one char"))
        }
        (ScalarType::F64, Value::Float(f)) => sink.put(f.as_f64()),
        (ScalarType::F32, Value::Float(f)) => sink.put(f.as_f32()),
        (ScalarType::U8, _) => int!(u8),
        (ScalarType::U16, _) => int!(u16),
        (ScalarType::U32, _) => int!(u32),
        (ScalarType::U64, _) => int!(u64),
        (ScalarType::U128, _) => int!(u128),
        (ScalarType::USize, _) => int!(usize),
        (ScalarType::I8, _) => int!(i8),
        (ScalarType::I16, _) => int!(i16),
        (ScalarType::I32, _) => int!(i32),
        (ScalarType::I64, _) => int!(i64),
        (ScalarType::I128, _) => int!(i128),
        (ScalarType::ISize, _) => int!(isize),
        _ => Err(mismatch(shape, value)),
    }
}

fn mismatch(shape: &Shape, value: &Value) -> RuntimeError {
    RuntimeError::new(format!("expected `{shape}`, found {}", value.kind()))
}

fn unsupported(shape: &Shape) -> RuntimeError {
    RuntimeError::new(format!("`{shape}` cannot be converted to a Xur value"))
}

pub fn reflect_error(error: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::new(format!("conversion failed: {error}"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use xur_resolve::Program;
    use xur_span::MemoryFileLoader;

    use super::*;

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
    struct Cx(LangItems, Registry);

    impl ConvertCx for Cx {
        fn lang(&self) -> &LangItems {
            &self.0
        }

        fn registry(&self) -> &Registry {
            &self.1
        }
    }

    fn cx() -> Cx {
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
        Cx(program.lang_items(), registry)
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
        assert_eq!(from_value::<usize>(&cx, &Value::Ptr(16)), Ok(16usize));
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
}
