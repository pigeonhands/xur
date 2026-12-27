//! The dispatch loop: running a function's blocks and executing each
//! instruction.

use super::*;
use crate::ctor_facts::TryRole;
use crate::method_cache::Callee;
use xur_resolve::NativeTypeId;

/// The error for a `match` none of whose arms matched.
pub(super) fn no_pattern_matched() -> RuntimeError {
    RuntimeError::of_kind(RuntimeErrorKind::NoMatch, "no pattern matched the value")
}

/// The error for a range bound that a range cannot hold.
pub(super) fn range_bound_too_large(bound: xur_runtime::IntValue) -> RuntimeError {
    RuntimeError::new(format!("{bound} does not fit in a range bound"))
}

/// The error for running code the program says is never reached.
pub(super) fn reached_unreachable() -> RuntimeError {
    RuntimeError::new("reached code that should be unreachable")
}

/// Whether no instruction of `function` reads `reg`, and nothing else does
/// when it returns, as with a closure's captured variables.
fn is_never_read(function: &Function, reg: Reg) -> bool {
    reg.0 >= function.captures
        && function.blocks.iter().all(|block| {
            !block.term.operands().contains(&reg)
                && block
                    .insts
                    .iter()
                    .all(|inst| !inst.kind.operands().contains(&reg))
        })
}

