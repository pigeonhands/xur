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

use xur_bytecode::IntKind;

/// An error compiled code detects itself and has the VM raise (see
/// [`Helper::Raise`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug, strum::FromRepr)]
#[repr(u32)]
pub enum Raised {
    /// `/` or `%` by zero.
    DivideByZero,
    /// A shift by a count that is negative or too large: `value` is the
    /// count's bits and `detail` its [`CellKind`].
    ShiftAmount,
    /// An ordered comparison of floats, one of them NaN: `detail` is the
    /// operator's `BinOpKind` discriminant.
    FloatCompare,
    /// No arm of a `match` matched.
    NoMatch,
    /// Code the program says is never reached.
    Unreachable,
    /// A range bound too large for a range: `value` is the bound's bits and
    /// `detail` its [`CellKind`].
    RangeBound,
}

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

/// A runtime helper the compiled code calls. Each variant owns, in one place,
/// both its symbol name — the VM registers it under the same string (see the
/// VM's `jit_abi::symbols`) — via `#[strum(serialize = …)]`, and its C ABI
/// shape (`params`/`ret`), from which codegen derives the Cranelift signature.
/// `strum` derives the all-variants iteration (`EnumIter`), the count
/// (`EnumCount`, which sizes codegen's `FuncRef` cache), and the name lookup
/// (`IntoStaticStr`), so there is no hand-maintained variant list to keep in
/// sync. (The VM's `extern "C"` bodies must still match the shape by hand —
/// that is inherent to an FFI boundary.)
#[derive(Clone, Copy, PartialEq, Eq, strum::EnumCount, strum::EnumIter, strum::IntoStaticStr)]
pub enum Helper {
    /// Reads a frame register's integer as raw i64 bits. `(frame, reg) -> i64`.
    #[strum(serialize = "xur_jit_reg_i64")]
    RegI64,
    /// Reads a frame register as an f64. `(frame, reg) -> f64`.
    #[strum(serialize = "xur_jit_reg_f64")]
    RegF64,
    /// Returns a borrowed pointer to a frame register's `Value` (for a heap
    /// receiver/arg the kernel passes opaquely). `(frame, reg) -> *const Value`.
    #[strum(serialize = "xur_jit_reg_value_ptr")]
    RegValuePtr,
    /// Boxes an integer result. `(out, bits, byte_width, signed)`.
    #[strum(serialize = "xur_jit_return_int")]
    ReturnInt,
    /// Boxes an untyped integer literal's value (see `IntValue::Untyped`).
    /// `(out, bits)`.
    #[strum(serialize = "xur_jit_return_untyped_int")]
    ReturnUntypedInt,
    /// Boxes an f64 result. `(out, v)`.
    #[strum(serialize = "xur_jit_return_float")]
    ReturnFloat,
    /// Boxes an f32 result. `(out, v)`.
    #[strum(serialize = "xur_jit_return_f32")]
    ReturnF32,
    /// Boxes a bool result (`v != 0`). `(out, v)`.
    #[strum(serialize = "xur_jit_return_bool")]
    ReturnBool,
    /// Boxes a unit result as `Value::Unit`. `(out)`.
    #[strum(serialize = "xur_jit_return_unit")]
    ReturnUnit,
    /// Writes a heap result: clones the `Value` at `*value_ptr` into the result
    /// slot as `Ok(..)`. `value_ptr` is the returned register's live `Value` (an
    /// owned spill slot or a borrowed frame param — a clone is right for both,
    /// and an owned slot is still dropped on the way out). `(out, value_ptr)`.
    #[strum(serialize = "xur_jit_return_value")]
    ReturnValue,
    /// Raises an error compiled code detects itself: `error` is a
    /// [`Raised`], `value` and `detail` what that one needs. The VM builds the
    /// error with the function its interpreter uses, so the message and kind
    /// are the interpreter's. `(interp, out, error, value, detail)`.
    #[strum(serialize = "xur_jit_raise")]
    Raise,
    /// Records the source span `start..end` as where the error in `*out`
    /// happened, unless it already has a place. `(out, start, end)`.
    #[strum(serialize = "xur_jit_error_at")]
    ErrorAt,
    /// The address of the byte that is non-zero once the program has been
    /// asked to stop, which a compiled loop reads each time round. `(interp)`.
    #[strum(serialize = "xur_jit_interrupt_flag")]
    InterruptFlag,
    /// Raises the error of a program that was asked to stop. `(out)`.
    #[strum(serialize = "xur_jit_interrupted")]
    Interrupted,
    /// Raises the error of an out-of-range `as` cast to the integer type
    /// `target_tag` (an `IntKind` discriminant, keeping isize/usize
    /// distinct). `n` is the source value's bits, read as signed iff
    /// `src_signed` != 0. `(interp, out, target_tag, n, src_signed)`.
    #[strum(serialize = "xur_jit_raise_cast")]
    RaiseCast,
    /// The call trampoline for an out-of-group callee.
    /// `(interp, def, args, n, kinds, result, result_kind, out) -> ok`.
    #[strum(serialize = "xur_jit_call")]
    Call,
    /// The method-call trampoline: dispatches `recv.<method>(args)` through the
    /// VM. `sym` is the method name's interned `Symbol` id (`Symbol::as_u32`), so
    /// no string crosses and the VM re-resolves it O(1). Arg cell 0 is the
    /// receiver; `kinds` tags each cell (a heap cell holds a borrowed
    /// `*const Value`). `(interp, sym, args, kinds, n, result, result_kind,
    /// out) -> ok`.
    #[strum(serialize = "xur_jit_method_call")]
    MethodCall,
    /// Like [`MethodCall`](Self::MethodCall) but for a method whose result is an
    /// *owned* heap `Value`: it is stored into spill slot `*slot` (dropping any
    /// live prior value there) and bit `bit` of `*mask` is set, rather than
    /// written to a native result cell. `(interp, sym, args, kinds, n, slot,
    /// mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_method_call_heap")]
    MethodCallHeap,
    /// A binary operator on heap operands, dispatched to `Interp::binary` (string
    /// `+`, a heap comparison, …), with a *native* result (a bool, …). `op` is
    /// the operator tag (see `analysis::binop_tag`); `lhs`/`rhs` are borrowed
    /// `*const Value`. `(interp, op, lhs, rhs, result, result_kind, out) -> ok`.
    #[strum(serialize = "xur_jit_binary")]
    Binary,
    /// Like [`Binary`](Self::Binary) but for an *owned heap* result (string/list
    /// `+` concatenation): stored into spill slot `*slot` (dropping any live
    /// prior value) with bit `bit` of `*mask` set. `(interp, op, lhs, rhs, slot,
    /// mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_binary_heap")]
    BinaryHeap,
    /// A field/tuple-element read `base.field`, dispatched to `Interp::field`,
    /// with a *native* result. `sym` is the field name's interned `Symbol` id;
    /// `base` is a borrowed `*const Value`, and `field_slot` the instruction's
    /// `FieldSlot`, its cache of where the field is. `(interp, sym, base,
    /// result, result_kind, field_slot, out) -> ok`.
    #[strum(serialize = "xur_jit_field")]
    Field,
    /// Like [`Field`](Self::Field) but for an *owned heap* result (a field that
    /// is itself a string/struct): stored into spill slot `*slot` with bit `bit`
    /// of `*mask` set. `(interp, sym, base, slot, mask, bit, field_slot, out)
    /// -> ok`.
    #[strum(serialize = "xur_jit_field_heap")]
    FieldHeap,
    /// Loads the item a `Def` instruction names (a function, constructor,
    /// constant, module or native function) with a *native* result: only a
    /// numeric/bool constant has one. The `DefRef` is passed as
    /// `DefRef::to_abi`'s `(kind, id)`. `(interp, kind, id, result,
    /// result_kind, out) -> ok`.
    #[strum(serialize = "xur_jit_def")]
    Def,
    /// Like [`Def`](Self::Def) but for an *owned heap* result (a function,
    /// constructor, module or native function value, or a heap constant):
    /// stored into spill slot `*slot` with bit `bit` of `*mask` set.
    /// `(interp, kind, id, slot, mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_def_heap")]
    DefHeap,
    /// An index read `base[index]`, dispatched to the VM's `index`. The two
    /// operands are marshalled as trampoline cells (the base first, the index
    /// second) exactly like a method call's args, so any index type — an int, a
    /// range, a map key — rebuilds VM-side. Native result.
    /// `(args, kinds, n, result, result_kind, out) -> ok`.
    #[strum(serialize = "xur_jit_index")]
    Index,
    /// Like [`Index`](Self::Index) but for an *owned heap* result (a list/string
    /// element, a slice): stored into spill slot `*slot` with bit `bit` of
    /// `*mask` set. `(args, kinds, n, slot, mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_index_heap")]
    IndexHeap,
    /// An index assignment `base[index] = value`, dispatched to the VM's
    /// `set_index`. The three operands are marshalled as trampoline cells (base,
    /// index, value); the base mutates through its shared `Arc`, so no result is
    /// produced. `(interp, args, kinds, n, out) -> ok`.
    #[strum(serialize = "xur_jit_set_index")]
    SetIndex,
    /// Checks a heap value against a written type, as the VM's strict check
    /// does: `ty` is a `*const RtType` the JIT keeps alive, `value` a
    /// borrowed `*const Value`. `(interp, ty, value, out) -> ok`.
    #[strum(serialize = "xur_jit_check_type")]
    CheckType,
    /// Checks the value in owned spill slot `*slot` against `ty`, as
    /// [`CheckType`](Self::CheckType) does, and stores the value the check
    /// converts it to (a record made the struct, a struct made a record) back
    /// into the slot. Bit `bit` of `*mask` says the slot holds a value.
    /// `(interp, ty, slot, mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_check_slot")]
    CheckSlot,
    /// Assigns the value at `src` to the variable in owned spill slot `*slot`
    /// (bit `bit` of `*mask` set), as the interpreter's `assign` does: it is
    /// converted to the type of the value there, or raises. `may_be_unset`
    /// says the variable was declared without a value.
    /// `(interp, slot, mask, bit, src, may_be_unset, out) -> ok`.
    #[strum(serialize = "xur_jit_assign_slot")]
    AssignSlot,
    /// Runs a parameter's `check` on frame register `reg` in place, exactly as
    /// the interpreter does on entry: an integer is range-checked and retyped,
    /// an untyped record becomes the struct. `ty` is a `*const RtType` the JIT
    /// keeps alive. `(interp, frame, reg, ty, out) -> ok`.
    #[strum(serialize = "xur_jit_check_param")]
    CheckParam,
    /// A collection literal (`coll` selects list / tuple / map) built from `n`
    /// item cells into owned-heap spill slot `*slot` (bit `bit` of `*mask` set).
    /// For a map the cells are interleaved keys and values. A map with a bad key
    /// raises. `(interp, coll, args, kinds, n, slot, mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_build_collection")]
    BuildCollection,
    /// A list literal where `[elem]` is written, built from `n` item cells
    /// into owned-heap spill slot `*slot` (bit `bit` of `*mask` set), each item
    /// checked (and an integer retyped) as the interpreter does; a mismatch
    /// raises. `elem` is a `*const RtType` the JIT keeps alive.
    /// `(interp, elem, args, kinds, n, slot, mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_build_typed_list")]
    BuildTypedList,
    /// A field assignment `base.field = value`. `sym` is the field's `Symbol`
    /// id; `base` is a borrowed `*const Value`; `value` is one marshalled
    /// cell. The updated struct lands in owned-heap spill slot `*slot` (bit
    /// `bit` of `*mask` set). When `slot` is `base` (an assignment to a
    /// local's field) the struct is changed where it is, copied first only if
    /// something else shares it; otherwise a changed copy is stored and
    /// `base` is left as it was. `field_slot` is the assignment's
    /// `xur_bytecode::FieldSlot`, its cache of where the field is. A
    /// no-such-field error raises.
    /// `(interp, sym, base, val_args, val_kinds, slot, mask, bit, field_slot, out)`.
    #[strum(serialize = "xur_jit_set_field")]
    SetField,
    /// Builds the value of a string literal into spill slot `*slot` (dropping
    /// any live prior value) and sets bit `bit` of `*mask`. `literal` points
    /// at the `Arc<str>` of the literal in the function being run, which the
    /// value shares. `(slot, mask, bit, literal)`.
    #[strum(serialize = "xur_jit_new_str")]
    NewStr,
    /// Builds an owned `Value::bytes` by copying `len` bytes from `*src` (the
    /// bytes of the literal in the function being run) into spill slot
    /// `*slot` (dropping any live prior value) and sets bit `bit` of `*mask`.
    /// `(slot, mask, bit, src, len)`.
    #[strum(serialize = "xur_jit_new_bytes")]
    NewBytes,
    /// Builds an owned scalar `Value` from a literal whose register is a heap
    /// value (a literal compared with or stored beside an untyped value) into
    /// spill slot `*slot` (dropping any live prior value) and sets bit `bit` of
    /// `*mask`. `kind` is a [`ScalarConst`]; `bits` is the literal (an `f64`'s
    /// bit pattern for a float). `(slot, mask, bit, kind, bits)`.
    #[strum(serialize = "xur_jit_new_scalar")]
    NewScalar,
    /// Builds an owned `Value::closure` for `closures[idx]` of the function at
    /// `owner` (a `*const Function` the JIT keeps alive as long as its code),
    /// capturing the `n` marshalled values, into spill slot `*slot` (dropping
    /// any live prior value) and setting bit `bit` of `*mask`. The closure's
    /// type arguments are empty — the JIT only compiles non-generic functions.
    /// `(owner, idx, cap_args, cap_kinds, n, slot, mask, bit)`.
    #[strum(serialize = "xur_jit_closure")]
    Closure,
    /// Builds an owned `Value::range` (a slice bound, not a folded loop range)
    /// into spill slot `*slot` (dropping any live prior value) and sets bit
    /// `bit` of `*mask`. A bound is present when its `has_*` flag is non-zero.
    /// The bounds are native i64, so this is infallible.
    /// `(start, has_start, end, has_end, inclusive, slot, mask, bit)`.
    #[strum(serialize = "xur_jit_build_range")]
    BuildRange,
    /// A dynamic call `callee(args)` with a native result. The callee is the
    /// first marshalled cell, the arguments follow; the VM's `call_value`
    /// dispatches (closure/fn/ctor/native). Result and raise as [`Helper::MethodCall`].
    /// `(interp, args, kinds, n, result, result_kind, out)`.
    #[strum(serialize = "xur_jit_call_dynamic")]
    CallDynamic,
    /// Like [`Helper::CallDynamic`] but the result is an owned heap value, moved into
    /// spill slot `*slot` (bit `bit` of `*mask` set), as [`Helper::MethodCallHeap`].
    /// `(interp, args, kinds, n, slot, mask, bit, out)`.
    #[strum(serialize = "xur_jit_call_dynamic_heap")]
    CallDynamicHeap,
    /// Like [`Helper::Call`] but the result is an owned heap value, moved into spill
    /// slot `*slot` (bit `bit` of `*mask` set). `(interp, def, args, n, kinds,
    /// slot, mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_call_heap")]
    CallHeap,
    /// Finishes a direct call to a compiled function returning a heap value,
    /// which wrote its `RunResult<Value>` into `*result`: moves an `Ok` value
    /// into spill slot `*slot` (bit `bit` of `*mask` set), or an `Err` into
    /// `*out`. `(result, slot, mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_take_call_result")]
    TakeCallResult,
    /// Starts iterating a collection (a non-range `for` loop): builds a
    /// `Value::iterator` from `*iterable` into spill slot `*slot` (bit `bit` of
    /// `*mask` set). Fallible — iterating a non-iterable raises.
    /// `(iterable, slot, mask, bit, out)`.
    #[strum(serialize = "xur_jit_iter_start")]
    IterStart,
    /// Advances an iterator for a native-typed item: returns 1 and writes the
    /// item's bits to `*result` (per `result_kind`) if there is a next value, 0
    /// if the iterator is exhausted, and 2 with the error in `*out` if the
    /// item is not of that kind. `(iter, result, result_kind, out)`.
    #[strum(serialize = "xur_jit_iter_next")]
    IterNext,
    /// Like [`Helper::IterNext`] but the item is an owned heap value: on a next value it
    /// is stored into spill slot `*slot` (bit `bit` of `*mask` set) and returns
    /// 1, else returns 0 leaving the slot untouched; 2 with the error in
    /// `*out` if advancing failed. `(iter, slot, mask, bit, out)`.
    #[strum(serialize = "xur_jit_iter_next_heap")]
    IterNextHeap,
    /// Clones the `Value` at `*src` into owned spill slot `*slot` (dropping any
    /// live prior value) and sets bit `bit` of `*mask`. Lowers a `Copy` of a
    /// heap register, so each owned register holds an independent value (no
    /// aliasing). `(slot, mask, bit, src)`.
    #[strum(serialize = "xur_jit_clone_slot")]
    CloneSlot,
    /// Stores a closure's assigned captures back into the frame it was called
    /// with, on each exit: register `regs[i]` of `*frame` becomes the value
    /// rebuilt from trampoline cell `i`. `(frame, regs, cells, kinds, n)`.
    #[strum(serialize = "xur_jit_store_captures")]
    StoreCaptures,
    /// Drops every live owned-heap spill slot and clears the mask, on a
    /// function exit path (return / raise). `slots` is how many slots the
    /// function has: the mask is one `u64` for each 64 of them, slot `i`
    /// being bit `i % 64` of word `i / 64`. `(spill_base, mask, slots)`.
    #[strum(serialize = "xur_jit_drop_values")]
    DropValues,
    /// Builds an owned ADT value `ctor(fields…)` (a `DefId` constructor) from
    /// `n` marshalled field cells into spill slot `*slot` (bit `bit` of `*mask`
    /// set). Infallible (`Value::adt` never fails), so no `out`/ok.
    /// `(ctor, args, kinds, n, slot, mask, bit)`.
    #[strum(serialize = "xur_jit_build_adt")]
    BuildAdt,
    /// Builds an owned anonymous record `@{…}` from `n` field-name `Symbol` ids
    /// (`names`) parallel to `n` marshalled value cells, into spill slot `*slot`
    /// (bit `bit` of `*mask` set). Infallible. `(names, args, kinds, n, slot,
    /// mask, bit)`.
    #[strum(serialize = "xur_jit_build_record_lit")]
    BuildRecordLit,
    /// Builds an owned record of the native type `ty` (a `NativeTypeId`), of its
    /// `variant` (a `Symbol` id) when `has_variant` != 0, checking the fields
    /// against the Rust type's shape. When `named` (non-null `names`) the `n`
    /// cells are paired with the `names` `Symbol` ids; otherwise they are
    /// positional. Stored into spill slot `*slot` (bit `bit` of `*mask` set); a
    /// shape mismatch raises. `(interp, ty, variant, has_variant, names, args,
    /// kinds, n, slot, mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_build_record")]
    BuildRecord,
    /// Positional projection `value.index` (a destructuring bind): element
    /// `index` of a tuple, ADT variant or list, with a *native* result. `value`
    /// is a borrowed `*const Value`; raises "no field {index}" out of range.
    /// `(interp, value, index, result, result_kind, out) -> ok`.
    #[strum(serialize = "xur_jit_project")]
    Project,
    /// Like [`Project`](Self::Project) but for an *owned heap* element (a
    /// tuple/variant/list field that is itself a string/struct/…): the owned
    /// clone is stored into spill slot `*slot` (bit `bit` of `*mask` set), as in
    /// [`FieldHeap`](Self::FieldHeap). `(interp, value, index, slot, mask, bit,
    /// out) -> ok`.
    #[strum(serialize = "xur_jit_project_heap")]
    ProjectHeap,
    /// Pattern-match predicate: whether `*value` is an ADT of constructor
    /// `ctor` (a `DefId`). Infallible — returns the 0/1 result directly.
    /// `(interp, value, ctor) -> is`.
    #[strum(serialize = "xur_jit_is_ctor")]
    IsCtor,
    /// Pattern-match predicate: whether `*value` is a tuple of `len` elements
    /// (unit is the 0-tuple). `(interp, value, len) -> is`.
    #[strum(serialize = "xur_jit_is_tuple")]
    IsTuple,
    /// Pattern-match predicate: whether `*value` is a list of `len` elements,
    /// or at least `len` when `at_least` != 0. `(interp, value, len,
    /// at_least) -> is`.
    #[strum(serialize = "xur_jit_is_list")]
    IsList,
    /// Pattern-match predicate: whether `*value` is a record of `ty`
    /// (a `NativeTypeId`), and of `variant` (a `Symbol` id) when `has_variant`
    /// != 0. `(interp, value, ty, variant, has_variant) -> is`.
    #[strum(serialize = "xur_jit_is_record")]
    IsRecord,
    /// Pattern-match predicate: whether `*value` is a record with exactly `len`
    /// fields. `(interp, value, len) -> is`.
    #[strum(serialize = "xur_jit_record_arity")]
    RecordArity,
    /// The address a value holds if it is a pointer to the struct `def`, or 0
    /// if it is anything else. `(value, def) -> address`.
    #[strum(serialize = "xur_jit_pointer_to")]
    PointerTo,
    /// Records a `?` early-return at the source span `[start, end)` in the
    /// current frame, so a JIT-propagated error carries the same `?`-location
    /// trace as the interpreter (via `Interp::record_try`). Only meaningful when
    /// tracing is on. `(interp, start, end)`.
    #[strum(serialize = "xur_jit_record_try")]
    RecordTry,
    /// The `?` test (`Interp::is_try_unwrap`) with a *native* unwrapped inner:
    /// writes the 0/1 "unwrap" flag to `*bool_out` and, when it holds, the inner
    /// value's bits to `*inner_out` per `inner_kind`. Raises when `?` is applied
    /// to a non-`#[try]` value. On a false flag `*inner_out` is left untouched
    /// (the JIT never reads it on that branch). `(interp, value, bool_out,
    /// inner_out, inner_kind, out) -> ok`.
    #[strum(serialize = "xur_jit_is_try_unwrap")]
    IsTryUnwrap,
    /// Like [`IsTryUnwrap`](Self::IsTryUnwrap) but for an *owned heap* inner:
    /// when the flag holds, the inner is stored into spill slot `*slot` (bit
    /// `bit` of `*mask` set); on a false flag the slot's bit stays clear.
    /// `(interp, value, bool_out, slot, mask, bit, out) -> ok`.
    #[strum(serialize = "xur_jit_is_try_unwrap_heap")]
    IsTryUnwrapHeap,
    /// A number or bool field of a struct, where the instruction's `FieldSlot`
    /// has its place. Answers 0, having done nothing, for anything else: the
    /// caller then uses [`Field`](Self::Field). `kind` is the [`CellKind`] to
    /// read it as. `(base, field_slot, result, kind) -> done`.
    #[strum(serialize = "xur_jit_read_field")]
    ReadField,
    /// Sets a number or bool field of a struct no other value shares, `base`
    /// being the register's own slot. `bits` is a cell of `kind`. Answers 0
    /// as [`ReadField`](Self::ReadField) does, for
    /// [`SetField`](Self::SetField). `(interp, base, field_slot, bits, kind)
    /// -> done`.
    #[strum(serialize = "xur_jit_write_field")]
    WriteField,
    /// A number or bool item of a list, as [`ReadField`](Self::ReadField)
    /// reads a field; [`Index`](Self::Index) reads the rest.
    /// `(base, index, result, kind) -> done`.
    #[strum(serialize = "xur_jit_read_item")]
    ReadItem,
    /// Sets a number or bool item of a list that has a type, as
    /// [`WriteField`](Self::WriteField) sets a field;
    /// [`SetIndex`](Self::SetIndex) does the rest.
    /// `(base, index, bits, kind) -> done`.
    #[strum(serialize = "xur_jit_write_item")]
    WriteItem,
    /// Adds a number or bool to the end of a list that has a type. Answers 0
    /// as [`WriteItem`](Self::WriteItem) does, for
    /// [`MethodCall`](Self::MethodCall), as it also does if a list's method
    /// `sym` isn't the one that does this. `(interp, base, sym, bits, kind) ->
    /// done`.
    #[strum(serialize = "xur_jit_push_item")]
    PushItem,
    /// Rounds half away from zero (`f64::round`). `(x) -> x`.
    #[strum(serialize = "xur_jit_fround")]
    Fround,
    /// The float remainder `a % b`. `(a, b) -> r`.
    #[strum(serialize = "xur_jit_frem")]
    Frem,
    /// Enters a compiled activation (depth guard). `(interp, err_out) -> ok`.
    #[strum(serialize = "xur_jit_enter")]
    Enter,
    /// Leaves a compiled activation. `(interp)`.
    #[strum(serialize = "xur_jit_exit")]
    Exit,
}

