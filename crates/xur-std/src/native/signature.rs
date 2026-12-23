//! Function signatures as values: built on their own, read back from a
//! function, and given whole to a function builder.

use facet::Facet;
use xur_runtime::marshal::Raise;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OptionalArg, RunResult, RuntimeError};

use super::{Builder, ffi};

/// A checked function signature: argument types, return type, calling
/// convention, and where the variadic arguments start. Shown as C would
/// declare it.
#[derive(Facet, Clone, PartialEq)]
#[facet(opaque)]
pub struct Signature(pub(super) ffi::Signature);

impl std::fmt::Display for Signature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A signature under construction. Each step returns a new builder.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct SignatureBuilder(ffi::SignatureBuilder);

impl std::fmt::Display for SignatureBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SignatureBuilder")
    }
}

/// An argument index as native counts them.
fn argument_index(index: i64) -> RunResult<usize> {
    usize::try_from(index)
        .map_err(|_| RuntimeError::new(format!("{index} is not an argument index")))
}

pub(super) fn register(native: &mut ModuleBuilder<'_>) {
    native
        .ty::<SignatureBuilder>()
        .named_method(
            "arg",
            &["ty"],
            |builder: &SignatureBuilder, ty: ffi::Type| -> SignatureBuilder {
                SignatureBuilder(builder.0.clone().arg(ty))
            },
        )
        .named_method(
            "args",
            &["types"],
            |builder: &SignatureBuilder, types: Vec<ffi::Type>| -> SignatureBuilder {
                SignatureBuilder(builder.0.clone().args(types))
            },
        )
        .named_method(
            "ret",
            &["ty"],
            |builder: &SignatureBuilder, ty: ffi::Type| -> SignatureBuilder {
                SignatureBuilder(builder.0.clone().ret(ty))
            },
        )
        .named_method(
            "conv",
            &["conv"],
            |builder: &SignatureBuilder, conv: ffi::CallConv| -> SignatureBuilder {
                SignatureBuilder(builder.0.clone().conv(conv))
            },
        )
        // The arguments declared so far are the fixed ones; a call adds the
        // rest.
        .method(
            "variadic",
            |builder: &SignatureBuilder| -> SignatureBuilder {
                SignatureBuilder(builder.0.clone().variadic())
            },
        )
        .method(
            "this_before_hidden_return",
            |builder: &SignatureBuilder| -> SignatureBuilder {
                SignatureBuilder(builder.0.clone().this_before_hidden_return())
            },
        )
        // Check the signature and freeze it.
        .method(
            "build",
            |builder: &SignatureBuilder| -> Result<Signature, String> {
                builder
                    .0
                    .clone()
                    .build()
                    .map(Signature)
                    .map_err(|error| error.to_string())
            },
        );

    native
        .ty::<Signature>()
        .function("builder", || -> SignatureBuilder {
            SignatureBuilder(ffi::Signature::builder())
        })
        .method("args", |signature: &Signature| -> Vec<ffi::Type> {
            signature.0.args().to_vec()
        })
        .method("ret", |signature: &Signature| -> ffi::Type {
            signature.0.ret().clone()
        })
        .method("conv", |signature: &Signature| -> ffi::CallConv {
            signature.0.conv()
        })
        // How many arguments come before the variadic ones; `None` for a
        // function that is not variadic.
        .method("fixed_args", |signature: &Signature| -> Option<u64> {
            signature.0.fixed_args().map(|count| count as u64)
        })
        .method(
            "this_before_hidden_return",
            |signature: &Signature| -> bool { signature.0.this_before_hidden_return() },
        )
        .method("is_variadic", |signature: &Signature| -> bool {
            signature.0.is_variadic()
        })
        // Whether argument `index` is one of the variadic ones.
        .named_method(
            "is_variadic_arg",
            &["index"],
            |signature: &Signature, index: i64| -> Raise<bool> {
                Raise(argument_index(index).map(|index| signature.0.is_variadic_arg(index)))
            },
        )
        // The signature of one call of a variadic function: this one with
        // `types` after its arguments.
        .named_method(
            "with_variadic_args",
            &["types"],
            |signature: &Signature, types: Vec<ffi::Type>| -> Signature {
                Signature(signature.0.with_variadic_args(types))
            },
        )
        // A builder that starts from this signature.
        .method("to_builder", |signature: &Signature| -> SignatureBuilder {
            SignatureBuilder(signature.0.clone().into())
        })
        .method("to_str", |signature: &Signature| -> String {
            signature.0.to_string()
        });

    // Where each argument and the return value of a call go: reflected
    // records and enums, read field by field.
    native.ty::<ffi::abi::Ext>();
    native.ty::<ffi::abi::Loc>();
    native.ty::<ffi::abi::Piece>();
    native.ty::<ffi::abi::RetPlan>();
    native
        .ty::<ffi::abi::ArgPlan>()
        // The pieces of an argument passed by value; none for one passed
        // by reference.
        .method(
            "pieces",
            |plan: &ffi::abi::ArgPlan| -> Vec<ffi::abi::Piece> { plan.pieces().to_vec() },
        );
    native.ty::<ffi::abi::CallPlan>().named_function(
        "new",
        &["signature", "flavor"],
        |signature: Signature,
         flavor: OptionalArg<ffi::abi::Flavor>|
         -> Result<ffi::abi::CallPlan, String> {
            // A signature made by `with_variadic_args` has not been checked.
            let checked = ffi::SignatureBuilder::from(signature.0)
                .build()
                .map_err(|error| error.to_string())?;
            Ok(ffi::abi::CallPlan::new(
                &checked,
                flavor.0.unwrap_or(ffi::abi::Flavor::host()),
            ))
        },
    );

    // Replace everything the builder has declared with `signature`.
    native.ty_existing::<Builder>().named_method(
        "signature",
        &["signature"],
        |builder: &Builder, signature: Signature| -> Builder {
            Builder(builder.0.clone().signature(signature.0))
        },
    );
}
