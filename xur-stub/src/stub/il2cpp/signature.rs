//! A method as its hook sees it, from its metadata: the arguments and the
//! result of its compiled code, and that code's C signature.
//!
//! A compiled method is a plain C function in the platform's convention: the
//! instance (`this`) first for an instance method, then the declared
//! parameters, then a trailing `MethodInfo*`. What each is passed as, and
//! what it is to managed code, is the runtime library's to say
//! ([`Method::native_arguments`](rt::Method::native_arguments)).

use hao_il2cpp_runtime::{self as rt, NativeArgument, NativeKind, NativeReturn};
use hooking::native::{CallConv, Signature, Type};

/// A method, as its metadata describes it.
#[derive(Debug, Clone)]
pub(super) struct MethodDescription {
    /// The managed signature, for display.
    pub(super) signature: String,
    /// The arguments compiled code takes that a hook callback sees: `this`
    /// (for an instance method), then the declared parameters.
    pub(super) arguments: Vec<NativeArgument>,
    /// What the method returns.
    pub(super) returned: NativeReturn,
}

impl MethodDescription {
    /// `method`, read from the runtime's metadata. Fails, naming the type,
    /// if one has no C type.
    pub(super) fn of(method: &rt::Method) -> Result<Self, String> {
        let mut arguments = method.native_arguments().map_err(|e| e.to_string())?;
        if method.is_instance()
            && let Some(this) = arguments.first_mut()
        {
            // A callback gets every method's `this` as an object, a value
            // type's method's too.
            this.kind = NativeKind::Object;
        }
        Ok(Self {
            signature: method.signature(),
            arguments,
            returned: method.native_return().map_err(|e| e.to_string())?,
        })
    }

    /// The signature of the method's compiled code under `convention`: the
    /// [`arguments`](Self::arguments), then the `MethodInfo*` every method
    /// takes last.
    pub(super) fn native_signature(&self, convention: CallConv) -> Result<Signature, String> {
        Signature::builder()
            .conv(convention)
            .args(
                self.arguments
                    .iter()
                    .map(|argument| argument.native_type.clone()),
            )
            .arg(Type::Pointer)
            .ret(self.returned.native_type.clone())
            .build()
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
pub(super) mod test_types;
#[cfg(test)]
mod tests;
