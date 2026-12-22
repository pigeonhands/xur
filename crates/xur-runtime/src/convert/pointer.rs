//! Values behind an owning or borrowing pointer: `Box<T>`, `Rc<T>`, `Arc<T>`,
//! `&T`, and their `str` and slice forms.
//!
//! A pointer converts as the value it points at, so a boxed field reads the
//! same as an unboxed one. Building goes the other way: the pointee is built
//! from the Xur value and a new pointer allocated for it, which for an `Rc`
//! or `Arc` is a fresh allocation shared with nothing.
//!
//! A pointer that does not let its pointee be borrowed is not followed: a
//! weak pointer and a `NonNull` keep converting as the address they hold,
//! and a raw pointer or a lock is not converted at all.

use facet::{Def, Facet, KnownPointer, Peek, PointerDef, SequenceType, Type};

use super::from_value::{Builder, build};
use super::to_value::peek_to_value;
use super::{ConvertCx, mismatch, reflect_error};
use crate::value::{IntValue, lock};
use crate::{RunResult, Value};

/// The value `peek`, a pointer of definition `pointer`, points at; `None`
/// when the pointer does not lend its pointee.
pub(super) fn pointee_to_value(
    cx: &dyn ConvertCx,
    peek: Peek<'_, 'static>,
    pointer: &PointerDef,
) -> Option<RunResult<Value>> {
    if !lends_its_pointee(pointer) {
        return None;
    }
    let pointee = peek.into_pointer().ok()?.borrow_inner()?;
    Some(peek_to_value(cx, pointee))
}

/// Whether a pointer of definition `pointer` always points at a live value
/// that may be read for as long as the pointer is borrowed.
fn lends_its_pointee(pointer: &PointerDef) -> bool {
    match pointer.known {
        Some(
            KnownPointer::Box
            | KnownPointer::Rc
            | KnownPointer::Arc
            | KnownPointer::Cow
            | KnownPointer::SharedReference
            | KnownPointer::ExclusiveReference,
        ) => pointer.vtable.borrow_fn.is_some() && pointer.pointee().is_some(),
        // A weak pointer may have lost its value, a `NonNull` may dangle,
        // and a cell or lock hands its value out only through a guard.
        Some(
            KnownPointer::RcWeak
            | KnownPointer::ArcWeak
            | KnownPointer::NonNull
            | KnownPointer::Pin
            | KnownPointer::Cell
            | KnownPointer::RefCell
            | KnownPointer::OnceCell
            | KnownPointer::Mutex
            | KnownPointer::RwLock
            | KnownPointer::OnceLock
            | KnownPointer::LazyLock,
        )
        | None => false,
        // A kind of pointer added to facet since: not known to be safe.
        Some(_) => false,
    }
}

