//! `std::cell`: shared mutable values for cross-closure state.

use std::sync::{Arc, RwLock};

use facet::Facet;
use xur_runtime::TypeDesc;
use xur_runtime::desc::T;
use xur_runtime::registry::RawSig;
use xur_runtime::{Context, Dyn, NativeObject, Registry, RunResult, RuntimeError, Value};

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Cell(Arc<RwLock<Value>>);

#[cfg(feature = "egui-widgets")]
impl Cell {
    /// The value held, for native code sharing a script's cell.
    pub(crate) fn value(&self) -> Value {
        self.0.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Replace the value held; the script sees it through its own handle.
    pub(crate) fn set_value(&self, value: Value) {
        *self.0.write().unwrap_or_else(|p| p.into_inner()) = value;
    }
}

/// Builds a `Cell<T>` from one argument, taking `T` from the value's type.
/// Shared by the freestanding `cell::new` and the associated `Cell::new`, so
/// both construct identically.
fn make_cell(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [value] = args else {
        return Err(RuntimeError::new("`Cell::new` takes one argument"));
    };
    let ty = cx
        .registry()
        .type_of_shape(Cell::SHAPE)
        .ok_or_else(|| RuntimeError::new("Cell type not registered"))?;
    let type_args = value.builtin_type().into_iter().collect();
    let cell = Cell(Arc::new(RwLock::new(value.clone())));
    let obj = NativeObject::with_type_args(ty, cell, type_args);
    Ok(Value::Native(obj.into()))
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::cell", |module| {
        module.raw_function_sig(
            "new",
            RawSig::new()
                .param("value", TypeDesc::T)
                .returns(TypeDesc::of::<Cell>().with_args([TypeDesc::T])),
            make_cell,
        );
        module
            .ty::<Cell>()
            // `Cell::<T>::new(value)`, the same as the freestanding `cell::new`.
            .raw_function_sig(
                "new",
                RawSig::new()
                    .param("value", TypeDesc::T)
                    .returns(TypeDesc::of::<Cell>().with_args([TypeDesc::T])),
                make_cell,
            )
            .method("get", |cell: &Cell| -> Dyn<T> {
                Dyn::new(cell.0.read().unwrap_or_else(|p| p.into_inner()).clone())
            })
            .raw_method_sig(
                "set",
                RawSig::new().param("value", TypeDesc::T),
                |_cx, args| {
                    let [Value::Native(object), value] = args else {
                        return Err(RuntimeError::new("`set` takes one argument"));
                    };
                    if let Some(&expected) = object.type_args().first()
                        && value.builtin_type() != Some(expected)
                    {
                        return Err(RuntimeError::new(format!(
                            "Cell<{expected}> cannot hold a {}",
                            value.kind(),
                        )));
                    }
                    let cell = object
                        .with(|c: &Cell| c.clone())
                        .ok_or_else(|| RuntimeError::new("expected a `Cell`"))?;
                    *cell.0.write().unwrap_or_else(|p| p.into_inner()) = value.clone();
                    Ok(Value::Unit)
                },
            );
    });
}
