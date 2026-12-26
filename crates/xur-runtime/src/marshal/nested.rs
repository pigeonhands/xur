//! [`Nested<T>`]: an argument of an aggregate enum `T` that also takes the
//! payload of any of its single-field variants, wrapped into that variant.
//!
//! A catalog type is often a two-level enum: `WellKnownMethod::Console(
//! ConsoleMethod::WriteLine)`. A script would rather pass the bare
//! `ConsoleMethod::WriteLine`. Which variant carries a given payload type is
//! already in `T`'s facet shape, so `Nested<T>` finds it by shape at the call
//! instead of a hand-written list of the payload types, and a variant added to
//! `T` is accepted with no change here.

use std::sync::{Mutex, PoisonError};

use facet::{Facet, Partial, Shape, Type, UserType};

use super::{FromValue, TypeDesc};
use crate::convert::{self, Builder, ConvertCx, reflect_error};
use crate::{RunResult, RuntimeError, Value};

/// How many enum levels the payload may sit below `T` (`WellKnown` reaches
/// `SystemType` in one; a deeper catalog would still be found).
const MAX_DEPTH: usize = 3;

/// A `T`, or the payload of one of its single-field variants (at any depth up
/// to a few levels), wrapped into the variant that carries it.
///
/// A payload type carried by more than one variant at the shallowest depth it
/// appears is ambiguous and is not lifted.
#[derive(Debug)]
pub struct Nested<T>(pub T);

impl<T: Facet<'static> + Send + 'static> FromValue for Nested<T> {
    const SHAPE: Option<&'static Shape> = Some(T::SHAPE);

    fn type_desc() -> TypeDesc {
        let mut options = vec![TypeDesc::Shape(T::SHAPE)];
        collect_payloads(T::SHAPE, 0, &mut options);
        TypeDesc::Alias(alias_name(T::SHAPE), options)
    }

    fn from_value(cx: &dyn ConvertCx, value: &Value) -> RunResult<Self> {
        let direct = match convert::from_value::<T>(cx, value) {
            Ok(v) => return Ok(Nested(v)),
            Err(e) => e,
        };
        let Some(have) = value_shape(cx, value) else {
            return Err(direct);
        };
        let Some(path) = lift_path(T::SHAPE, have) else {
            return Err(RuntimeError::new(format!(
                "expected `{}` or one of its variants' payloads, found `{have}`",
                T::SHAPE
            )));
        };
        let partial = Partial::alloc_owned::<T>().map_err(reflect_error)?;
        let partial = build_lifted(cx, partial, &path, value)?;
        let heap = partial.build().map_err(reflect_error)?;
        heap.materialize::<T>().map(Nested).map_err(reflect_error)
    }
}

/// The name docs show the union by: `Any<T>`, so it can't be mistaken for `T`
/// itself. Made once per shape and kept (the alias needs a `'static` name).
fn alias_name(shape: &'static Shape) -> &'static str {
    static NAMES: Mutex<Vec<(&'static Shape, &'static str)>> = Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, name)) = names.iter().find(|(s, _)| *s == shape) {
        return name;
    }
    let name: &'static str = format!("Any{}", shape.type_identifier).leak();
    names.push((shape, name));
    name
}

/// The shape of the registered type `value` belongs to, if it has one.
fn value_shape(cx: &dyn ConvertCx, value: &Value) -> Option<&'static Shape> {
    let ty = match value {
        Value::Native(object) => object.ty,
        Value::NativeEnum(ne) => ne.object.ty,
        Value::Record(record) => record.ty?,
        Value::Unit
        | Value::Bool(_)
        | Value::Int(_)
        | Value::Float(_)
        | Value::Str(_)
        | Value::Tuple(_)
        | Value::List(_)
        | Value::Map(_)
        | Value::Bytes(_)
        | Value::Ptr(_)
        | Value::ForeignPtr(_)
        | Value::Adt(_)
        | Value::Fn(_)
        | Value::Ctor(_)
        | Value::NativeFn(_)
        | Value::Closure(_)
        | Value::Iterator(_)
        | Value::Module(_)
        | Value::Range(_)
        | Value::Type(_) => return None,
    };
    Some(cx.registry().type_shape(ty))
}

/// The single field's shape of each single-field variant of `shape`, by
/// variant name; empty for a non-enum.
fn newtype_variants(shape: &'static Shape) -> impl Iterator<Item = (&'static str, &'static Shape)> {
    let variants = match shape.ty {
        Type::User(UserType::Enum(e)) => e.variants,
        _ => &[],
    };
    variants
        .iter()
        .filter(|v| v.data.fields.len() == 1)
        .map(|v| (v.name, v.data.fields[0].shape()))
}

/// The variant names leading from `target` down to a variant whose payload is
/// `have`: the shallowest such path, and only if it is the only one at that
/// depth.
fn lift_path(target: &'static Shape, have: &'static Shape) -> Option<Vec<&'static str>> {
    let mut frontier: Vec<(Vec<&'static str>, &'static Shape)> = vec![(Vec::new(), target)];
    for _ in 0..MAX_DEPTH {
        let mut found = None;
        let mut next = Vec::new();
        for (path, shape) in &frontier {
            for (name, payload) in newtype_variants(shape) {
                let mut here = path.clone();
                here.push(name);
                if payload == have {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(here);
                } else {
                    next.push((here, payload));
                }
            }
        }
        if found.is_some() {
            return found;
        }
        frontier = next;
    }
    None
}

