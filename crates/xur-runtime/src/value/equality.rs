//! `==` on values.

use std::sync::{Arc, Mutex};

use xur_span::Symbol;

use super::{ListData, NativeObject, Value, with_pair};

/// Structural equality, as `==` sees it. Values of different kinds are
/// never equal; in particular `1 == 1.0` is false.
///
/// Lists and maps are shared and mutable, so they can contain themselves and
/// be compared from several threads at once. Their items are never compared
/// while a lock is held: the scalars of two lists are compared under both
/// locks (taken in a fixed order), and whatever could lock something else is
/// copied out and compared afterwards. Two containers already being compared
/// further up count as equal, which ends a cycle.
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        values_equal(self, other, &mut Vec::new())
    }
}

/// Pairs of lists or maps (by address) whose comparison is under way.
type InProgress = Vec<(usize, usize)>;

fn values_equal(left: &Value, right: &Value, in_progress: &mut InProgress) -> bool {
    use Value::*;
    match (left, right) {
        (Unit, Unit) => true,
        (Bool(a), Bool(b)) => a == b,
        (Int(a), Int(b)) => a == b,
        (Float(a), Float(b)) => a == b,
        (Str(a), Str(b)) => a == b,
        (Tuple(a), Tuple(b)) => Arc::ptr_eq(a, b) || all_equal(a, b, in_progress),
        (List(a), List(b)) => {
            let pair = (Arc::as_ptr(a) as usize, Arc::as_ptr(b) as usize);
            if pair.0 == pair.1 || in_progress.contains(&pair) {
                return true;
            }
            let Some(nested) = compare_scalar_items(a, b) else {
                return false;
            };
            in_progress.push(pair);
            let equal = nested
                .iter()
                .all(|(left, right)| values_equal(left, right, in_progress));
            in_progress.pop();
            equal
        }
        (Map(a), Map(b)) => {
            let pair = (Arc::as_ptr(a) as usize, Arc::as_ptr(b) as usize);
            if pair.0 == pair.1 || in_progress.contains(&pair) {
                return true;
            }
            if a.len() != b.len() {
                return false;
            }
            // Copied out, so no part of either map is locked while values
            // (which may be these maps again) are compared.
            let entries: Vec<_> = a
                .iter()
                .map(|entry| (entry.key().clone(), entry.value().clone()))
                .collect();
            in_progress.push(pair);
            let equal = entries.iter().all(|(key, value)| {
                let other = b.get(key).map(|found| found.value().clone());
                other.is_some_and(|other| values_equal(value, &other, in_progress))
            });
            in_progress.pop();
            equal
        }
        (Bytes(a), Bytes(b)) => with_pair(a, b, |a, b| a == b),
        (Ptr(a), Ptr(b)) => a == b,
        (ForeignPtr(a), ForeignPtr(b)) => a == b,
        // Null is nowhere, in any memory.
        (ForeignPtr(a), Ptr(b)) | (Ptr(b), ForeignPtr(a)) => {
            a.pointer.address == 0 && b.address == 0
        }
        (Adt(a), Adt(b)) => {
            Arc::ptr_eq(a, b) || (a.ctor == b.ctor && all_equal(&a.fields, &b.fields, in_progress))
        }
        // Two native objects of one type are equal when their Rust values
        // are, by the type's `PartialEq`; a type without one, and an object
        // a running method holds, equals only itself.
        (Native(a), Native(b)) => {
            Arc::ptr_eq(a, b)
                || (a.ty == b.ty
                    && NativeObject::try_with_peek_pair(a, b, |a, b| a == b).unwrap_or(false))
        }
        (NativeEnum(a), NativeEnum(b)) => {
            Arc::ptr_eq(a, b)
                || (a.object.ty == b.object.ty
                    && a.variant == b.variant
                    && fields_equal(&a.fields, &b.fields, in_progress))
        }
        (Record(a), Record(b)) => {
            Arc::ptr_eq(a, b)
                || (a.ty == b.ty
                    && a.variant == b.variant
                    && fields_equal(&a.fields, &b.fields, in_progress))
        }
        (Fn(a), Fn(b)) | (Ctor(a), Ctor(b)) => a == b,
        (Module(a), Module(b)) => a == b,
        (NativeFn(a), NativeFn(b)) => a == b,
        (Range(a), Range(b)) => a == b,
        (Type(a), Type(b)) => a == b,
        (Closure(a), Closure(b)) => Arc::ptr_eq(a, b),
        (Iterator(a), Iterator(b)) => Arc::ptr_eq(a, b),
        // Values of different kinds.
        (
            Unit | Bool(_) | Int(_) | Float(_) | Str(_) | Tuple(_) | List(_) | Map(_) | Bytes(_)
            | Ptr(_) | ForeignPtr(_) | Adt(_) | Native(_) | NativeEnum(_) | Record(_) | Fn(_)
            | Ctor(_) | NativeFn(_) | Closure(_) | Iterator(_) | Module(_) | Range(_) | Type(_),
            _,
        ) => false,
    }
}

fn all_equal(left: &[Value], right: &[Value], in_progress: &mut InProgress) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| values_equal(left, right, in_progress))
}

fn fields_equal(
    left: &[(Symbol, Value)],
    right: &[(Symbol, Value)],
    in_progress: &mut InProgress,
) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|((name, left), (other, right))| {
                name == other && values_equal(left, right, in_progress)
            })
}