impl Interp<'_> {
    pub(super) fn run_frame(&mut self, frame: &mut Frame<'_>) -> RunResult<Value> {
        let function = frame.function;
        let mut index = 0;
        let mut block = &function.blocks[0];
        loop {
            self.charge_instructions(block.insts.len() + 1)
                .map_err(|error| error.at(block.term_span))?;
            for inst in &block.insts {
                self.exec(frame, &inst.kind, inst.span)
                    .map_err(|error| error.at(inst.span))?;
            }
            let span = block.term_span;
            #[cfg_attr(not(feature = "jit"), expect(unused_mut))]
            let mut next = match &block.term {
                Terminator::Goto(target) => *target,
                Terminator::Branch {
                    cond,
                    then,
                    otherwise,
                } => match frame.get(*cond) {
                    Value::Bool(true) => *then,
                    Value::Bool(false) => *otherwise,
                    other => {
                        let message = format!("expected a bool condition, found {}", other.kind());
                        return Err(RuntimeError::of_kind(RuntimeErrorKind::Type, message).at(span));
                    }
                },
                Terminator::BranchCmp {
                    lhs,
                    op,
                    rhs,
                    then,
                    otherwise,
                } => {
                    // The comparison, evaluated inline, without a boolean
                    // register. Reuses `binary` so the result (and a float
                    // NaN-compare raise) matches the general path exactly.
                    let result = self
                        .binary(*op, frame.get(*lhs), frame.get(*rhs))
                        .map_err(|error| error.at(span))?;
                    match result {
                        Value::Bool(true) => *then,
                        Value::Bool(false) => *otherwise,
                        other => {
                            let message =
                                format!("expected a bool condition, found {}", other.kind());
                            return Err(
                                RuntimeError::of_kind(RuntimeErrorKind::Type, message).at(span)
                            );
                        }
                    }
                }
                Terminator::Return(value) => return Ok(frame.take_returned(*value)),
                Terminator::TryReturn(value) => {
                    self.record_try(span);
                    return Ok(frame.take_returned(*value));
                }
                Terminator::Next {
                    iter,
                    item,
                    body,
                    done,
                } => {
                    let Value::Iterator(iter) = frame.get(*iter) else {
                        unreachable!("`next` is only used on iterators")
                    };
                    match iter.next().map_err(|error| error.at(span))? {
                        Some(value) => {
                            frame.set(*item, value);
                            *body
                        }
                        None => *done,
                    }
                }
                Terminator::NoMatch => return Err(no_pattern_matched().at(span)),
                Terminator::Unreachable => return Err(reached_unreachable().at(span)),
            };
            // A jump backwards is a loop going round: the place a program
            // that never calls anything can still be stopped.
            if next.0 <= index {
                self.poll_interrupt().map_err(|error| error.at(span))?;
                #[cfg(feature = "jit")]
                {
                    // Loops make a function hot too, and a hot loop may go on
                    // in compiled code until it is left (see `loop_jit`).
                    self.loop_rounds_left -= 1;
                    if self.loop_rounds_left == 0
                        && let Some(exit) = self.loop_rounds_counted(frame, next)?
                    {
                        next = exit;
                    }
                }
            }
            index = next.0;
            block = &function.blocks[next.0 as usize];
        }
    }

    fn exec(&mut self, frame: &mut Frame<'_>, inst: &InstKind, span: Span) -> RunResult<()> {
        match inst {
            InstKind::Const { dst, value } => {
                let value = match value {
                    Constant::Unit => Value::Unit,
                    Constant::Bool(b) => Value::Bool(*b),
                    Constant::Int(i) => Value::untyped_int(*i),
                    Constant::UInt(i) => Value::Int(xur_runtime::IntValue::U64(*i)),
                    Constant::Float(f) => Value::float(*f),
                    Constant::Str(s) => Value::str_shared(Arc::clone(s)),
                    // Each evaluation makes a new buffer, so changing one
                    // doesn't change the literal.
                    Constant::Bytes(bytes) => Value::bytes(bytes.to_vec()),
                };
                frame.set(*dst, value);
            }
            InstKind::Copy { dst, src } => {
                let value = frame.get(*src).clone();
                frame.set(*dst, value);
            }
            InstKind::AssignBinary { dst, op, lhs, rhs } => {
                let value = self.binary(*op, frame.get(*lhs), frame.get(*rhs))?;
                // Integers of one type are what nearly every loop adds up.
                let value = match (frame.get(*dst), &value) {
                    (Value::Int(held), Value::Int(int))
                        if std::mem::discriminant(held) == std::mem::discriminant(int) =>
                    {
                        value
                    }
                    (held, _) => self.keep_type(held, value, false)?,
                };
                frame.set(*dst, value);
            }
            InstKind::Assign {
                dst,
                src,
                may_be_unset,
            } => {
                let value = frame.get(*src).clone();
                let value = self.keep_type(frame.get(*dst), value, *may_be_unset)?;
                frame.set(*dst, value);
            }
            InstKind::Binary { dst, op, lhs, rhs } => {
                let value = self.binary(*op, frame.get(*lhs), frame.get(*rhs))?;
                frame.set(*dst, value);
            }
            InstKind::CallStatic {
                dst,
                def,
                args,
                type_args,
            } => {
                // Fused `Def`+`Call`: the callee is a known `DefId`, so no
                // function value is materialised. Dispatch is identical (via
                // `maybe_decorated` + `call_value`) so decorators and generic
                // type-args behave exactly as the general call.
                let callee = self.maybe_decorated(*def)?;
                // An undecorated, non-turbofish call: arguments go straight
                // from this frame into the callee's registers.
                let value = if type_args.is_empty()
                    && matches!(callee, Value::Fn(fn_def) if fn_def == *def)
                {
                    self.call_fn_from_frame(*def, frame, args)?
                } else {
                    let args = frame.values(args);
                    let type_args = resolve_type_args(frame, type_args);
                    self.call_static_values(*def, &args, type_args, span)?
                };
                frame.set(*dst, value);
            }
            InstKind::Field {
                dst,
                base,
                field,
                slot,
            } => {
                // A struct of the type this instruction last met: index
                // straight in. Anything else looks the name up.
                let value = match frame.get(*base) {
                    Value::Adt(adt)
                        if let Some(value) = slot
                            .index_for(adt.ctor)
                            .and_then(|index| adt.fields.get(index)) =>
                    {
                        value.clone()
                    }
                    base => self.field_filling(base, *field, slot)?,
                };
                frame.set(*dst, value);
            }
            InstKind::SetField {
                dst,
                base,
                field,
                value,
                slot,
            } => {
                let new = frame.get(*value).clone();
                if dst == base {
                    // Assigning to a local's field (lowering guarantees dst ==
                    // base here): mutate the struct in place.
                    self.set_field_in_place(frame, *base, *field, slot, new)?;
                } else {
                    let updated = self.set_field(frame.get(*base), *field, new)?;
                    frame.set(*dst, updated);
                }
            }
            // Every call checks its parameters and its result, so the
            // already-exact int case is handled here, without leaving the hot
            // loop. Everything else (retagging, coercion, errors) is cold.
            InstKind::CheckType {
                value,
                ty,
                coerce: false,
            } if crate::types::is_exact_number(frame.get(*value), ty) => {}
            // A variable that has only met literals, such as most loop counters,
            // is untyped: an `i64` parameter it is passed to gives it a type,
            // which any literal fits.
            InstKind::CheckType {
                value,
                ty: RtType::Prim(xur_bytecode::PrimTy::Int(xur_bytecode::IntKind::I64)),
                ..
            } if let Value::Int(xur_runtime::IntValue::Untyped(int)) = *frame.get(*value) => {
                frame.set(*value, Value::Int(xur_runtime::IntValue::I64(int)));
            }
            InstKind::Index { dst, base, index } => {
                let value = crate::ops::index(frame.get(*base), frame.get(*index))?;
                frame.set(*dst, value);
            }
            // An `f32` variable in a loop rounds what each pass assigns to it.
            InstKind::CheckType {
                value,
                ty: RtType::Prim(xur_bytecode::PrimTy::Float(kind)),
                ..
            } if let Value::Float(float) = frame.get(*value) => {
                let rounded = float.as_type(*kind);
                frame.set(*value, Value::Float(rounded));
            }
            // A `match` on an enum tests one constructor after another.
            InstKind::IsCtor { dst, value, ctor } => {
                let is = self.is_ctor(frame.get(*value), *ctor);
                frame.set(*dst, Value::Bool(is));
            }
            InstKind::Project { dst, value, index } => {
                let element = self.project(frame.get(*value), *index)?;
                frame.set(*dst, element);
            }
            _ => return self.exec_cold(frame, inst, span),
        }
        Ok(())
    }

    /// The cold instruction handlers — every kind the hot inner loops don't
    /// touch. Kept out-of-line (`#[cold]`/`#[inline(never)]`) so the hot `exec`
    /// (and the `run_frame` loop it inlines into) stays a tight dispatch over
    /// the few hot kinds instead of a ~300-line match that bloats the loop.
    #[cold]
    #[inline(never)]
    fn exec_cold(&mut self, frame: &mut Frame<'_>, inst: &InstKind, span: Span) -> RunResult<()> {
        match inst {
            InstKind::Def { dst, def } => {
                let value = self.def_value(*def)?;
                frame.set(*dst, value);
            }
            InstKind::Unary { dst, op, src } => {
                let operand = frame.get(*src);
                let coerced = self.coerce_repr(operand);
                let value = crate::ops::unary(*op, coerced.as_ref().unwrap_or(operand))?;
                frame.set(*dst, value);
            }
            InstKind::Call {
                dst,
                callee,
                args,
                type_args,
            } => {
                let callee = frame.get(*callee).clone();
                let args = frame.values(args);
                let type_args = resolve_type_args(frame, type_args);
                self.thread_started_at = None;
                let value = self.call_value(&callee, &args, type_args, span)?;
                // The handle of a thread nothing will join is let go of at
                // once, and not when the function returns (`main` may never
                // do so): the thread's error is reported from then on.
                if self.thread_started_at == Some(self.depth) && is_never_read(frame.function, *dst)
                {
                    frame.set(*dst, Value::Unit);
                } else {
                    frame.set(*dst, value);
                }
            }
            InstKind::TyParamCall {
                dst,
                type_param,
                method,
                args,
            } => {
                let type_arg = frame.type_args.get(*type_param as usize);
                let args = frame.values(args);
                let value = if type_arg.is_some_and(|t| t.is_record()) {
                    if method.as_str() == "new" {
                        Value::record(Record::new(Vec::new()))
                    } else {
                        return Err(RuntimeError::new(format!(
                            "cannot call `{method}` on `@` (record mode only supports `new`)",
                        )));
                    }
                } else {
                    match type_arg.and_then(|t| t.def) {
                        Some(ty_def) => {
                            // The program is read only to find the callee:
                            // the call itself may import a module, which
                            // writes it.
                            let callee = {
                                let program = self.shared.program();
                                let resolutions = program.resolutions();
                                match resolutions.assoc_fn(ty_def, *method) {
                                    Some(Res::Def(DefKind::Fn, def)) => Value::Fn(def),
                                    Some(Res::Def(DefKind::NativeFn(id), _)) => Value::NativeFn(id),
                                    _ => {
                                        let ty_name = resolutions.def_path(ty_def);
                                        return Err(RuntimeError::new(format!(
                                            "no function `{method}` on `{ty_name}`",
                                        )));
                                    }
                                }
                            };
                            self.call_value(&callee, &args, Vec::new(), span)?
                        }
                        None => {
                            return Err(RuntimeError::new(format!(
                                "cannot call `{method}` on an unresolved type parameter",
                            )));
                        }
                    }
                };
                frame.set(*dst, value);
            }
            InstKind::MethodCall {
                dst,
                receiver,
                method,
                args,
                type_args,
            } => {
                // The callee depends only on the receiver's type, so it is
                // found first and the arguments go where it takes them: an
                // interpreted method's into its registers, a native's into a
                // stack window. A module's members are called by value.
                let callee = match frame.get(*receiver) {
                    Value::Module(_) => None,
                    value => Some(self.method_callee(value, *method, span)?),
                };
                let value = match callee {
                    Some(Callee::Fn(def)) if type_args.is_empty() => {
                        self.call_fn_from_registers(def, frame, *receiver, args)?
                    }
                    Some(Callee::Native(id)) => {
                        let type_args = resolve_type_args(frame, type_args);
                        self.call_native_from_registers(
                            id, frame, *receiver, args, type_args, span,
                        )?
                    }
                    Some(Callee::Fn(_)) | None => {
                        // The receiver followed by the arguments.
                        let mut full = Vec::with_capacity(1 + args.len());
                        full.push(frame.get(*receiver).clone());
                        full.extend(args.iter().map(|&reg| frame.get(reg).clone()));
                        let type_args = resolve_type_args(frame, type_args);
                        self.call_method_with_receiver(full, *method, type_args, span)?
                    }
                };
                frame.set(*dst, value);
            }
            InstKind::SetIndex { base, index, value } => {
                crate::ops::set_index(
                    self,
                    frame.get(*base),
                    frame.get(*index),
                    frame.get(*value).clone(),
                )?;
            }
            InstKind::Tuple { dst, items } => {
                let value = Value::tuple(frame.values(items));
                frame.set(*dst, value);
            }
            InstKind::List { dst, items, elem } => {
                let items = frame.values(items);
                let value = match elem {
                    LitElem::Items => Value::list_with(self.infer_elem(&items), items),
                    LitElem::Ints => Value::list(items),
                    LitElem::Written(elem) => self.typed_list(items, elem)?,
                };
                frame.set(*dst, value);
            }
            InstKind::Map { dst, entries } => {
                let regs = frame.values(entries);
                let pairs: Vec<(Value, Value)> = regs
                    .chunks(2)
                    .map(|chunk| (chunk[0].clone(), chunk[1].clone()))
                    .collect();
                frame.set(*dst, Value::map(pairs)?);
            }
            InstKind::Adt { dst, ctor, fields } => {
                let value = Value::adt(*ctor, frame.values(fields));
                frame.set(*dst, value);
            }
            InstKind::Range {
                dst,
                start,
                end,
                inclusive,
            } => {
                let bound = |reg: &Option<Reg>| -> RunResult<Option<i64>> {
                    match reg.map(|reg| frame.get(reg)) {
                        None => Ok(None),
                        Some(Value::Int(i)) => i
                            .to_i64()
                            .map(Some)
                            .ok_or_else(|| range_bound_too_large(*i)),
                        Some(other) => Err(RuntimeError::new(format!(
                            "range bounds must be integers, found {}",
                            other.kind()
                        ))),
                    }
                };
                let range = built_values::range_value(bound(start)?, bound(end)?, *inclusive);
                frame.set(*dst, range);
            }
            InstKind::Closure {
                dst,
                function,
                captures,
            } => {
                let closure = built_values::closure_value(
                    frame.function,
                    *function,
                    frame.values(captures),
                    frame.type_args.clone(),
                );
                frame.set(*dst, closure);
            }
            InstKind::RecordLit { dst, fields } => {
                let fields: Vec<_> = fields
                    .iter()
                    .map(|(name, reg)| (*name, frame.get(*reg).clone()))
                    .collect();
                frame.set(*dst, Value::record(Record::new(fields)));
            }
            InstKind::Record {
                dst,
                ty,
                variant,
                fields,
            } => {
                let fields = match fields {
                    RecordFields::Positional(regs) => RecordArgs::Positional(frame.values(regs)),
                    RecordFields::Named(fields) => RecordArgs::Named(
                        fields
                            .iter()
                            .map(|(name, reg)| (*name, frame.get(*reg).clone()))
                            .collect(),
                    ),
                };
                let record = self.build_record(*ty, *variant, fields)?;
                frame.set(*dst, record);
            }
            InstKind::IsRecord {
                dst,
                value,
                ty,
                variant,
            } => {
                let is = self.is_record(frame.get(*value), *ty, *variant);
                frame.set(*dst, Value::Bool(is));
            }
            InstKind::RecordArity { dst, value, len } => {
                let is = self.record_arity(frame.get(*value), *len);
                frame.set(*dst, Value::Bool(is));
            }
            InstKind::IsTuple { dst, value, len } => {
                let is = self.is_tuple(frame.get(*value), *len);
                frame.set(*dst, Value::Bool(is));
            }
            InstKind::IsList {
                dst,
                value,
                len,
                at_least,
            } => {
                let is = self.is_list(frame.get(*value), *len, *at_least);
                frame.set(*dst, Value::Bool(is));
            }
            InstKind::CheckType { value, ty, coerce } => {
                let result = if *coerce {
                    self.check_type(frame.get(*value), ty)?
                } else {
                    self.strict_check_type(frame.get(*value), ty)?
                };
                if let Some(coerced) = result {
                    frame.set(*value, coerced);
                }
            }
            InstKind::IterStart { dst, iterable } => {
                let iter = iterate(frame.get(*iterable))?;
                frame.set(*dst, Value::iterator(iter));
            }
            InstKind::TypeLiteral { dst, ty } => {
                frame.set(*dst, Value::ty(ty.clone()));
            }
            InstKind::IsTryUnwrap { dst, inner, value } => {
                let (is, unwrapped) = self.is_try_unwrap(frame.get(*value))?;
                frame.set(*dst, Value::Bool(is));
                if let Some(v) = unwrapped {
                    frame.set(*inner, v);
                }
            }
            InstKind::Deref { dst, ptr } => {
                let value = self.dereference(frame.get(*ptr))?;
                frame.set(*dst, value);
            }
            InstKind::Error { message } => return Err(RuntimeError::new(message.clone())),
            // The hot kinds are handled inline by `exec` and never delegate here.
            InstKind::Const { .. }
            | InstKind::Copy { .. }
            | InstKind::Assign { .. }
            | InstKind::AssignBinary { .. }
            | InstKind::Binary { .. }
            | InstKind::CallStatic { .. }
            | InstKind::Field { .. }
            | InstKind::SetField { .. }
            | InstKind::Index { .. }
            | InstKind::IsCtor { .. }
            | InstKind::Project { .. } => {
                unreachable!("hot instruction kinds are handled by `exec`")
            }
        }
        Ok(())
    }

    /// Whether `value` is an ADT built from constructor `ctor`. Shared by the
    /// interpreter's `IsCtor` and the JIT's trampoline.
    pub(crate) fn is_ctor(&self, value: &Value, ctor: DefId) -> bool {
        matches!(value, Value::Adt(adt) if adt.ctor == ctor)
    }

    /// Whether `value` is a tuple of `len` elements (unit is the 0-tuple).
    pub(crate) fn is_tuple(&self, value: &Value, len: u32) -> bool {
        match (value, len) {
            (Value::Unit, 0) => true,
            (Value::Tuple(items), n) => items.len() == n as usize,
            _ => false,
        }
    }

    /// Whether `value` is a list of exactly `len` elements, or at least `len`
    /// when `at_least`.
    pub(crate) fn is_list(&self, value: &Value, len: u32, at_least: bool) -> bool {
        match value {
            Value::List(list) => {
                let list = lock(list);
                if at_least {
                    list.len() >= len as usize
                } else {
                    list.len() == len as usize
                }
            }
            _ => false,
        }
    }

    /// Whether `value` is a record of `ty`, and of `variant` if given.
    pub(crate) fn is_record(
        &self,
        value: &Value,
        ty: NativeTypeId,
        variant: Option<Symbol>,
    ) -> bool {
        match value {
            Value::Record(record) => {
                record.ty == Some(ty) && (variant.is_none() || record.variant == variant)
            }
            Value::NativeEnum(ne) => {
                ne.object.ty == ty && (variant.is_none() || Some(ne.variant) == variant)
            }
            // A reflected struct held natively: no variant to match.
            Value::Native(object) => object.ty == ty && variant.is_none(),
            _ => false,
        }
    }

    /// Whether `value` is a record with exactly `len` fields.
    pub(crate) fn record_arity(&self, value: &Value, len: u32) -> bool {
        match value {
            Value::Record(record) => record.fields.len() == len as usize,
            Value::NativeEnum(ne) => ne.fields.len() == len as usize,
            // A reflected struct held natively: arity is its shape's field count.
            Value::Native(object) => self
                .shared
                .registry
                .record_ctor(object.ty, None)
                .is_some_and(|ctor| ctor.fields.len() == len as usize),
            _ => false,
        }
    }

    /// Element `index` of a tuple, ADT variant, or list — the positional
    /// projection a destructuring pattern uses. Raises "no field {index}" if
    /// `value` isn't one of those or the index is out of range. Shared by the
    /// interpreter's `Project` and the JIT trampoline.
    pub(crate) fn project(&self, value: &Value, index: u32) -> RunResult<Value> {
        let index = index as usize;
        let element = match value {
            Value::Tuple(items) => items.get(index).cloned(),
            Value::Adt(adt) => adt.fields.get(index).cloned(),
            Value::List(list) => lock(list).get(index).cloned(),
            _ => None,
        };
        element.ok_or_else(|| RuntimeError::new(format!("no field {index}")))
    }

    pub(crate) fn is_try_unwrap(&self, value: &Value) -> RunResult<(bool, Option<Value>)> {
        let Value::Adt(adt) = value else {
            return Err(RuntimeError::new(format!(
                "cannot apply `?` to {}",
                value.kind()
            )));
        };
        match &self.ctor_facts(adt.ctor).try_role {
            TryRole::Unwrap => {
                let inner = adt.fields.first().cloned().unwrap_or(Value::Unit);
                Ok((true, Some(inner)))
            }
            TryRole::Return => Ok((false, None)),
            TryRole::Invalid(reason) => Err(RuntimeError::new(reason.clone())),
        }
    }
}

