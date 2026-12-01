use std::sync::{Arc, Mutex};

use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, RuntimeError};

use super::{DotnetEmitter, DotnetMethodBody, DotnetToken};

macro_rules! emit {
    ($e:expr) => {
        $e.0.lock().unwrap().as_mut().expect("emitter finished")
    };
}

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    let mut il = dotnet.submodule("il");
    il.function("emitter", || {
        DotnetEmitter(Arc::new(Mutex::new(Some(hao::dotnet::il::Emitter::new()))))
    });

    il.ty::<DotnetEmitter>("Emitter")
        .method("ldstr", |e: &DotnetEmitter, s: String| {
            emit!(e).ldstr(&s);
        })
        .method("call", |e: &DotnetEmitter, token: DotnetToken| {
            emit!(e).call(token.0);
        })
        .method("callvirt", |e: &DotnetEmitter, token: DotnetToken| {
            emit!(e).callvirt(token.0);
        })
        .method("newobj", |e: &DotnetEmitter, token: DotnetToken| {
            emit!(e).newobj(token.0);
        })
        .method("ldc_i4", |e: &DotnetEmitter, v: i64| {
            emit!(e).ldc_i4(v as i32);
        })
        .method("ldarg", |e: &DotnetEmitter, i: i64| {
            emit!(e).ldarg(i as u16);
        })
        .method("ldloc", |e: &DotnetEmitter, i: i64| {
            emit!(e).ldloc(i as u16);
        })
        .method("stloc", |e: &DotnetEmitter, i: i64| {
            emit!(e).stloc(i as u16);
        })
        .method("ret", |e: &DotnetEmitter| {
            emit!(e).ret();
        })
        .method("pop", |e: &DotnetEmitter| {
            emit!(e).pop();
        })
        .method("dup", |e: &DotnetEmitter| {
            emit!(e).dup();
        })
        .method("ldnull", |e: &DotnetEmitter| {
            emit!(e).ldnull();
        })
        .method("finish", |e: &DotnetEmitter| -> Raise<DotnetMethodBody> {
            Raise(match e.0.lock().unwrap().take() {
                Some(emitter) => Ok(DotnetMethodBody(emitter.finish())),
                None => Err(RuntimeError::new("emitter already finished")),
            })
        });
}