/// Compares the items of two lists that can be compared without locking
/// anything, under the lists' locks. `None` if the lists differ already;
/// otherwise the pairs of items still to compare, once the locks are released.
fn compare_scalar_items(
    left: &Arc<Mutex<ListData>>,
    right: &Arc<Mutex<ListData>>,
) -> Option<Vec<(Value, Value)>> {
    with_pair(left, right, |left, right| {
        if left.len() != right.len() {
            return None;
        }
        let mut nested = Vec::new();
        for (left, right) in left.iter().zip(right.iter()) {
            if std::mem::discriminant(left) != std::mem::discriminant(right) {
                return None;
            }
            if holds_values(left) {
                nested.push((left.clone(), right.clone()));
            } else if !values_equal(left, right, &mut Vec::new()) {
                return None;
            }
        }
        Some(nested)
    })
}

/// Whether comparing `value` reaches other values or takes a lock.
fn holds_values(value: &Value) -> bool {
    match value {
        Value::Tuple(_)
        | Value::List(_)
        | Value::Map(_)
        | Value::Bytes(_)
        | Value::Native(_)
        | Value::NativeEnum(_)
        | Value::Record(_) => true,
        Value::Adt(adt) => !adt.fields.is_empty(),
        Value::Unit
        | Value::Bool(_)
        | Value::Int(_)
        | Value::Float(_)
        | Value::Str(_)
        | Value::Ptr(_)
        | Value::ForeignPtr(_)
        | Value::Fn(_)
        | Value::Ctor(_)
        | Value::NativeFn(_)
        | Value::Closure(_)
        | Value::Iterator(_)
        | Value::Module(_)
        | Value::Range(_)
        | Value::Type(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::super::{MapKey, lock};
    use super::*;

    /// Runs `work` on another thread, failing the test if it hasn't finished
    /// in a few seconds (a hang or a deadlock).
    fn finishes<R: Send + 'static>(work: impl FnOnce() -> R + Send + 'static) -> R {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("the work finished")
    }

    /// A list whose only item is itself.
    fn self_containing_list() -> Value {
        let list = Value::list(Vec::new());
        let Value::List(items) = &list else {
            unreachable!()
        };
        lock(items).push(list.clone());
        list
    }

    #[test]
    fn lists_that_contain_themselves_compare() {
        assert!(finishes(|| self_containing_list() == self_containing_list()));
        assert!(finishes(|| {
            let different = Value::list(vec![Value::int(1)]);
            self_containing_list() != different
        }));
    }

    #[test]
    fn a_cycle_through_a_map_and_a_struct_compares() {
        fn cyclic() -> Value {
            let map = Value::map(Vec::new()).unwrap();
            let Value::Map(entries) = &map else {
                unreachable!()
            };
            let inner = Value::record(crate::Record::new(vec![(
                xur_span::Symbol::intern("owner"),
                Value::tuple(vec![map.clone(), Value::int(1)]),
            )]));
            entries.insert(MapKey::new(Value::str("self")).unwrap(), inner);
            map
        }
        assert!(finishes(|| cyclic() == cyclic()));
    }

    #[test]
    fn comparing_the_same_lists_in_opposite_orders_on_two_threads_finishes() {
        finishes(|| {
            let nested = |n: i64| Value::list(vec![Value::list(vec![Value::int(n)])]);
            let (left, right) = (nested(1), nested(1));
            let threads: Vec<_> = [(left.clone(), right.clone()), (right, left)]
                .into_iter()
                .map(|(a, b)| {
                    thread::spawn(move || {
                        for _ in 0..20_000 {
                            assert!(a == b);
                        }
                    })
                })
                .collect();
            for thread in threads {
                thread.join().unwrap();
            }
        });
    }

    #[test]
    fn with_pair_in_opposite_orders_on_two_threads_finishes() {
        finishes(|| {
            let left = Arc::new(std::sync::Mutex::new(1));
            let right = Arc::new(std::sync::Mutex::new(2));
            let threads: Vec<_> = [
                (Arc::clone(&left), Arc::clone(&right)),
                (Arc::clone(&right), Arc::clone(&left)),
            ]
            .into_iter()
            .map(|(a, b)| {
                thread::spawn(move || {
                    for _ in 0..20_000 {
                        assert_eq!(with_pair(&a, &b, |a, b| a + b), 3);
                    }
                })
            })
            .collect();
            for thread in threads {
                thread.join().unwrap();
            }
        });
    }

    #[test]
    fn with_pair_hands_each_side_its_own_value() {
        let left = Arc::new(std::sync::Mutex::new("left"));
        let right = Arc::new(std::sync::Mutex::new("right"));
        assert_eq!(with_pair(&left, &right, |a, b| (*a, *b)), ("left", "right"));
        assert_eq!(with_pair(&right, &left, |a, b| (*a, *b)), ("right", "left"));
        assert_eq!(with_pair(&left, &left, |a, b| (*a, *b)), ("left", "left"));
    }

    #[test]
    fn equality_sees_through_nested_containers() {
        let nested = |n: i64| {
            Value::list(vec![
                Value::int(1),
                Value::tuple(vec![Value::str("a"), Value::list(vec![Value::int(n)])]),
                Value::bytes(vec![1, 2]),
            ])
        };
        assert_eq!(nested(1), nested(1));
        assert_ne!(nested(1), nested(2));
        assert_ne!(
            Value::list(vec![Value::int(1)]),
            Value::list(vec![Value::int(1), Value::int(2)])
        );
        let map = |n: i64| Value::map(vec![(Value::str("k"), Value::list(vec![Value::int(n)]))]);
        assert_eq!(map(1).unwrap(), map(1).unwrap());
        assert_ne!(map(1).unwrap(), map(2).unwrap());
    }
}
