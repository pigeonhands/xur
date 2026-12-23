//! The hook a callback's own types describe: `hook(|this, amount: f32| ..)`
//! says the hooked function takes a 64-bit integer and a `float`, with no
//! signature declared beside it.
//!
//! Each parameter the callback declares a type for is an argument of that
//! type; one it leaves untyped is a 64-bit integer, which is what an integer
//! register holds. A callback declared to return `Option<R>` also says what
//! the function returns. The hook [reads the saved
//! registers](super::registers) while every argument is in one; for an
//! argument that isn't (on the stack, a struct by value) it is a native
//! hook, which needs that return type.

use hooking::native::{CallConv, Type};
use xur_resolve::{PrimTy, RtType};
use xur_runtime::XurCallback;
use xur_runtime::convert::ConvertCx;

use super::EnteredFrom;
use super::declared::{Conversion, DeclaredHook, Mode, Param, Returned};

impl Param {
    /// The param a callback parameter declared as `declared` (if it
    /// declared a type) stands for, or why no argument is of that type.
    fn from_callback_type(cx: &dyn ConvertCx, declared: Option<&RtType>) -> Result<Self, String> {
        match declared {
            // Whatever an integer register holds.
            None | Some(RtType::Any) => Ok(Self {
                native: Type::I64,
                conversion: Conversion::Int,
            }),
            // One byte, as C and the managed runtimes pass it: the rest of
            // its register is not the caller's to define.
            Some(RtType::Prim(PrimTy::Bool)) => Ok(Self {
                native: Type::U8,
                conversion: Conversion::Bool,
            }),
            Some(RtType::Unit) => Err("`()` is no argument's type".to_owned()),
            // Every other type is what it is in a declared signature.
            Some(declared) => Self::from_declared(cx, declared),
        }
    }
}

/// What a function hooked with `callback` returns, as far as the callback
/// says: the `R` of a declared `-> Option<R>`.
fn returned_by(callback: &XurCallback, mode: Mode) -> Result<Returned, String> {
    match mode {
        // The callback returns the arguments, not the function's result.
        Mode::RewriteArgs => Ok(Returned::SaidByCallback(None)),
        Mode::Detour | Mode::CallObject => match callback.returned_option_item_type() {
            None | Some(RtType::Any) => Ok(Returned::SaidByCallback(None)),
            Some(item) => Param::from_declared(callback.cx(), &item)
                .map(|ret| Returned::SaidByCallback(Some(ret)))
                .map_err(|why| format!("return type: {why}")),
        },
    }
}

impl DeclaredHook {
    /// A hook running `callback` for a function whose arguments are the
    /// callback's declared parameters, in the host's convention. Fails,
    /// naming the parameter, if one is of a type no argument has.
    pub(crate) fn from_callback(callback: XurCallback, mode: Mode) -> Result<Self, String> {
        if super::call_object::takes_call(&callback) {
            return Err(
                "a callback that takes the `Call` needs the function's signature: \
                 declare it (`create_as::<fn(..) -> R>`, `hook_as::<fn(..) -> R>`)"
                    .to_owned(),
            );
        }
        let cx = callback.cx();
        let params = callback
            .param_types()
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(index, declared)| {
                Param::from_callback_type(cx, declared.as_ref())
                    .map_err(|why| format!("parameter {index}: {why}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ret = returned_by(&callback, mode)?;
        Ok(Self {
            callback,
            mode,
            params,
            ret,
            conv: CallConv::default(),
            this_before_hidden_return: false,
            entered_from: EnteredFrom::Native,
            call_shape: None,
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            address: 0,
            #[cfg(any(feature = "hao-runtime", feature = "mono"))]
            method: None,
        })
    }
}

#[cfg(test)]
mod tests;
