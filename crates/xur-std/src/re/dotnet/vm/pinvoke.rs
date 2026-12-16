//! Intercepting P/Invoke (native) calls from a script:
//! `vm::options().pinvoke(f)` registers `f`, which the run calls for every
//! `extern`/P-Invoke method it reaches, with an [`ExternCall`] (the library,
//! entry point and already-folded arguments). `f` returns an [`Outcome`] built
//! with `vm::extern_value(v)`, `vm::extern_unknown()` or `vm::extern_bail()`:
//! supply a result, let the VM treat the call as unmodeled, or abort the run.
//!
//! The VM core never links or calls native code itself; this is how an embedder
//! resolves `extern` calls. (Calling the real library from the hook — via the
//! `native` feature's `ExternCall::native_function()` — is a follow-up that ties
//! into `std::native`.)

use std::cell::RefCell;
use std::sync::Arc;

use facet::Facet;
use hao_vm::{ExternHandler, ExternOutcome};
use xur_runtime::XurFn;
use xur_runtime::registry::ModuleBuilder;

use super::{VmVal, VmValue, project_val, value_of};

/// A script callback for native calls: `fn(ExternCall) -> Outcome`.
pub(super) type PinvokeFn = XurFn<fn(ExternCall) -> Outcome>;

/// What the hook sees of one intercepted native call.
struct ExternCallState {
    library: String,
    entry_point: String,
    args: Vec<VmVal>,
}

/// A resolved P/Invoke call site, as the hook sees it: read-only.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct ExternCall(Arc<ExternCallState>);

#[derive(Clone)]
enum OutcomeKind {
    Value(VmVal),
    Unknown,
    Bail,
}

/// What the hook decides for a native call: a concrete result, "unmodeled", or
/// abort. Built with `vm::extern_value`/`extern_unknown`/`extern_bail`.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Outcome(OutcomeKind);

/// hao-vm's P/Invoke handler, calling the script's hook; its error (if any)
/// bails the run and is reported when it ends.
pub(super) struct Pinvoke<'a> {
    pub(super) hook: &'a PinvokeFn,
    pub(super) error: RefCell<Option<String>>,
}

impl ExternHandler for Pinvoke<'_> {
    fn call(&self, call: &hao_vm::ExternCall<'_>) -> ExternOutcome {
        if self.error.borrow().is_some() {
            return ExternOutcome::Bail;
        }
        let projected = ExternCall(Arc::new(ExternCallState {
            library: call.library.to_owned(),
            entry_point: call.entry_point.to_owned(),
            args: call.args.iter().cloned().map(project_val).collect(),
        }));
        match self.hook.call(projected) {
            Ok(outcome) => match outcome.0 {
                OutcomeKind::Value(v) => ExternOutcome::Value(value_of(&v)),
                OutcomeKind::Unknown => ExternOutcome::Unknown,
                OutcomeKind::Bail => ExternOutcome::Bail,
            },
            Err(e) => {
                *self.error.borrow_mut() = Some(e.to_string());
                ExternOutcome::Bail
            }
        }
    }
}

pub(super) fn register(vm: &mut ModuleBuilder<'_>) {
    // Outcome constructors.
    vm.named_function("extern_value", &["value"], |value: VmValue| -> Outcome {
        Outcome(OutcomeKind::Value(value.0))
    })
    .function("extern_unknown", || -> Outcome {
        Outcome(OutcomeKind::Unknown)
    })
    .function("extern_bail", || -> Outcome { Outcome(OutcomeKind::Bail) });

    vm.ty_named::<ExternCall>("ExternCall")
        // The native library the method is imported from, e.g. "libc".
        .method("library", |c: &ExternCall| c.0.library.clone())
        // The native entry point, e.g. "GetTickCount".
        .method("entry_point", |c: &ExternCall| c.0.entry_point.clone())
        // The call arguments, already folded (an unfoldable one is `unknown`).
        .method("args", |c: &ExternCall| {
            c.0.args.iter().cloned().map(VmValue).collect::<Vec<_>>()
        });

    vm.ty_named::<Outcome>("Outcome");
}
