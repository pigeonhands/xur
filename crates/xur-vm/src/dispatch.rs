//! Calls, method calls and field access, dispatched on values at runtime.

use xur_bytecode::FieldSlot;
use xur_resolve::{DefId, DefKind, Namespace, NativeFnId, Res, RtType};
use xur_runtime::{BuiltinType, Record, RunResult, RuntimeError, RuntimeErrorKind, TypeRef, Value};
use xur_span::{Span, Symbol};

use crate::ctor_facts::CtorShape;
use crate::interp::Interp;
use crate::method_cache::{Callee, TypeKey};

impl Interp<'_> {
    pub(crate) fn call_value(
        &mut self,
        callee: &Value,
        args: &[Value],
        type_args: Vec<TypeRef>,
        span: Span,
    ) -> RunResult<Value> {
        match callee {
            Value::Fn(def) => self.call_fn(*def, args, type_args),
            Value::Closure(closure) => self.call_closure(closure, args),
            Value::Ctor(ctor) => self.construct(*ctor, args),
            Value::NativeFn(id) => self.call_native(*id, args, type_args, span),
            Value::Ptr(pointer) => {
                let addr = pointer.address;
                if addr == 0 {
                    return Err(RuntimeError::new("cannot call null pointer"));
                }
                // A function pointer is pointer-sized, which isn't 64 bits everywhere.
                let addr = usize::try_from(addr).map_err(|_| {
                    RuntimeError::new(format!("{addr:#x} is not an address on this platform"))
                })?;
                match args.len() {
                    0 => {
                        let f: unsafe extern "C" fn() -> u64 = unsafe { std::mem::transmute(addr) };
                        Ok(Value::Int((unsafe { f() }).into()))
                    }
                    1 => {
                        let arg = match &args[0] {
                            Value::Int(n) => n.to_i128() as u64,
                            Value::Ptr(p) => p.address,
                            _ => {
                                return Err(RuntimeError::new(
                                    "function pointer arguments must be integers or pointers",
                                ));
                            }
                        };
                        let f: unsafe extern "C" fn(u64) -> u64 =
                            unsafe { std::mem::transmute(addr) };
                        Ok(Value::Int((unsafe { f(arg) }).into()))
                    }
                    _ => Err(RuntimeError::new(
                        "function pointer calls support 0 or 1 arguments",
                    )),
                }
            }
            other => Err(RuntimeError::of_kind(
                RuntimeErrorKind::Type,
                format!("{} is not callable", other.kind()),
            )),
        }
    }

    /// Calls the tuple constructor `ctor` as a function: a value with `args`
    /// as its fields, each checked against the field's written type.
    fn construct(&mut self, ctor: DefId, args: &[Value]) -> RunResult<Value> {
        if let CtorShape::Tuple(fields) = self.ctor_facts(ctor).shape
            && fields != args.len()
        {
            let program = self.shared.program();
            let name = program.resolutions().definitions().get(ctor).name;
            return Err(RuntimeError::of_kind(
                RuntimeErrorKind::Type,
                format!(
                    "`{name}` has {fields} field(s) but {} value(s) were supplied",
                    args.len()
                ),
            ));
        }
        let fields = args
            .iter()
            .enumerate()
            .map(|(index, arg)| self.coerce_field(ctor, index, arg.clone()))
            .collect::<RunResult<Vec<_>>>()?;
        Ok(Value::adt(ctor, fields))
    }

    /// `receiver.method(args)`: an `impl` function of a Xur struct or enum,
    /// a registered method of a native object or built-in value, or a
    /// member of a module.
    pub(crate) fn call_method(
        &mut self,
        receiver: Value,
        method: Symbol,
        args: &[Value],
        type_args: Vec<TypeRef>,
        span: Span,
    ) -> RunResult<Value> {
        let mut full = Vec::with_capacity(1 + args.len());
        full.push(receiver);
        full.extend_from_slice(args);
        self.call_method_with_receiver(full, method, type_args, span)
    }

    /// [`call_method`](Self::call_method) with the receiver already in
    /// `full[0]`, followed by the arguments: the form the callee takes them in.
    pub(crate) fn call_method_with_receiver(
        &mut self,
        full: Vec<Value>,
        method: Symbol,
        type_args: Vec<TypeRef>,
        span: Span,
    ) -> RunResult<Value> {
        let receiver = &full[0];
        if let Value::Module(module) = *receiver {
            match method.as_str() {
                "get_method" => return self.module_get_method(module, &full[1..]),
                "get_attr" => return self.module_get_attr(module, &full[1..]),
                _ => {}
            }
            // A plain function is remembered; anything else a module can
            // hold (a decorated function, a constant holding a closure) is
            // looked up each time, since its value isn't fixed by its name.
            let key = TypeKey::Module(module);
            let epochs = self.shared.epochs();
            let member = match self.method_cache.get(epochs, key, method) {
                Some(callee) => callee.to_value(),
                None => {
                    let member = self.module_member(module, method)?;
                    if let Some(callee) = Callee::from_value(&member) {
                        self.method_cache.insert(key, method, callee);
                    }
                    member
                }
            };
            return self.call_value(&member, &full[1..], type_args, span);
        }
        let callee = self.method_callee(receiver, method, span)?;
        self.call_value(&callee.to_value(), &full, type_args, span)
    }

    /// The function `receiver.method(..)` runs, from the method cache or
    /// resolved and cached: it depends only on the receiver's type, so it is
    /// known before any argument is built. `receiver` must not be a module,
    /// whose members are called by value instead.
    pub(crate) fn method_callee(
        &mut self,
        receiver: &Value,
        method: Symbol,
        span: Span,
    ) -> RunResult<Callee> {
        let key = TypeKey::of(receiver);
        let epochs = self.shared.epochs();
        if let Some(callee) = key.and_then(|key| self.method_cache.get(epochs, key, method)) {
            return Ok(callee);
        }
        let callee = self
            .resolve_method(receiver, method)
            .as_ref()
            .and_then(Callee::from_value)
            .ok_or_else(|| {
                RuntimeError::of_kind(
                    RuntimeErrorKind::Type,
                    format!("no method `{method}` on {}", self.describe_type(receiver)),
                )
                .at(span)
            })?;
        if let Some(key) = key {
            self.method_cache.insert(key, method, callee);
        }
        Ok(callee)
    }

    /// Calls the native function `id` with `args`, making `type_args` the
    /// type arguments it sees for the length of the call.
    pub(crate) fn call_native(
        &mut self,
        id: NativeFnId,
        args: &[Value],
        type_args: Vec<TypeRef>,
        span: Span,
    ) -> RunResult<Value> {
        let function = self.native_fns.take(&self.shared.registry, id);
        let caller_type_args = std::mem::replace(&mut self.native_type_args, type_args);
        let result = self
            .while_in_native(|interp| function.call(interp, args))
            .map_err(|error| error.at(span));
        self.native_type_args = caller_type_args;
        self.native_fns.put_back(id, function);
        result
    }

    /// The function `receiver.method(..)` runs, looked up from scratch.
    fn resolve_method(&self, receiver: &Value, method: Symbol) -> Option<Value> {
        let registry = &self.shared.registry;
        match receiver {
            Value::Adt(adt) => self.adt_method(adt.ctor, method).or_else(|| {
                registry
                    .builtin_method_sym(BuiltinType::Struct, method)
                    .map(Value::NativeFn)
            }),
            Value::Native(object) => registry
                .type_function_sym(object.ty, method)
                .map(Value::NativeFn),
            Value::NativeEnum(ne) => registry
                .type_function_sym(ne.object.ty, method)
                .map(Value::NativeFn),
            // A reflected record (e.g. a walk-registered Facet type) dispatches to
            // the methods registered on its concrete type, then falls back to the
            // builtin record methods. The receiver is rebuilt from the record's
            // fields by the method's `from_value` path (see `into_native`).
            Value::Record(record) => record
                .ty
                .and_then(|ty| registry.type_function_sym(ty, method))
                .or_else(|| registry.builtin_method_sym(BuiltinType::Record, method))
                .map(Value::NativeFn),
            other => other
                .builtin_type()
                .and_then(|ty| registry.builtin_method_sym(ty, method))
                .map(Value::NativeFn),
        }
    }

    /// The `impl` function `method` of the struct or enum `ctor` belongs to.
    fn adt_method(&self, ctor: DefId, method: Symbol) -> Option<Value> {
        match self.shared.adt_method_res(ctor, method)? {
            Res::Def(DefKind::Fn, def) => Some(Value::Fn(def)),
            Res::Def(DefKind::NativeFn(id), _) => Some(Value::NativeFn(id)),
            _ => None,
        }
    }

    /// `base.field`: a field of a native object or record, or of the struct a
    /// pointer points at, an element of a tuple or struct by number, or a
    /// module's member.
    pub(crate) fn field(&mut self, base: &Value, field: Symbol) -> RunResult<Value> {
        let missing = || {
            RuntimeError::of_kind(
                RuntimeErrorKind::Type,
                format!(
                    "no field `{field}` on {}{}",
                    self.describe_type(base),
                    crate::pointers::cast_hint(base)
                ),
            )
        };
        match base {
            Value::Module(module) => self.module_member(*module, field),
            Value::Native(object) => {
                let registry = &self.shared.registry;
                registry
                    .field(self, object, field.as_str())
                    .ok_or_else(missing)?
            }
            Value::NativeEnum(ne) => ne.field(field).cloned().ok_or_else(missing),
            Value::Record(record) => record.field(field).cloned().ok_or_else(missing),
            Value::Tuple(items) => numbered(items, field).ok_or_else(missing),
            Value::Adt(adt) => self
                .adt_field_index(adt.ctor, field, adt.fields.len())
                .map(|index| adt.fields[index].clone())
                .ok_or_else(missing),
            Value::Ptr(_) | Value::ForeignPtr(_) => {
                self.pointer_field(base, field).ok_or_else(missing)?
            }
            _ => Err(missing()),
        }
    }

    /// [`field`](Self::field) for a field instruction whose cache missed:
    /// a struct's field index is remembered in `slot`, so the instruction's
    /// next access to the same type indexes straight in.
    #[inline(never)]
    pub(crate) fn field_filling(
        &mut self,
        base: &Value,
        field: Symbol,
        slot: &FieldSlot,
    ) -> RunResult<Value> {
        if let Value::Adt(adt) = base
            && let Some(index) = self.adt_field_index(adt.ctor, field, adt.fields.len())
        {
            slot.remember(adt.ctor, index);
            return Ok(adt.fields[index].clone());
        }
        self.field(base, field)
    }

    /// The declaration-order index of `field` on an `Adt` with constructor
    /// `ctor` (`nfields` is the instance's field count, for positional/tuple
    /// ctors indexed by number). Named fields resolve through the per-`Interp`
    /// layout cache, so this neither locks nor allocates on a repeat.
    pub(crate) fn adt_field_index(
        &self,
        ctor: DefId,
        field: Symbol,
        nfields: usize,
    ) -> Option<usize> {
        self.with_named_fields(ctor, |names| match names {
            Some(names) => names.iter().position(|&name| name == field),
            None => field.as_str().parse().ok().filter(|&i| i < nfields),
        })
    }

    /// A copy of the struct, record or tuple `base` with `field` set to
    /// `value`. For a pointer the field is set where it points, and the
    /// result is the same pointer.
    pub(crate) fn set_field(&self, base: &Value, field: Symbol, value: Value) -> RunResult<Value> {
        let missing = || {
            RuntimeError::of_kind(
                RuntimeErrorKind::Type,
                format!(
                    "no field `{field}` on {}{}",
                    self.describe_type(base),
                    crate::pointers::cast_hint(base)
                ),
            )
        };
        let adt = match base {
            Value::Adt(adt) => adt,
            Value::Ptr(_) | Value::ForeignPtr(_) => {
                self.set_pointer_field(base, field, value)
                    .ok_or_else(missing)??;
                return Ok(base.clone());
            }
            Value::Record(record) => {
                let mut fields = record.fields.clone();
                let (_, slot) = fields
                    .iter_mut()
                    .find(|(name, _)| *name == field)
                    .ok_or_else(missing)?;
                *slot = value;
                let record = Record {
                    fields,
                    ..Record::clone(record)
                };
                return Ok(Value::record(record));
            }
            Value::Tuple(items) => {
                let index: usize = field.as_str().parse().map_err(|_| missing())?;
                let mut items = items.to_vec();
                *items.get_mut(index).ok_or_else(missing)? = value;
                return Ok(Value::tuple(items));
            }
            _ => return Err(missing()),
        };
        let index = self
            .adt_field_index(adt.ctor, field, adt.fields.len())
            .ok_or_else(missing)?;
        let value = self.coerce_field(adt.ctor, index, value)?;
        let mut fields = adt.fields.clone();
        fields[index] = value;
        Ok(Value::adt(adt.ctor, fields))
    }

    /// `module.get_method("name")`, `module.get_method("name", 2)`, or
    /// `module.get_method("name", fn(u32, u32) -> u32)`.
    /// Returns `Ok(fn)` or `Err(message)`.
    fn module_get_method(&mut self, module: DefId, args: &[Value]) -> RunResult<Value> {
        let (name_str, expected_params, expected_sig) = match args {
            [Value::Str(name)] => (name.as_ref(), None, None),
            [Value::Str(name), Value::Int(n)] => (name.as_ref(), n.to_usize(), None),
            [Value::Str(name), Value::Type(ty)] => (name.as_ref(), None, Some(ty.as_ref())),
            _ => {
                return Err(RuntimeError::new(
                    "`get_method` takes a name and an optional param count or type: `mod.get_method(\"name\")`, `mod.get_method(\"name\", 2)`, or `mod.get_method(\"name\", fn(u32) -> str)`",
                ));
            }
        };
        let name = Symbol::intern(name_str);
        let res = {
            let program = self.shared.program();
            let resolutions = program.resolutions();
            resolutions.lookup(module, Namespace::Value, name)
        };
        let (value, actual_params, fn_param_types, fn_ret_type) = match res {
            Some(Res::Def(DefKind::Fn, def)) => {
                let function = self.shared.code(def)?;
                let params = function.params as usize;
                let param_types = function.param_types.clone();
                let ret_type = function.ret_type.clone();
                (Value::Fn(def), Some(params), Some(param_types), ret_type)
            }
            Some(Res::Def(DefKind::NativeFn(id), _)) => {
                let function = self.shared.registry.function(id);
                let params = function.signature.as_ref().map(|s| s.params.len());
                (Value::NativeFn(id), params, None, None)
            }
            Some(_) => {
                return Ok(self.result_err(format!("`{name_str}` is not a function")));
            }
            None => {
                let program = self.shared.program();
                let mod_name = program.resolutions().def_path(module);
                return Ok(
                    self.result_err(format!("module `{mod_name}` has no member `{name_str}`"))
                );
            }
        };
        if let Some(expected) = expected_params
            && let Some(actual) = actual_params
            && actual != expected
        {
            return Ok(self.result_err(format!(
                "`{name_str}` takes {actual} parameter(s), expected {expected}"
            )));
        }
        if let Some(RtType::Fn {
            params: sig_params,
            ret: sig_ret,
        }) = expected_sig
        {
            if let Some(actual) = actual_params
                && actual != sig_params.len()
            {
                return Ok(self.result_err(format!(
                    "`{name_str}` takes {actual} parameter(s), expected {}",
                    sig_params.len()
                )));
            }
            if let Some(param_types) = &fn_param_types {
                for (i, (actual, expected)) in param_types.iter().zip(sig_params.iter()).enumerate()
                {
                    if let Some(actual) = actual
                        && *expected != RtType::Any
                        && !same_type(actual, expected)
                    {
                        return Ok(self.result_err(format!(
                            "`{name_str}` param {} has type {actual}, expected {expected}",
                            i + 1
                        )));
                    }
                }
            }
            if **sig_ret != RtType::Any {
                match &fn_ret_type {
                    Some(actual_ret) if !same_type(actual_ret, sig_ret) => {
                        return Ok(self.result_err(format!(
                            "`{name_str}` returns {actual_ret}, expected {sig_ret}"
                        )));
                    }
                    None => {
                        return Ok(self.result_err(format!(
                            "`{name_str}` has no return type, expected {sig_ret}"
                        )));
                    }
                    _ => {}
                }
            }
        }
        Ok(self.result_ok(value))
    }

    /// `module.get_attr("name")`. Returns `Ok(value)` or `Err(message)`.
    fn module_get_attr(&mut self, module: DefId, args: &[Value]) -> RunResult<Value> {
        let name_str = match args {
            [Value::Str(name)] => name.as_ref(),
            _ => {
                return Err(RuntimeError::new(
                    "`get_attr` takes a name: `mod.get_attr(\"name\")`",
                ));
            }
        };
        let name = Symbol::intern(name_str);
        let res = {
            let program = self.shared.program();
            let resolutions = program.resolutions();
            resolutions
                .lookup(module, Namespace::Value, name)
                .or_else(|| resolutions.lookup(module, Namespace::Type, name))
        };
        match res {
            Some(Res::Def(DefKind::Const, def)) => {
                let value = self.constant(def)?;
                Ok(self.result_ok(value))
            }
            Some(Res::Def(DefKind::Fn | DefKind::NativeFn(_), _)) => {
                Ok(self.result_err(format!("`{name_str}` is a function, not an attribute")))
            }
            Some(Res::Def(DefKind::Mod, def)) => Ok(self.result_ok(Value::Module(def))),
            Some(Res::Def(DefKind::Struct | DefKind::Variant, def)) => {
                Ok(self.result_ok(Value::Ctor(def)))
            }
            Some(_) | None => {
                let program = self.shared.program();
                let mod_name = program.resolutions().def_path(module);
                Ok(self.result_err(format!("module `{mod_name}` has no attribute `{name_str}`")))
            }
        }
    }

    fn result_ok(&self, value: Value) -> Value {
        Value::adt(self.shared.lang.ok, vec![value])
    }

    fn result_err(&self, message: String) -> Value {
        Value::adt(self.shared.lang.err, vec![Value::str(&message)])
    }

    /// The value named `name` in `module`, which modules-as-values expose
    /// as members: `math.add`.
    fn module_member(&mut self, module: DefId, name: Symbol) -> RunResult<Value> {
        let res = {
            let program = self.shared.program();
            let resolutions = program.resolutions();
            resolutions
                .lookup(module, Namespace::Value, name)
                .or_else(|| resolutions.lookup(module, Namespace::Type, name))
                .ok_or_else(|| {
                    RuntimeError::new(format!(
                        "module `{}` has no member `{name}`",
                        resolutions.def_path(module)
                    ))
                })?
        };
        match res {
            // As the name means where it is written: the function with its
            // decorators applied, a unit struct or variant as its value.
            Res::Def(DefKind::Fn, def) => self.maybe_decorated(def),
            Res::Def(DefKind::NativeFn(id), _) => Ok(Value::NativeFn(id)),
            Res::Def(DefKind::Const, def) => self.constant(def),
            Res::Def(DefKind::Mod, def) => Ok(Value::Module(def)),
            Res::Def(DefKind::Struct | DefKind::Variant, def) => {
                Ok(match self.ctor_facts(def).shape {
                    CtorShape::Unit => Value::adt(def, Vec::new()),
                    CtorShape::Tuple(_) | CtorShape::Named => Value::Ctor(def),
                })
            }
            other => Err(RuntimeError::new(format!(
                "`{name}` is a {}, not a value",
                other.descr()
            ))),
        }
    }
}

/// Element `field` of `items`, if `field` is a number such as `0`.
fn numbered(items: &[Value], field: Symbol) -> Option<Value> {
    let index: usize = field.as_str().parse().ok()?;
    items.get(index).cloned()
}

/// Whether a function's type `actual` is the one asked for: the same, or a
/// pointer where any pointer (`*_`) will do.
fn same_type(actual: &xur_bytecode::RtType, expected: &xur_bytecode::RtType) -> bool {
    use xur_bytecode::RtType;
    match (actual, expected) {
        (RtType::Ptr(_), RtType::Ptr(pointee)) if **pointee == RtType::Any => true,
        _ => actual == expected,
    }
}
