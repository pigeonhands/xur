//! The runtime-helper ABI shared between the compiled code and the VM.
//!
//! Each [`Helper`] is a function the JIT-compiled code calls back into the VM
//! for things it can't do natively (reading a frame register, boxing a result,
//! raising, calling an un-compiled function, …). One place owns, per helper,
//! both its symbol name — which the VM registers (see the VM's
//! `jit_abi::symbols`) — and its C ABI, from which [`codegen`](crate::codegen)
//! derives the Cranelift signature it imports. Keeping the two together means
//! the declaration and the symbol table can't drift: add a variant, give it a
//! name and a shape here, and both sides follow. (The VM's `extern "C"` bodies
//! must still match the shape by hand — that is inherent to an FFI boundary.)

/// A parameter or return type in a helper's C ABI. `Ptr` is the host pointer
/// width — an opaque pointer or a `usize` length.
#[derive(Clone, Copy)]
pub enum AbiTy {
    Ptr,
    I8,
    I32,
    I64,
    F32,
    F64,
}

/// A runtime helper the compiled code calls. The `HELPER`-name strings and the
/// hand-written Cranelift signatures that used to be scattered through codegen
/// live here as `name`/`params`/`ret`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Helper {
    /// Reads a frame register's integer as raw i64 bits. `(frame, reg) -> i64`.
    RegI64,
    /// Reads a frame register as an f64. `(frame, reg) -> f64`.
    RegF64,
    /// Boxes an integer result. `(out, bits, byte_width, signed)`.
    ReturnInt,
    /// Boxes an f64 result. `(out, v)`.
    ReturnFloat,
    /// Boxes an f32 result. `(out, v)`.
    ReturnF32,
    /// Boxes a bool result (`v != 0`). `(out, v)`.
    ReturnBool,
    /// Raises `RuntimeError::new(msg)` from a `(ptr, len)`. `(out, ptr, len)`.
    Raise,
    /// Like [`Raise`](Self::Raise) but appends `": {n}"`. `(out, ptr, len, n)`.
    RaiseInt,
    /// The call trampoline for an out-of-group callee.
    /// `(interp, def, args, n, kinds, result, result_kind, out) -> ok`.
    Call,
    /// Rounds half away from zero (`f64::round`). `(x) -> x`.
    Fround,
    /// The float remainder `a % b`. `(a, b) -> r`.
    Frem,
    /// Enters a compiled activation (depth guard). `(interp, err_out) -> ok`.
    Enter,
    /// Leaves a compiled activation. `(interp)`.
    Exit,
}

impl Helper {
    /// Every helper, for declaring them all up front. In variant-declaration
    /// order, so `self as usize` indexes it (relied on by codegen's cache).
    pub const ALL: [Helper; 13] = [
        Helper::RegI64,
        Helper::RegF64,
        Helper::ReturnInt,
        Helper::ReturnFloat,
        Helper::ReturnF32,
        Helper::ReturnBool,
        Helper::Raise,
        Helper::RaiseInt,
        Helper::Call,
        Helper::Fround,
        Helper::Frem,
        Helper::Enter,
        Helper::Exit,
    ];

    /// The symbol name the VM registers this helper under.
    pub fn name(self) -> &'static str {
        match self {
            Helper::RegI64 => "xur_jit_reg_i64",
            Helper::RegF64 => "xur_jit_reg_f64",
            Helper::ReturnInt => "xur_jit_return_int",
            Helper::ReturnFloat => "xur_jit_return_float",
            Helper::ReturnF32 => "xur_jit_return_f32",
            Helper::ReturnBool => "xur_jit_return_bool",
            Helper::Raise => "xur_jit_raise",
            Helper::RaiseInt => "xur_jit_raise_int",
            Helper::Call => "xur_jit_call",
            Helper::Fround => "xur_jit_fround",
            Helper::Frem => "xur_jit_frem",
            Helper::Enter => "xur_jit_enter",
            Helper::Exit => "xur_jit_exit",
        }
    }

    /// The helper's parameter types, in order.
    pub fn params(self) -> &'static [AbiTy] {
        use AbiTy::*;
        match self {
            Helper::RegI64 | Helper::RegF64 => &[Ptr, I32],
            Helper::ReturnInt => &[Ptr, I64, I32, I8],
            Helper::ReturnFloat => &[Ptr, F64],
            Helper::ReturnF32 => &[Ptr, F32],
            Helper::ReturnBool => &[Ptr, I64],
            Helper::Raise => &[Ptr, Ptr, Ptr],
            Helper::RaiseInt => &[Ptr, Ptr, Ptr, I64],
            Helper::Call => &[Ptr, I32, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::Fround => &[F64],
            Helper::Frem => &[F64, F64],
            Helper::Enter => &[Ptr, Ptr],
            Helper::Exit => &[Ptr],
        }
    }

    /// The helper's return type, if it returns a value.
    pub fn ret(self) -> Option<AbiTy> {
        match self {
            Helper::RegI64 => Some(AbiTy::I64),
            Helper::RegF64 | Helper::Fround | Helper::Frem => Some(AbiTy::F64),
            Helper::Call | Helper::Enter => Some(AbiTy::I8),
            Helper::ReturnInt
            | Helper::ReturnFloat
            | Helper::ReturnF32
            | Helper::ReturnBool
            | Helper::Raise
            | Helper::RaiseInt
            | Helper::Exit => None,
        }
    }
}
