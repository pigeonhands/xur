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
    /// Returns a borrowed pointer to a frame register's `Value` (for a heap
    /// receiver/arg the kernel passes opaquely). `(frame, reg) -> *const Value`.
    RegValuePtr,
    /// Boxes an integer result. `(out, bits, byte_width, signed)`.
    ReturnInt,
    /// Boxes an f64 result. `(out, v)`.
    ReturnFloat,
    /// Boxes an f32 result. `(out, v)`.
    ReturnF32,
    /// Boxes a bool result (`v != 0`). `(out, v)`.
    ReturnBool,
    /// Writes a heap result: clones the `Value` at `*value_ptr` into the result
    /// slot as `Ok(..)`. `value_ptr` is the returned register's live `Value` (an
    /// owned spill slot or a borrowed frame param — a clone is right for both,
    /// and an owned slot is still dropped on the way out). `(out, value_ptr)`.
    ReturnValue,
    /// Raises `RuntimeError::new(msg)` from a `(ptr, len)`. `(out, ptr, len)`.
    Raise,
    /// Like [`Raise`](Self::Raise) but appends `": {n}"`. `(out, ptr, len, n)`.
    RaiseInt,
    /// Raises an out-of-range `as` cast error, `` expected `{ty}`, found {n} ``,
    /// built VM-side. `target_tag` names the target integer kind (see
    /// `analysis::int_kind_tag`, keeping isize/usize distinct); `n` is the source
    /// value's bits, printed as signed iff `src_signed` != 0 — reproducing the
    /// source `IntValue`'s own decimal. `(out, target_tag, n, src_signed)`.
    RaiseCast,
    /// The call trampoline for an out-of-group callee.
    /// `(interp, def, args, n, kinds, result, result_kind, out) -> ok`.
    Call,
    /// The method-call trampoline: dispatches `recv.<method>(args)` through the
    /// VM. `sym` is the method name's interned `Symbol` id (`Symbol::as_u32`), so
    /// no string crosses and the VM re-resolves it O(1). Arg cell 0 is the
    /// receiver; `kinds` tags each cell (a heap cell holds a borrowed
    /// `*const Value`). `(interp, sym, args, kinds, n, result, result_kind,
    /// out) -> ok`.
    MethodCall,
    /// Like [`MethodCall`](Self::MethodCall) but for a method whose result is an
    /// *owned* heap `Value`: it is stored into spill slot `*slot` (dropping any
    /// live prior value there) and bit `bit` of `*mask` is set, rather than
    /// written to a native result cell. `(interp, sym, args, kinds, n, slot,
    /// mask, bit, out) -> ok`.
    MethodCallHeap,
    /// Builds an owned `Value::str` from an interned `Symbol` id into spill slot
    /// `*slot` (dropping any live prior value) and sets bit `bit` of `*mask`.
    /// `(slot, mask, bit, sym)`.
    NewStr,
    /// Clones the `Value` at `*src` into owned spill slot `*slot` (dropping any
    /// live prior value) and sets bit `bit` of `*mask`. Lowers a `Copy` of a
    /// heap register, so each owned register holds an independent value (no
    /// aliasing). `(slot, mask, bit, src)`.
    CloneSlot,
    /// Drops every live owned-heap spill slot and clears the mask, on a
    /// function exit path (return / raise). `(spill_base, mask)`.
    DropValues,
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
    pub const ALL: [Helper; 21] = [
        Helper::RegI64,
        Helper::RegF64,
        Helper::RegValuePtr,
        Helper::ReturnInt,
        Helper::ReturnFloat,
        Helper::ReturnF32,
        Helper::ReturnBool,
        Helper::ReturnValue,
        Helper::Raise,
        Helper::RaiseInt,
        Helper::RaiseCast,
        Helper::Call,
        Helper::MethodCall,
        Helper::MethodCallHeap,
        Helper::NewStr,
        Helper::CloneSlot,
        Helper::DropValues,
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
            Helper::RegValuePtr => "xur_jit_reg_value_ptr",
            Helper::ReturnInt => "xur_jit_return_int",
            Helper::ReturnFloat => "xur_jit_return_float",
            Helper::ReturnF32 => "xur_jit_return_f32",
            Helper::ReturnBool => "xur_jit_return_bool",
            Helper::ReturnValue => "xur_jit_return_value",
            Helper::Raise => "xur_jit_raise",
            Helper::RaiseInt => "xur_jit_raise_int",
            Helper::RaiseCast => "xur_jit_raise_cast",
            Helper::Call => "xur_jit_call",
            Helper::MethodCall => "xur_jit_method_call",
            Helper::MethodCallHeap => "xur_jit_method_call_heap",
            Helper::NewStr => "xur_jit_new_str",
            Helper::CloneSlot => "xur_jit_clone_slot",
            Helper::DropValues => "xur_jit_drop_values",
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
            Helper::RegI64 | Helper::RegF64 | Helper::RegValuePtr => &[Ptr, I32],
            Helper::ReturnInt => &[Ptr, I64, I32, I8],
            Helper::ReturnFloat => &[Ptr, F64],
            Helper::ReturnF32 => &[Ptr, F32],
            Helper::ReturnBool => &[Ptr, I64],
            Helper::ReturnValue => &[Ptr, Ptr],
            Helper::Raise => &[Ptr, Ptr, Ptr],
            Helper::RaiseInt => &[Ptr, Ptr, Ptr, I64],
            Helper::RaiseCast => &[Ptr, I32, I64, I8],
            Helper::Call => &[Ptr, I32, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::MethodCall => &[Ptr, I32, Ptr, Ptr, I32, Ptr, I32, Ptr],
            Helper::MethodCallHeap => &[Ptr, I32, Ptr, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::NewStr => &[Ptr, Ptr, I32, I32],
            Helper::CloneSlot => &[Ptr, Ptr, I32, Ptr],
            Helper::DropValues => &[Ptr, Ptr],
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
            Helper::RegValuePtr => Some(AbiTy::Ptr),
            Helper::Call | Helper::MethodCall | Helper::MethodCallHeap | Helper::Enter => {
                Some(AbiTy::I8)
            }
            Helper::ReturnInt
            | Helper::ReturnFloat
            | Helper::ReturnF32
            | Helper::ReturnBool
            | Helper::ReturnValue
            | Helper::Raise
            | Helper::RaiseInt
            | Helper::RaiseCast
            | Helper::NewStr
            | Helper::CloneSlot
            | Helper::DropValues
            | Helper::Exit => None,
        }
    }
}