/// An iterator over a list (a snapshot of it), a range or a string's
/// characters.
pub(super) fn iterate(value: &Value) -> RunResult<Arc<ValueIter>> {
    let iter = match value {
        Value::Iterator(iter) => return Ok(Arc::clone(iter)),
        // Read in place, not copied: see `ValueIter::list`.
        Value::List(items) => ValueIter::list(Arc::clone(items)),
        Value::Bytes(bytes) => ValueIter::bytes(Arc::clone(bytes)),
        Value::Tuple(items) => {
            ValueIter::new(items.iter().cloned().collect::<Vec<_>>().into_iter())
        }
        Value::Str(s) => {
            let chars: Vec<_> = s
                .chars()
                .map(|c| Value::str(c.encode_utf8(&mut [0; 4])))
                .collect();
            ValueIter::new(chars.into_iter())
        }
        Value::Range(range) => {
            let start = range
                .start
                .ok_or_else(|| RuntimeError::new("cannot iterate a range without a start"))?;
            match (range.end, range.inclusive) {
                (Some(end), false) => ValueIter::ints(start, end),
                (Some(end), true) => match end.checked_add(1) {
                    Some(after) => ValueIter::ints(start, after),
                    // No integer comes after the last one to stop before.
                    None => ValueIter::new((start..=end).map(Value::int)),
                },
                (None, _) => ValueIter::new((start..).map(Value::int)),
            }
        }
        other => {
            return Err(RuntimeError::new(format!(
                "{} is not iterable",
                other.kind()
            )));
        }
    };
    Ok(Arc::new(iter))
}

