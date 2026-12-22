//! Checking values against the types written in the source.
//!
//! `check_type` returns `Ok(None)` when the value already matches, and
//! `Ok(Some(coerced))` when it was converted to match — currently only
//! Record → Adt coercion for JSON-parsed values assigned to typed structs.
//!
//! Missing fields whose type is `Option` are filled with `None` unless the
//! struct is marked `#[coerce(strict)]`.

use crate::interp::Interp;
use std::sync::{Arc, Mutex};
use xur_ast::MetaItemKind;
use xur_bytecode::{IntKind, PrimTy, RtType};
use xur_resolve::{DefId, DefKind};

use xur_runtime::{IntValue, ListData, ListElem, RunResult, RuntimeError, Value, lock};

impl Interp<'_> {
    /// Checks that `value` matches `ty`, returning a coerced value when a
    /// conversion was needed (Record → Adt).
    pub(crate) fn check_type(&self, value: &Value, ty: &RtType) -> RunResult<Option<Value>> {
        if let Some(result) = self.retype_int(value, ty) {
            return result;
        }
        if self.has_type(value, ty) {
            return Ok(None);
        }
        if let (RtType::List(elem), Value::List(list)) = (ty, value) {
            return self.convert_list(list, elem).map(Some);
        }
        if let Some(cast) = self.cast_repr(value, ty)? {
            return Ok(Some(cast));
        }
        if let Some(coerced) = self.try_coerce(value, ty)? {
            return Ok(Some(coerced));
        }
        Err(self.type_error(value, ty))
    }

    /// `list as [elem]`: a new list of `elem`s, each item converted as by
    /// `item as elem`.
    fn convert_list(&self, list: &Arc<Mutex<ListData>>, elem: &RtType) -> RunResult<Value> {
        let items = lock(list).items.clone();
        let items = items
            .into_iter()
            .map(|item| Ok(self.check_type(&item, elem)?.unwrap_or(item)))
            .collect::<RunResult<Vec<_>>>()?;
        Ok(Value::list_with(
            ListElem::Typed(Arc::new(elem.clone())),
            items,
        ))
    }

    /// "expected `ty`, found …" for a `value` that isn't a `ty`.
    fn type_error(&self, value: &Value, ty: &RtType) -> RuntimeError {
        let found = match value {
            Value::Int(i) if matches!(ty, RtType::Prim(PrimTy::Int(_))) => i.to_string(),
            Value::List(list) if self.list_elem(list) == ListElem::Untyped => {
                return RuntimeError::new(format!(
                    "expected `{ty}`, found an untyped list (its items differ); \
                     convert it with `as {ty}`"
                ));
            }
            other => self.describe_type(other),
        };
        RuntimeError::new(format!("expected `{ty}`, found {found}"))
    }

    /// Type check that allows Record → Adt coercion but not Adt → Adt.
    /// Use `check_type` (via `as`) for full coercion including Adt → Adt.
    pub(crate) fn strict_check_type(&self, value: &Value, ty: &RtType) -> RunResult<Option<Value>> {
        if let Some(result) = self.retype_int(value, ty) {
            return result;
        }
        if self.has_type(value, ty) {
            return Ok(None);
        }
        // An untyped record coerces into an Adt, and any struct coerces into a
        // record (`let r: record = p`) — both lossless field-by-field moves.
        let coercible = matches!(value, Value::Record(r) if r.ty.is_none())
            || matches!(ty, RtType::Prim(PrimTy::Record));
        if coercible && let Some(coerced) = self.try_coerce(value, ty)? {
            return Ok(Some(coerced));
        }
        Err(self.type_error(value, ty))
    }

    /// When `value` is an integer checked against an integer type, normalises
    /// the value's tag to that type, so an int takes the type of its position:
    /// `let x: usize = 5` makes `x` a `usize`, a parameter `n: u8` receives a
    /// `u8`, and `v as u16` yields a `u16`. Returns:
    /// - `None` — not an int→int-type case, or the value is out of the target's
    ///   range (left for the caller's error path to report `expected …, found N`);
    /// - `Some(Ok(None))` — already exactly that type, nothing to change;
    /// - `Some(Ok(Some(v)))` — `value` retagged to the target type.
    #[inline]
    fn retype_int(&self, value: &Value, ty: &RtType) -> Option<RunResult<Option<Value>>> {
        let Value::Int(i) = value else {
            return None;
        };
        let RtType::Prim(PrimTy::Int(target)) = ty else {
            return None;
        };
        if is_exact_int(value, ty) {
            return Some(Ok(None));
        }
        IntValue::as_type(i.to_i128(), *target).map(|v| Ok(Some(Value::Int(v))))
    }

    /// Tries to coerce `value` into a value matching `ty`.
    ///
    /// Record → Adt: an untyped record whose fields match a struct's
    /// definition is built into that struct. Missing fields whose declared
    /// type is `Option` are filled with `None`; present values that aren't
    /// already wrapped are wrapped in `Some`. Structs with
    /// `#[coerce(strict)]` require every field to be present.
    ///
    /// value → Some(value): a non-Option value assigned to an `Option`
    /// field is wrapped in `Some`.
    fn try_coerce(&self, value: &Value, ty: &RtType) -> RunResult<Option<Value>> {
        // Adt → record: drop the nominal type, keeping the fields by name. (A
        // value that is already a record satisfies `has_type` and never gets
        // here, so only a struct needs converting.)
        if matches!(ty, RtType::Prim(PrimTy::Record)) {
            return Ok(match value {
                Value::Adt(_) => Some(self.value_to_record(value)?),
                _ => None,
            });
        }
        let RtType::Adt { def, name, .. } = ty else {
            return Ok(None);
        };
        let option_def = self.shared.option_def();
        let some_ctor = self.shared.lang.some;
        let none_ctor = self.shared.lang.none;

        // value → Some(value): wrap a non-Option value into Option.
        if *def == option_def {
            if let Value::Adt(adt) = value {
                let program = self.shared.program();
                let ctor_def = program.resolutions().defs.get(adt.ctor);
                let parent = match ctor_def.kind {
                    DefKind::Variant => ctor_def.parent,
                    _ => Some(adt.ctor),
                };
                if parent == Some(option_def) {
                    return Ok(None);
                }
            }
            return Ok(Some(Value::adt(some_ctor, vec![value.clone()])));
        }

        // Record/Adt → Adt coercion: match fields by name.
        let source_fields = self.named_fields(value);
        let source_fields = match &source_fields {
            Some(fields) => fields.as_slice(),
            None => return Ok(None),
        };
        let Some(target_names) = self.shared.field_names(*def) else {
            return Ok(None);
        };
        let strict = self.has_coerce_strict(*def);
        let mut fields = Vec::with_capacity(target_names.len());
        for (i, expected_name) in target_names.iter().enumerate() {
            let source_value = source_fields
                .iter()
                .find(|(n, _)| *n == *expected_name)
                .map(|(_, v)| v);
            match source_value {
                Some(v) => {
                    let field_value = if let Some(field_ty) = self.shared.field_type(*def, i) {
                        match self.check_type(v, &field_ty)? {
                            Some(coerced) => coerced,
                            None => v.clone(),
                        }
                    } else {
                        v.clone()
                    };
                    fields.push(field_value);
                }
                None if strict => {
                    return Err(RuntimeError::new(format!(
                        "missing field `{expected_name}` for `{name}`"
                    )));
                }
                None => {
                    let is_option = self.shared.field_type(*def, i).is_some_and(
                        |ty| matches!(ty, RtType::Adt { def, .. } if def == option_def),
                    );
                    if is_option {
                        fields.push(Value::adt(none_ctor, vec![]));
                    } else {
                        return Err(RuntimeError::new(format!(
                            "missing field `{expected_name}` for `{name}`"
                        )));
                    }
                }
            }
        }
        Ok(Some(Value::adt(*def, fields)))
    }

    /// Extracts named fields from a value for coercion: from a Record
    /// directly, or from an Adt by looking up its field names.
    fn named_fields(&self, value: &Value) -> Option<Vec<(xur_span::Symbol, Value)>> {
        match value {
            Value::Record(record) if record.ty.is_none() => Some(record.fields.clone()),
            Value::Adt(adt) => {
                let names = self.shared.field_names(adt.ctor)?;
                Some(names.into_iter().zip(adt.fields.iter().cloned()).collect())
            }
            _ => None,
        }
    }

    /// Whether `def` has the `#[coerce(strict)]` attribute.
    fn has_coerce_strict(&self, def: DefId) -> bool {
        let is_strict = |attr: &xur_ast::Attribute| {
            let meta = &attr.meta;
            let name = meta.path.as_ident().map(|i| i.name.as_str());
            matches!(
                (name, &meta.kind),
                (Some("coerce"), MetaItemKind::List(items))
                    if items.iter().any(|item| matches!(item,
                        xur_ast::MetaItemInner::MetaItem(m)
                            if m.path.as_ident().is_some_and(|i| i.name.as_str() == "strict")
                    ))
            )
        };
        self.shared
            .with_ctor_attrs(def, |attrs| attrs.iter().any(is_strict))
            .unwrap_or(false)
    }

    pub(crate) fn has_type(&self, value: &Value, ty: &RtType) -> bool {
        match (ty, value) {
            (RtType::Any, _) => true,
            (RtType::Prim(p), v) => Self::prim_matches(*p, v),
            (RtType::Unit, Value::Unit) | (RtType::Ptr, Value::Ptr(_)) => true,
            (RtType::List(want), Value::List(list)) => self.list_has_type(list, want),
            (RtType::Tuple(tys), Value::Tuple(items)) => {
                tys.len() == items.len()
                    && tys
                        .iter()
                        .zip(items.iter())
                        .all(|(ty, item)| self.has_type(item, ty))
            }
            (RtType::Adt { def, args, .. }, Value::Adt(adt)) => {
                // A struct's constructor is its type, so that case needs no
                // lookup; a variant's type is its parent enum.
                let same_type = adt.ctor == *def || {
                    let program = self.shared.program();
                    let ctor = program.resolutions().defs.get(adt.ctor);
                    ctor.kind == DefKind::Variant && ctor.parent == Some(*def)
                };
                same_type && (args.is_empty() || self.fields_have_type_args(adt, args))
            }
            (RtType::Native { id, .. }, Value::Native(object)) => object.ty == *id,
            (RtType::Native { id, .. }, Value::NativeEnum(ne)) => ne.object.ty == *id,
            (RtType::Native { id, .. }, Value::Record(record)) => record.ty == Some(*id),
            (
                RtType::Fn { .. },
                Value::Fn(_) | Value::NativeFn(_) | Value::Closure(_) | Value::Ctor(_),
            ) => true,
            _ => false,
        }
    }

    /// Whether each field of `adt` whose type is one of its type's
    /// parameters (`Some(T)`'s payload) has that parameter's argument in
    /// `args`. Only bare parameters are checked, so the cost follows the
    /// written type, not the size of the value.
    fn fields_have_type_args(&self, adt: &xur_runtime::Adt, args: &[RtType]) -> bool {
        let params = self.shared.field_type_params(adt.ctor);
        params.iter().zip(adt.fields.iter()).all(|(param, field)| {
            match param.and_then(|param| args.get(param)) {
                Some(arg) => self.has_type(field, arg),
                None => true,
            }
        })
    }

    /// Whether `value` is of the primitive type `p`. Exhaustive over `PrimTy`
    /// (no wildcard), so adding a primitive variant forces a decision here.
    fn prim_matches(p: PrimTy, value: &Value) -> bool {
        match p {
            PrimTy::Bool => matches!(value, Value::Bool(_)),
            PrimTy::Str => matches!(value, Value::Str(_)),
            PrimTy::Bytes => matches!(value, Value::Bytes(_)),
            PrimTy::Int(kind) => {
                matches!(value, Value::Int(i) if (kind.min()..=kind.max()).contains(&i.to_i128()))
            }
            PrimTy::Float(_) => matches!(value, Value::Float(_)),
            PrimTy::Map => matches!(value, Value::Map(_)),
            PrimTy::Record => matches!(value, Value::Record(_)),
            PrimTy::Type => matches!(value, Value::Type(_)),
        }
    }

    /// A list of `elem`s from `items`, each checked as a value where `elem`
    /// is written (so an integer takes `elem`'s width if it fits).
    pub(crate) fn typed_list(&self, items: Vec<Value>, elem: &RtType) -> RunResult<Value> {
        let items = items
            .into_iter()
            .map(|item| Ok(self.strict_check_type(&item, elem)?.unwrap_or(item)))
            .collect::<RunResult<Vec<_>>>()?;
        Ok(Value::list_with(
            ListElem::Typed(Arc::new(elem.clone())),
            items,
        ))
    }

    /// `item`, about to go into `list`, as the list holds it: checked
    /// against a typed list's element type as a value where that type is
    /// written (so an integer that fits takes its width), and setting the
    /// type of an empty list whose type isn't decided yet.
    pub(crate) fn admit(&self, list: &Arc<Mutex<ListData>>, item: Value) -> RunResult<Value> {
        match self.list_elem(list) {
            ListElem::Untyped => Ok(item),
            ListElem::Unset => {
                let elem = match self.elem_type_of(&item) {
                    Some(ty) => ListElem::Typed(Arc::new(ty)),
                    None => ListElem::Untyped,
                };
                lock(list).elem = elem;
                Ok(item)
            }
            ListElem::Typed(elem) => match self.strict_check_type(&item, &elem) {
                Ok(converted) => Ok(converted.unwrap_or(item)),
                Err(_) => {
                    let found = match &item {
                        Value::Int(i) => i.to_string(),
                        other => self.describe_type(other),
                    };
                    Err(RuntimeError::new(format!(
                        "can't add {found} to a `[{elem}]`"
                    )))
                }
            },
        }
    }

    /// Whether `list` passes for a `[want]`: it holds `want`s. A list whose
    /// type isn't decided yet and has no items becomes a `[want]`.
    fn list_has_type(&self, list: &Arc<Mutex<ListData>>, want: &RtType) -> bool {
        if *want == RtType::Any {
            return true;
        }
        if let RtType::Prim(PrimTy::Int(kind)) = want
            && retype_undecided_ints(list, *kind)
        {
            return true;
        }
        match self.list_elem(list) {
            ListElem::Typed(elem) => elem_matches(want, &elem),
            ListElem::Untyped => false,
            ListElem::Unset => {
                lock(list).elem = ListElem::Typed(Arc::new(want.clone()));
                true
            }
        }
    }

    /// The element type of `list`, decided from its items if it wasn't yet:
    /// the type they all have, or untyped if they differ. An empty list
    /// stays undecided.
    pub(crate) fn list_elem(&self, list: &Arc<Mutex<ListData>>) -> ListElem {
        let items = {
            let mut data = lock(list);
            if data.elem != ListElem::Unset || data.items.is_empty() {
                return data.elem.clone();
            }
            // Untyped while deciding, so a list that holds itself (directly
            // or not) doesn't recurse forever.
            data.elem = ListElem::Untyped;
            data.items.clone()
        };
        let elem = self.infer_elem(&items);
        lock(list).elem = elem.clone();
        elem
    }

    /// The type all of `items` have, exactly (integers of one width), or
    /// untyped if they differ.
    pub(crate) fn infer_elem(&self, items: &[Value]) -> ListElem {
        let Some(first) = items.first() else {
            return ListElem::Unset;
        };
        let Some(ty) = self.elem_type_of(first) else {
            return ListElem::Untyped;
        };
        if items[1..].iter().all(|item| self.is_exactly(item, &ty)) {
            ListElem::Typed(Arc::new(ty))
        } else {
            ListElem::Untyped
        }
    }

    /// The type a list holding `value` holds, if it has one: functions are
    /// all `fn`, as written function types are checked only for being
    /// callable.
    fn elem_type_of(&self, value: &Value) -> Option<RtType> {
        let ty = match value {
            Value::Fn(_) | Value::NativeFn(_) | Value::Closure(_) | Value::Ctor(_) => RtType::Fn {
                params: Vec::new(),
                ret: Box::new(RtType::Any),
            },
            other => self.type_of(other),
        };
        (ty != RtType::Any).then_some(ty)
    }

    /// Whether `value` is exactly of the element type `ty`: an integer of
    /// that very width (a float of any), a list of that very element type. (`Any`
    /// in `ty` stands for an untyped part, and holds anything.)
    fn is_exactly(&self, value: &Value, ty: &RtType) -> bool {
        match (ty, value) {
            (RtType::Any, _) => true,
            (RtType::Prim(PrimTy::Int(kind)), Value::Int(i)) => i.kind() == *kind,
            (RtType::Prim(PrimTy::Float(_)), Value::Float(_)) => true,
            (RtType::List(elem), Value::List(list)) => match self.list_elem(list) {
                ListElem::Typed(have) => *have == **elem,
                ListElem::Untyped => **elem == RtType::Any,
                // An empty list holds what its neighbours do.
                ListElem::Unset => {
                    lock(list).elem = ListElem::Typed(Arc::new((**elem).clone()));
                    true
                }
            },
            (RtType::Tuple(tys), Value::Tuple(items)) => {
                tys.len() == items.len()
                    && tys
                        .iter()
                        .zip(items.iter())
                        .all(|(ty, item)| self.is_exactly(item, ty))
            }
            (
                RtType::Fn { .. },
                Value::Fn(_) | Value::NativeFn(_) | Value::Closure(_) | Value::Ctor(_),
            ) => true,
            _ => self.has_type(value, ty),
        }
    }
}