impl Helper {
    /// The symbol name the VM registers this helper under (the `#[strum]`
    /// serialization above).
    pub fn name(self) -> &'static str {
        self.into()
    }

    /// The helper's parameter types, in order.
    pub fn params(self) -> &'static [AbiTy] {
        use AbiTy::*;
        match self {
            Helper::RegI64 | Helper::RegF64 | Helper::RegValuePtr => &[Ptr, I32],
            Helper::ReturnInt => &[Ptr, I64, I32],
            Helper::ReturnFloat => &[Ptr, F64],
            Helper::ReturnUntypedInt => &[Ptr, I64],
            Helper::ReturnF32 => &[Ptr, F32],
            Helper::ReturnBool => &[Ptr, I64],
            Helper::ReturnUnit => &[Ptr],
            Helper::ReturnValue => &[Ptr, Ptr],
            Helper::Raise => &[Ptr, Ptr, I32, I64, I32],
            Helper::ErrorAt => &[Ptr, I64, I64],
            Helper::InterruptFlag => &[Ptr],
            Helper::Interrupted => &[Ptr],
            Helper::RaiseCast => &[Ptr, Ptr, I32, I64, I8],
            Helper::Call => &[Ptr, I32, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::MethodCall => &[Ptr, I32, Ptr, Ptr, I32, Ptr, I32, Ptr],
            Helper::MethodCallHeap => &[Ptr, I32, Ptr, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::CallDynamic => &[Ptr, Ptr, Ptr, I32, Ptr, I32, Ptr],
            Helper::CallDynamicHeap => &[Ptr, Ptr, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::CallHeap => &[Ptr, I32, Ptr, I32, Ptr, Ptr, Ptr, I32, Ptr],
            Helper::TakeCallResult => &[Ptr, Ptr, Ptr, I32, Ptr],
            Helper::IterStart => &[Ptr, Ptr, Ptr, I32, Ptr],
            Helper::IterNext => &[Ptr, Ptr, I32, Ptr],
            Helper::IterNextHeap => &[Ptr, Ptr, Ptr, I32, Ptr],
            Helper::Binary => &[Ptr, I32, Ptr, Ptr, Ptr, I32, Ptr],
            Helper::BinaryHeap => &[Ptr, I32, Ptr, Ptr, Ptr, Ptr, I32, Ptr],
            Helper::Field => &[Ptr, I32, Ptr, Ptr, I32, Ptr, Ptr],
            Helper::FieldHeap => &[Ptr, I32, Ptr, Ptr, Ptr, I32, Ptr, Ptr],
            Helper::Def => &[Ptr, I32, I32, Ptr, I32, Ptr],
            Helper::DefHeap => &[Ptr, I32, I32, Ptr, Ptr, I32, Ptr],
            Helper::Index => &[Ptr, Ptr, I32, Ptr, I32, Ptr],
            Helper::IndexHeap => &[Ptr, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::SetIndex => &[Ptr, Ptr, Ptr, I32, Ptr],
            Helper::CheckType => &[Ptr, Ptr, Ptr, Ptr],
            Helper::CheckSlot => &[Ptr, Ptr, Ptr, Ptr, I32, Ptr],
            Helper::AssignSlot => &[Ptr, Ptr, Ptr, I32, Ptr, I32, Ptr],
            Helper::CheckParam => &[Ptr, Ptr, I32, Ptr, Ptr],
            Helper::BuildCollection => &[Ptr, I32, Ptr, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::BuildTypedList => &[Ptr, Ptr, Ptr, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::SetField => &[Ptr, I32, Ptr, Ptr, Ptr, Ptr, Ptr, I32, Ptr, Ptr],
            Helper::NewStr => &[Ptr, Ptr, I32, Ptr],
            Helper::NewBytes => &[Ptr, Ptr, I32, Ptr, I32],
            Helper::NewScalar => &[Ptr, Ptr, I32, I32, I64],
            Helper::Closure => &[Ptr, I32, Ptr, Ptr, I32, Ptr, Ptr, I32],
            Helper::BuildRange => &[I64, I32, I64, I32, I32, Ptr, Ptr, I32],
            Helper::CloneSlot => &[Ptr, Ptr, I32, Ptr],
            Helper::StoreCaptures => &[Ptr, Ptr, Ptr, Ptr, I32],
            Helper::DropValues => &[Ptr, Ptr, I32],
            Helper::BuildAdt => &[I32, Ptr, Ptr, I32, Ptr, Ptr, I32],
            Helper::BuildRecordLit => &[Ptr, Ptr, Ptr, I32, Ptr, Ptr, I32],
            Helper::BuildRecord => &[Ptr, I32, I32, I8, Ptr, Ptr, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::RecordTry => &[Ptr, I64, I64],
            Helper::IsTryUnwrap => &[Ptr, Ptr, Ptr, Ptr, I32, Ptr],
            Helper::IsTryUnwrapHeap => &[Ptr, Ptr, Ptr, Ptr, Ptr, I32, Ptr],
            Helper::Project => &[Ptr, Ptr, I32, Ptr, I32, Ptr],
            Helper::ProjectHeap => &[Ptr, Ptr, I32, Ptr, Ptr, I32, Ptr],
            Helper::IsCtor => &[Ptr, Ptr, I32],
            Helper::IsTuple => &[Ptr, Ptr, I32],
            Helper::IsList => &[Ptr, Ptr, I32, I8],
            Helper::IsRecord => &[Ptr, Ptr, I32, I32, I8],
            Helper::RecordArity => &[Ptr, Ptr, I32],
            Helper::PointerTo => &[Ptr, I32],
            Helper::ReadField => &[Ptr, Ptr, Ptr, I32],
            Helper::WriteField => &[Ptr, Ptr, Ptr, I64, I32],
            Helper::ReadItem => &[Ptr, I64, Ptr, I32],
            Helper::WriteItem => &[Ptr, I64, I64, I32],
            Helper::PushItem => &[Ptr, Ptr, I32, I64, I32],
            Helper::Fround => &[F64],
            Helper::Frem => &[F64, F64],
            Helper::Enter => &[Ptr, Ptr],
            Helper::Exit => &[Ptr],
        }
    }

    /// The helper's return type, if it returns a value.
    pub fn ret(self) -> Option<AbiTy> {
        match self {
            Helper::RegI64 | Helper::PointerTo => Some(AbiTy::I64),
            Helper::RegF64 | Helper::Fround | Helper::Frem => Some(AbiTy::F64),
            Helper::RegValuePtr | Helper::InterruptFlag => Some(AbiTy::Ptr),
            Helper::Call
            | Helper::MethodCall
            | Helper::MethodCallHeap
            | Helper::CallDynamic
            | Helper::CallDynamicHeap
            | Helper::CallHeap
            | Helper::TakeCallResult
            | Helper::IterStart
            | Helper::IterNext
            | Helper::IterNextHeap
            | Helper::Binary
            | Helper::BinaryHeap
            | Helper::Field
            | Helper::FieldHeap
            | Helper::Def
            | Helper::DefHeap
            | Helper::Index
            | Helper::IndexHeap
            | Helper::SetIndex
            | Helper::CheckType
            | Helper::CheckSlot
            | Helper::AssignSlot
            | Helper::CheckParam
            | Helper::BuildCollection
            | Helper::BuildTypedList
            | Helper::SetField
            | Helper::BuildRecord
            | Helper::Project
            | Helper::ProjectHeap
            | Helper::IsCtor
            | Helper::IsTuple
            | Helper::IsList
            | Helper::IsRecord
            | Helper::RecordArity
            | Helper::IsTryUnwrap
            | Helper::IsTryUnwrapHeap
            | Helper::ReadField
            | Helper::WriteField
            | Helper::ReadItem
            | Helper::WriteItem
            | Helper::PushItem
            | Helper::Enter => Some(AbiTy::I8),
            Helper::ReturnInt
            | Helper::ReturnFloat
            | Helper::ReturnUntypedInt
            | Helper::ReturnF32
            | Helper::ReturnBool
            | Helper::ReturnUnit
            | Helper::ReturnValue
            | Helper::Raise
            | Helper::ErrorAt
            | Helper::Interrupted
            | Helper::RaiseCast
            | Helper::NewStr
            | Helper::NewBytes
            | Helper::NewScalar
            | Helper::Closure
            | Helper::BuildAdt
            | Helper::BuildRecordLit
            | Helper::RecordTry
            | Helper::BuildRange
            | Helper::CloneSlot
            | Helper::StoreCaptures
            | Helper::DropValues
            | Helper::Exit => None,
        }
    }
}

/// Which scalar a [`Helper::NewScalar`] call builds: the `kind` argument the JIT
/// passes and the VM decodes, so both sides agree on the numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ScalarConst {
    Unit = 0,
    Bool = 1,
    Int = 2,
    Float = 3,
}

impl ScalarConst {
    /// Decodes a `kind` argument; `None` for a number no [`ScalarConst`] has.
    pub fn from_u32(kind: u32) -> Option<ScalarConst> {
        match kind {
            0 => Some(ScalarConst::Unit),
            1 => Some(ScalarConst::Bool),
            2 => Some(ScalarConst::Int),
            3 => Some(ScalarConst::Float),
            _ => None,
        }
    }
}

/// What a 64-bit cell passed between compiled code and a helper holds: the
/// kind of each marshalled argument, and the kind a helper is asked to write
/// its result as. Crosses the helper ABI as its discriminant.
#[derive(Clone, Copy, PartialEq, Eq, Debug, strum::FromRepr)]
#[repr(u32)]
pub enum CellKind {
    /// An integer of this type, extended to 64 bits by its signedness.
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    /// The bits of the float widened to `f64`.
    F32,
    /// The bits of the float.
    F64,
    /// 0 or 1.
    Bool,
    /// A `*const Value` borrowed from the compiled function's frame.
    Heap,
    /// Nothing: the cell is not read.
    Unit,
    /// An integer literal that has no type yet (`IntValue::Untyped` in the
    /// VM), as its `i64` bits.
    UntypedInt,
    /// An integer of this type. Compiled code computes with one as with an
    /// `i64` or a `u64`, and only passes it on as what it is.
    Isize,
    Usize,
}

impl CellKind {
    /// The kind of a cell that holds an integer of type `kind`.
    pub fn of_int(kind: IntKind) -> Self {
        match kind {
            IntKind::I8 => Self::I8,
            IntKind::I16 => Self::I16,
            IntKind::I32 => Self::I32,
            IntKind::I64 => Self::I64,
            IntKind::Isize => Self::Isize,
            IntKind::U8 => Self::U8,
            IntKind::U16 => Self::U16,
            IntKind::U32 => Self::U32,
            IntKind::U64 => Self::U64,
            IntKind::Usize => Self::Usize,
        }
    }
}

/// What a helper is asked to write its result as: the `result_kind` it takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ResultKind {
    /// How the result cell holds the value.
    pub cell: CellKind,
    /// The integer type the program declares the result as. The helper
    /// converts an integer of another type to it, as the interpreter does at
    /// the declaration, and raises when it is out of range. The result cell
    /// is then followed by two more, the start and end of the declaration in
    /// the source, where such an error happened.
    ///
    /// Without one, a value of another type than the cell's is an error.
    pub declared: Option<IntKind>,
}

impl ResultKind {
    /// The number that crosses the ABI.
    pub fn to_abi(self) -> u32 {
        let declared = self.declared.map_or(0, |kind| kind as u32 + 1);
        self.cell as u32 | (declared << 8)
    }

    /// The kind [`to_abi`](Self::to_abi) gave `number` for, or `None` when
    /// it is no kind's.
    pub fn from_abi(number: u32) -> Option<Self> {
        let declared = match number >> 8 {
            0 => None,
            kind => Some(IntKind::from_repr(kind - 1)?),
        };
        Some(Self {
            cell: CellKind::from_repr(number & 0xff)?,
            declared,
        })
    }
}