/// Selects each variant on `path` in turn, entering its field, then builds the
/// innermost field from `value`.
fn build_lifted(
    cx: &dyn ConvertCx,
    partial: Builder,
    path: &[&'static str],
    value: &Value,
) -> RunResult<Builder> {
    let Some((variant, rest)) = path.split_first() else {
        return convert::build(cx, partial, value);
    };
    let partial = partial
        .select_variant_named(variant)
        .map_err(reflect_error)?
        .begin_nth_field(0)
        .map_err(reflect_error)?;
    build_lifted(cx, partial, rest, value)?
        .end()
        .map_err(reflect_error)
}

/// Every enum payload reachable through single-field variants, for the
/// argument's description (an enum payload is listed and, below the depth
/// limit, looked into).
fn collect_payloads(shape: &'static Shape, depth: usize, out: &mut Vec<TypeDesc>) {
    if depth == MAX_DEPTH {
        return;
    }
    for (_, payload) in newtype_variants(shape) {
        if !matches!(payload.ty, Type::User(UserType::Enum(_))) {
            continue;
        }
        if !out
            .iter()
            .any(|d| matches!(d, TypeDesc::Shape(s) if *s == payload))
        {
            out.push(TypeDesc::Shape(payload));
        }
        collect_payloads(payload, depth + 1, out);
    }
}

#[cfg(test)]
mod tests {
    use facet::Facet;

    use super::*;
    use crate::Registry;
    use crate::convert::into_value;
    use crate::testing::TestCx;

    const PRELUDE: &str = "\
#[try(unwrap = \"Ok\")]
pub enum Result<T, E = str> { Ok(T) Err(E) }
pub use Result::Ok;
pub use Result::Err;
#[try(unwrap = \"Some\")]
pub enum Option<T> { Some(T) None }
pub use Option::Some;
pub use Option::None;
";

    #[derive(Facet, Debug, Clone, Copy, PartialEq)]
    #[repr(u8)]
    enum Console {
        WriteLine,
        Beep,
    }

    #[derive(Facet, Debug, Clone, Copy, PartialEq)]
    #[repr(u8)]
    enum Math {
        Abs,
    }

    #[derive(Facet, Debug, Clone, Copy, PartialEq)]
    #[repr(u8)]
    enum Group {
        Console(Console),
        Math(Math),
    }

    /// Two levels down: `Catalog::Methods(Group::Math(Math::Abs))`.
    #[derive(Facet, Debug, Clone, Copy, PartialEq)]
    #[repr(u8)]
    enum Catalog {
        Methods(Group),
        Other,
    }

    #[derive(Facet, Debug, Clone, Copy, PartialEq)]
    #[repr(u8)]
    enum Stranger {
        Abs,
    }

    fn registry() -> Registry {
        let registry = Registry::new();
        let mut m = registry.module("t");
        m.ty::<Console>();
        m.ty::<Math>();
        m.ty::<Group>();
        m.ty::<Catalog>();
        m.ty::<Stranger>();
        registry
    }

    fn lift<T: Facet<'static> + Send + 'static>(
        cx: &TestCx<'_>,
        value: impl Facet<'static> + Send + 'static,
    ) -> RunResult<T> {
        let value = into_value(cx, value).unwrap();
        Nested::<T>::from_value(cx, &value).map(|n| n.0)
    }

    #[test]
    fn takes_the_aggregate_itself() {
        let registry = registry();
        let cx = TestCx::new(&registry, PRELUDE);
        let full = Group::Math(Math::Abs);
        assert_eq!(lift::<Group>(&cx, full), Ok(full));
    }

    #[test]
    fn wraps_a_payload_into_its_variant() {
        let registry = registry();
        let cx = TestCx::new(&registry, PRELUDE);
        assert_eq!(
            lift::<Group>(&cx, Console::Beep),
            Ok(Group::Console(Console::Beep))
        );
    }

    #[test]
    fn wraps_through_several_levels() {
        let registry = registry();
        let cx = TestCx::new(&registry, PRELUDE);
        assert_eq!(
            lift::<Catalog>(&cx, Math::Abs),
            Ok(Catalog::Methods(Group::Math(Math::Abs)))
        );
        assert_eq!(
            lift::<Catalog>(&cx, Group::Console(Console::WriteLine)),
            Ok(Catalog::Methods(Group::Console(Console::WriteLine)))
        );
    }

    #[test]
    fn rejects_a_type_no_variant_carries() {
        let registry = registry();
        let cx = TestCx::new(&registry, PRELUDE);
        assert!(lift::<Group>(&cx, Stranger::Abs).is_err());
    }

    #[test]
    fn describes_every_payload() {
        let TypeDesc::Alias(name, options) = <Nested<Catalog> as FromValue>::type_desc() else {
            panic!("expected an alias");
        };
        assert_eq!(name, "AnyCatalog");
        let shapes: Vec<_> = options
            .iter()
            .map(|d| match d {
                TypeDesc::Shape(s) => s.type_identifier,
                _ => "?",
            })
            .collect();
        assert_eq!(shapes, ["Catalog", "Group", "Console", "Math"]);
    }
}
