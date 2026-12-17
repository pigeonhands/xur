//! Static type inference for Xur.
//!
//! Xur checks types when values arrive at runtime, so a program needs no
//! static types to run. This crate infers them anyway, for tools: every
//! expression and pattern gets a [`Ty`], and every method call the
//! function it calls with its signature filled in for the receiver
//! (`unwrap` on an `Option<str>` returns `str`). Where nothing can be
//! known the type is [`Ty::Unknown`], which agrees with every type.
//!
//! The language server shows these types; a static checker reports the
//! [`TypeError`]s inference records where two types can't agree.
//!
//! ```ignore
//! let types = xur_types::check_program(&program, &items, &registry);
//! let ty = types.expr_ty(expr.id);
//! ```

mod env;
mod infer;
mod lower;
mod members;
mod native;
mod results;
mod ty;

#[cfg(test)]
mod tests;

use xur_resolve::{ItemIndex, Program};
use xur_runtime::Registry;

pub use members::{Member, MemberKind, members};
pub use results::{Callee, MethodRes, TypeError, TypeckResults};
pub use ty::{DisplayCx, Ty, TyDisplay, TyVid};

/// Infers the types in every function and constant of `program`.
pub fn check_program(program: &Program, items: &ItemIndex, registry: &Registry) -> TypeckResults {
    let env = env::Env::new(program, items, registry);
    for body in env.bodies.clone() {
        env.ensure_checked(body.def());
    }
    env.state.into_inner().results
}