/// Builds the pointer under construction in `partial` around a pointee built
/// from `value`; `None` when a pointer of definition `pointer` cannot be made
/// from its pointee, with `partial` handed back.
pub(super) fn build_pointer(
    cx: &dyn ConvertCx,
    partial: Builder,
    pointer: &PointerDef,
    value: &Value,
) -> Result<RunResult<Builder>, Builder> {
    let Some(pointee) = pointer.pointee() else {
        return Err(partial);
    };
    if !pointer.constructible_from_pointee() || !lends_its_pointee(pointer) {
        return Err(partial);
    }
    let shape = partial.shape();
    Ok((|| {
        if !matches!(pointee.ty, Type::Sequence(SequenceType::Slice(_))) {
            // A sized pointee, or a `str` (built as a `String`).
            let inner = partial.begin_smart_ptr().map_err(reflect_error)?;
            return build(cx, inner, value)?.end().map_err(reflect_error);
        }
        let items: Vec<Value> = match value {
            Value::List(items) => lock(items).to_vec(),
            Value::Bytes(bytes) if matches!(pointee.def, Def::Slice(slice) if slice.t() == u8::SHAPE) => {
                lock(bytes)
                    .iter()
                    .map(|&byte| Value::Int(IntValue::U8(byte)))
                    .collect()
            }
            _ => return Err(mismatch(shape, value)),
        };
        let mut partial = partial.begin_smart_ptr().map_err(reflect_error)?;
        for item in &items {
            let element = partial.begin_list_item().map_err(reflect_error)?;
            partial = build(cx, element, item)?.end().map_err(reflect_error)?;
        }
        partial.end().map_err(reflect_error)
    })())
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;

    use facet::Facet;
    use xur_span::Symbol;

    use super::super::tests::cx;
    use super::super::{from_value, to_value};
    use crate::Value;
    use crate::value::IntValue;

    #[derive(Facet, Debug, Clone, PartialEq)]
    struct Inner {
        n: u32,
    }

    #[derive(Facet, Debug, Clone, PartialEq)]
    #[repr(C)]
    enum Tree {
        Leaf(u32),
        Node(Box<Tree>, Box<Tree>),
    }

    #[derive(Facet, Debug, Clone, PartialEq)]
    struct Holder {
        boxed: Box<Inner>,
        maybe: Option<Box<Inner>>,
        items: Box<[u32]>,
        data: Box<[u8]>,
        name: Box<str>,
        counted: Rc<Inner>,
        shared: Arc<Inner>,
        shared_name: Arc<str>,
    }

    fn holder() -> Holder {
        Holder {
            boxed: Box::new(Inner { n: 1 }),
            maybe: Some(Box::new(Inner { n: 2 })),
            items: Box::from([3u32, 4]),
            data: Box::from([5u8, 6]),
            name: Box::from("seven"),
            counted: Rc::new(Inner { n: 8 }),
            shared: Arc::new(Inner { n: 9 }),
            shared_name: Arc::from("ten"),
        }
    }

    fn field<'a>(record: &'a Value, name: &str) -> &'a Value {
        let Value::Record(record) = record else {
            panic!("expected a record, found {record:?}");
        };
        record.field(Symbol::intern(name)).expect("the field")
    }

    #[test]
    fn a_pointer_field_reads_as_the_value_it_points_at() {
        let cx = cx();
        let value = to_value(&cx, &holder()).unwrap();
        let n = |value: &Value| field(value, "n").clone();
        assert_eq!(n(field(&value, "boxed")), Value::Int(IntValue::U32(1)));
        let Value::Adt(maybe) = field(&value, "maybe") else {
            panic!("expected `Some`");
        };
        assert_eq!(maybe.ctor, cx.0.some);
        assert_eq!(n(&maybe.fields[0]), Value::Int(IntValue::U32(2)));
        assert_eq!(
            field(&value, "items"),
            &Value::list(vec![
                Value::Int(IntValue::U32(3)),
                Value::Int(IntValue::U32(4))
            ])
        );
        assert_eq!(field(&value, "data"), &Value::bytes(vec![5, 6]));
        assert_eq!(field(&value, "name"), &Value::str("seven"));
        assert_eq!(n(field(&value, "counted")), Value::Int(IntValue::U32(8)));
        assert_eq!(n(field(&value, "shared")), Value::Int(IntValue::U32(9)));
        assert_eq!(field(&value, "shared_name"), &Value::str("ten"));
    }

    #[test]
    fn a_value_with_pointer_fields_is_built_from_the_values_they_point_at() {
        let cx = cx();
        let value = to_value(&cx, &holder()).unwrap();
        assert_eq!(from_value::<Holder>(&cx, &value).unwrap(), holder());
        let absent = Holder {
            maybe: None,
            ..holder()
        };
        let value = to_value(&cx, &absent).unwrap();
        assert_eq!(from_value::<Holder>(&cx, &value).unwrap(), absent);
    }

    #[test]
    fn a_boxed_slice_of_bytes_is_built_from_a_list_as_well() {
        let cx = cx();
        let list = Value::list(vec![Value::int(1), Value::int(2)]);
        assert_eq!(
            from_value::<Box<[u8]>>(&cx, &list).unwrap(),
            Box::from([1u8, 2])
        );
        let error = from_value::<Box<[u8]>>(&cx, &Value::int(1)).unwrap_err();
        assert_eq!(error.message(), "expected `Box<[u8]>`, found integer");
    }

    #[test]
    fn a_recursive_boxed_enum_round_trips() {
        let cx = cx();
        let tree = Tree::Node(
            Box::new(Tree::Leaf(1)),
            Box::new(Tree::Node(Box::new(Tree::Leaf(2)), Box::new(Tree::Leaf(3)))),
        );
        let value = to_value(&cx, &tree).unwrap();
        let Value::Record(node) = &value else {
            panic!("expected a record, found {value:?}");
        };
        assert_eq!(node.variant, Some(Symbol::intern("Node")));
        let Some(Value::Record(leaf)) = node.field(Symbol::intern("0")) else {
            panic!("expected the boxed variant's record");
        };
        assert_eq!(leaf.variant, Some(Symbol::intern("Leaf")));
        assert_eq!(from_value::<Tree>(&cx, &value).unwrap(), tree);
    }

    #[test]
    fn a_reference_reads_as_the_value_it_points_at() {
        let cx = cx();
        static INNER: Inner = Inner { n: 4 };
        let value = to_value(&cx, &&INNER).unwrap();
        assert_eq!(field(&value, "n"), &Value::Int(IntValue::U32(4)));
    }

    #[test]
    fn pointers_that_do_not_lend_their_pointee_are_not_followed() {
        let cx = cx();
        let strong = Rc::new(7u32);
        // A weak pointer and a `NonNull` are the address they hold.
        assert!(matches!(
            to_value(&cx, &Rc::downgrade(&strong)),
            Ok(Value::Int(IntValue::U64(_)))
        ));
        let target = 5u32;
        assert!(matches!(
            to_value(&cx, &std::ptr::NonNull::from(&target)),
            Ok(Value::Int(IntValue::U64(address))) if address == &raw const target as u64
        ));
        // A raw pointer and a lock are not converted.
        let error = to_value(&cx, &(&raw const target)).unwrap_err();
        assert!(error.message().contains("cannot be converted"), "{error}");
        let error = to_value(&cx, &std::sync::Mutex::new(1u32)).unwrap_err();
        assert!(error.message().contains("cannot be converted"), "{error}");
    }
}
