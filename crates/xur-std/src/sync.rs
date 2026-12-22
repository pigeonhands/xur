//! `std::sync`: channels for sending values between threads.

use std::sync::{Arc, Mutex, TryLockError, mpsc};

use facet::Facet;
use xur_runtime::desc::T;
use xur_runtime::{Dyn, Opt, Registry, Value, lock};

/// The sending half of a channel. Copies of it send to the same receiver.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Sender(mpsc::Sender<Value>);

/// The receiving half of a channel.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Receiver(Arc<Mutex<mpsc::Receiver<Value>>>);

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::sync", |module| {
        module
            .function("channel", || {
                let (sender, receiver) = mpsc::channel();
                (Sender(sender), Receiver(Arc::new(Mutex::new(receiver))))
            })
            .ty::<Sender>()
            .named_method(
                "send",
                &["value"],
                |sender: &Sender, value: Dyn<T>| -> Result<(), String> {
                    sender
                        .0
                        .send(value.0)
                        .map_err(|_| "the receiver is gone".to_string())
                },
            );
        module
            .ty::<Receiver>()
            // By value: the handle is not held while this waits.
            .named_function("recv", &["self"], |receiver: Receiver| -> Opt<Dyn<T>> {
                Opt(lock(&receiver.0).recv().ok().map(Dyn::new))
            })
            .method("try_recv", |receiver: &Receiver| -> Opt<Dyn<T>> {
                // Locked means another thread is waiting in `recv`, which
                // gets whatever arrives: there is nothing for this call.
                let waiting = match receiver.0.try_lock() {
                    Ok(waiting) => waiting,
                    Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                    Err(TryLockError::WouldBlock) => return Opt(None),
                };
                Opt(waiting.try_recv().ok().map(Dyn::new))
            });
    });
}
