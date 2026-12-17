//! `std::thread`: running code in parallel.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use facet::Facet;
use xur_runtime::convert::into_value;
use xur_runtime::desc::T;
use xur_runtime::registry::RawSig;
use xur_runtime::{Dyn, Raise, Registry, RunResult, RuntimeError, TypeDesc, Value, lock};

/// A running thread. Joining it gives the result of its function.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct JoinHandle(Arc<Mutex<Option<thread::JoinHandle<RunResult<Value>>>>>);

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::thread", |module| {
        module
            .raw_function_sig(
                "spawn",
                RawSig::new()
                    .param("f", TypeDesc::func([], TypeDesc::T))
                    .returns(TypeDesc::of::<JoinHandle>()),
                |cx, args| {
                    let [f] = args else {
                        return Err(RuntimeError::new("`spawn` takes a function or closure"));
                    };
                    let handle = cx.spawn(f.clone())?;
                    into_value(cx, JoinHandle(Arc::new(Mutex::new(Some(handle)))))
                },
            )
            .named_function("sleep", &["millis"], |millis: u64| {
                thread::sleep(Duration::from_millis(millis))
            })
            .ty::<JoinHandle>()
            .method("join", |handle: &JoinHandle| -> Raise<Dyn<T>> {
                Raise((|| {
                    let joined = lock(&handle.0)
                        .take()
                        .ok_or_else(|| RuntimeError::new("the thread was already joined"))?;
                    // A runtime error in the thread is one in the joining thread.
                    joined
                        .join()
                        .map_err(|_| RuntimeError::new("the thread panicked"))?
                        .map(Dyn::new)
                })())
            });
    });
}