/// Gives the integers of `list`, if its type isn't decided yet and its
/// items are all integers that fit, the type `kind`, making it a `[kind]`.
/// Whether it did.
fn retype_undecided_ints(list: &Arc<Mutex<ListData>>, kind: IntKind) -> bool {
    let mut data = lock(list);
    if data.elem != ListElem::Unset || data.items.is_empty() {
        return false;
    }
    let retyped: Option<Vec<Value>> = data
        .items
        .iter()
        .map(|item| match item {
            Value::Int(i) => IntValue::as_type(i.to_i128(), kind).map(Value::Int),
            _ => None,
        })
        .collect();
    let Some(retyped) = retyped else {
        return false;
    };
    data.items = retyped;
    data.elem = ListElem::Typed(Arc::new(RtType::Prim(PrimTy::Int(kind))));
    true
}

/// Whether a list whose elements are `have` passes where `[want]` is
/// written: the same type, but for parts of `want` written `_`. Functions
/// match any function, and structs and enums by their definition, as
/// elsewhere.
fn elem_matches(want: &RtType, have: &RtType) -> bool {
    match (want, have) {
        (RtType::Any, _) => true,
        // Any float passes for any float width, as a single value does.
        (RtType::Prim(PrimTy::Float(_)), RtType::Prim(PrimTy::Float(_))) => true,
        (RtType::Prim(a), RtType::Prim(b)) => a == b,
        (RtType::Unit, RtType::Unit) | (RtType::Ptr, RtType::Ptr) => true,
        (RtType::Fn { .. }, RtType::Fn { .. }) => true,
        (RtType::List(a), RtType::List(b)) => elem_matches(a, b),
        (RtType::Tuple(a), RtType::Tuple(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| elem_matches(a, b))
        }
        (RtType::Adt { def: a, .. }, RtType::Adt { def: b, .. }) => a == b,
        (RtType::Native { id: a, .. }, RtType::Native { id: b, .. }) => a == b,
        _ => false,
    }
}

/// Whether `value` is an int already tagged exactly as the int type `ty`, so a
/// `check` of it changes nothing. This is the common case (an `i64` argument to
/// an `i64` parameter on every call) and a plain enum comparison. An untyped
/// literal is never exact: it always takes the target type, even `i64`.
#[inline]
pub(crate) fn is_exact_int(value: &Value, ty: &RtType) -> bool {
    matches!(
        (value, ty),
        (Value::Int(i), RtType::Prim(PrimTy::Int(target))) if i.kind() == *target && !i.is_untyped()
    )
}
