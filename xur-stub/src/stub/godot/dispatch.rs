//! Main-thread dispatch — queue or synchronously call closures on the game thread.

use xur_runtime::TypeDesc;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{RuntimeError, Value};

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    let dispatch = RawSig::new().param("callback", TypeDesc::func([], TypeDesc::UNIT));
    m.raw_function_sig("dispatch", dispatch, |cx, args| {
        let [callback] = args else {
            return Err(RuntimeError::new("`dispatch` takes a callback"));
        };
        let callback = callback.clone();
        let handle: Box<xur_vm::SharedHandle> = cx
            .shared_handle()
            .and_then(|h| h.downcast().ok())
            .ok_or_else(|| RuntimeError::new("dispatch requires VM support"))?;
        let handle = *handle;

        hao_godot::dispatch::queue(move || {
            if let Err(e) = handle.call_closure(&callback, &[]) {
                tracing::error!("godot dispatch callback error: {}", e.message());
            }
        })
        .map_err(|e| RuntimeError::new(e.to_string()))?;
        Ok(Value::Unit)
    });

    let dispatch_call = RawSig::new()
        .param("callback", TypeDesc::func([], TypeDesc::T))
        .returns(TypeDesc::T);
    m.raw_function_sig("dispatch_call", dispatch_call, |cx, args| {
        let [callback] = args else {
            return Err(RuntimeError::new("`dispatch_call` takes a callback"));
        };
        let callback = callback.clone();
        let handle: Box<xur_vm::SharedHandle> = cx
            .shared_handle()
            .and_then(|h| h.downcast().ok())
            .ok_or_else(|| RuntimeError::new("dispatch_call requires VM support"))?;
        let handle = *handle;

        let result = hao_godot::dispatch::call(move || handle.call_closure(&callback, &[]))
            .map_err(|e| RuntimeError::new(e.to_string()))?;

        result.map_err(|e| RuntimeError::new(e.message()))
    });
}