pub(super) fn constant_to_value(c: &Constant) -> Value {
    match c {
        Constant::Unit => Value::Unit,
        Constant::Bool(b) => Value::Bool(*b),
        Constant::Int(i) => Value::untyped_int(*i),
        Constant::UInt(i) => Value::Int(xur_runtime::IntValue::U64(*i)),
        Constant::Float(f) => Value::float(*f),
        Constant::Str(s) => Value::str_shared(Arc::clone(s)),
        Constant::Bytes(b) => Value::bytes(b.to_vec()),
    }
}

/// Resolves a call's bytecode type-arguments to runtime [`TypeRef`]s. The empty
/// case — every non-generic call, i.e. almost all of them — returns without
/// touching the iterator machinery or allocating.
fn resolve_type_args(frame: &Frame, type_args: &[TypeArg]) -> Vec<TypeRef> {
    if type_args.is_empty() {
        return Vec::new();
    }
    type_args
        .iter()
        .map(|arg| match arg {
            TypeArg::Named { name, def, ty } => TypeRef {
                name: name.clone(),
                def: *def,
                ty: Some(ty.clone()),
            },
            TypeArg::Param(index) => frame
                .type_args
                .get(*index as usize)
                .cloned()
                .unwrap_or_else(|| TypeRef::named("_")),
            TypeArg::Record => TypeRef::record(),
        })
        .collect()
}
