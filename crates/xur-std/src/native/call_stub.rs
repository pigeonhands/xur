//! The generated code native calls go through, as a value: [`CallStub`].

use facet::Facet;
use xur_runtime::OptionalArg;
use xur_runtime::registry::ModuleBuilder;

use super::{Signature, ffi};

/// The machine code that makes a call of one signature under one flavor's
/// rules, whichever function it calls.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct CallStub(pub(super) ffi::CallStub);

impl std::fmt::Display for CallStub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CallStub {}", self.0.signature())
    }
}

pub(super) fn register(native: &mut ModuleBuilder<'_>) {
    native
        .ty::<CallStub>()
        // A stub of its own, apart from the one functions of `signature`
        // share.
        .named_function(
            "new",
            &["signature", "flavor"],
            |signature: Signature,
             flavor: OptionalArg<ffi::abi::Flavor>|
             -> Result<CallStub, String> {
                let flavor = flavor.0.unwrap_or(ffi::abi::Flavor::host());
                ffi::CallStub::new(&signature.0, flavor)
                    .map(CallStub)
                    .map_err(|error| error.to_string())
            },
        )
        // Where the stub's code is.
        .method("address", |stub: &CallStub| -> u64 {
            stub.0.as_ptr() as usize as u64
        })
        .method("signature", |stub: &CallStub| -> Signature {
            Signature(stub.0.signature().clone())
        })
        .method("flavor", |stub: &CallStub| -> ffi::abi::Flavor {
            stub.0.flavor()
        });
}
