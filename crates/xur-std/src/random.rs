use rand::RngExt;
use xur_runtime::TypeDesc;
use xur_runtime::desc::{ListOf, T};
use xur_runtime::registry::RawSig;
use xur_runtime::{Dyn, Raise, Registry, RuntimeError, Value, XurList, lock};

pub(crate) fn register(registry: &Registry) {
    registry
        .module("std::random")
        // Bare int via `Raise`, not `Result`: a caller asks for `int(1, 100)` and
        // uses the number directly; `min > max` is a caller bug, not a recoverable
        // runtime error, so it raises rather than forcing a `?` on every draw.
        .named_function("int", &["min", "max"], |min: i64, max: i64| -> Raise<i64> {
            Raise(if min > max {
                Err(RuntimeError::new(format!(
                    "`int`: min ({min}) must be <= max ({max})"
                )))
            } else {
                Ok(rand::rng().random_range(min..=max))
            })
        })
        .function("float", || rand::rng().random::<f64>())
        .function("bool", || rand::rng().random::<bool>())
        .raw_function_sig(
            "choice",
            RawSig::new()
                .param("list", TypeDesc::list(TypeDesc::T))
                .returns(TypeDesc::T),
            |_cx, args| {
                let [Value::List(list)] = args else {
                    return Err(RuntimeError::new("`choice` takes a list"));
                };
                let items = lock(list);
                if items.is_empty() {
                    return Err(RuntimeError::new("`choice` called on an empty list"));
                }
                let i = rand::rng().random_range(0..items.len());
                Ok(items[i].clone())
            },
        )
        .named_function("shuffle", &["list"], |list: XurList| -> Dyn<ListOf<T>> {
            let mut items = lock(&list.0).items.clone();
            let mut rng = rand::rng();
            for i in (1..items.len()).rev() {
                let j = rng.random_range(0..=i);
                items.swap(i, j);
            }
            Dyn::new(Value::list(items))
        })
        .named_function("bytes", &["len"], |len: usize| -> Vec<u8> {
            let mut buf = vec![0u8; len];
            rand::rng().fill(&mut buf[..]);
            buf
        });
}
