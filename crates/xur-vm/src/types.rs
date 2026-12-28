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
use xur_bytecode::{IntKind, PrimTy, RtType};

use xur_runtime::{
    IntValue, ListData, ListElem, Pointee, RunResult, RuntimeError, RuntimeErrorKind, Value, lock,
};

impl Interp<'_> {
    /// Checks that `value` matches `ty`, returning a coerced value when a
    /// conversion was needed (Record → Adt).
    pub(crate) fn check_type(&self, value: &Value, ty: &RtType) -> RunResult<Option<Value>> {
        if let Some(result) = self.retype_number(value, ty) {
            return result;
        }
        if let Some(typed) = retype_pointer(value, ty) {
            return Ok(Some(typed));
        }
        // A list of pointers passes for one of any other, but `as` gives each
        // its new type.
        if let (RtType::List(elem), Value::List(list)) = (ty, value)
            && matches!(&**elem, RtType::Ptr(pointee) if **pointee != RtType::Any)
            && self.list_elem(list) != ListElem::Typed(Arc::new(RtType::clone(elem)))
        {
            return self.convert_list(list, elem).map(Some);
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
    pub(crate) fn type_error(&self, value: &Value, ty: &RtType) -> RuntimeError {
        let found = match value {
            Value::Int(i) if matches!(ty, RtType::Prim(PrimTy::Int(_))) => i.to_string(),
            Value::List(list) if self.list_elem(list) == ListElem::Untyped => {
                return RuntimeError::of_kind(
                    RuntimeErrorKind::Type,
                    format!(
                        "expected `{ty}`, found an untyped list (its items differ); \
                         convert it with `as {ty}`"
                    ),
                );
            }
            // Records become structs one at a time, never in a list as it is.
            Value::List(list)
                if matches!(ty, RtType::List(elem) if matches!(**elem, RtType::Adt { .. }))
                    && matches!(self.list_elem(list), ListElem::Typed(elem)
                        if *elem == RtType::Prim(PrimTy::Record)) =>
            {
                return RuntimeError::of_kind(
                    RuntimeErrorKind::Type,
                    format!("expected `{ty}`, found `[record]`; convert it with `as {ty}`"),
                );
            }
            other => self.describe_type(other),
        };
        RuntimeError::of_kind(
            RuntimeErrorKind::Type,
            format!("expected `{ty}`, found {found}"),
        )
    }

    /// Type check that allows Record → Adt coercion but not Adt → Adt.
    /// Use `check_type` (via `as`) for full coercion including Adt → Adt.
    pub(crate) fn strict_check_type(&self, value: &Value, ty: &RtType) -> RunResult<Option<Value>> {
        if let Some(result) = self.retype_number(value, ty) {
            return result;
        }
        if let Some(typed) = retype_pointer(value, ty) {
            return Ok(Some(typed));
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

    /// Gives a number checked against a number type of the same sort that
    /// type, so a number takes the type of its position: `let x: usize = 5`
    /// makes `x` a `usize`, a parameter `n: u8` receives a `u8`, `v as u16`
    /// yields a `u16`, and `let x: f32 = 0.1` rounds to an `f32`. Returns:
    /// - `None` — not such a case, or an integer out of the target's range
    ///   (left for the caller's error path to report `expected …, found N`);
    /// - `Some(Ok(None))` — already exactly that type, nothing to change;
    /// - `Some(Ok(Some(v)))` — `value` converted to the target type.
    #[inline]
    fn retype_number(&self, value: &Value, ty: &RtType) -> Option<RunResult<Option<Value>>> {
        if is_exact_number(value, ty) {
            return Some(Ok(None));
        }
        convert_number(value, ty).map(|converted| Ok(Some(converted)))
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
        let option_def = self.ctor_facts(self.shared.lang.none).ty;
        let some_ctor = self.shared.lang.some;
        let none_ctor = self.shared.lang.none;

        // value → Some(value): wrap a non-Option value into Option.
        if *def == option_def {
            if let Value::Adt(adt) = value
                && self.ctor_facts(adt.ctor).ty == option_def
            {
                return Ok(None);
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
        let strict = self.ctor_facts(*def).coerce_strict;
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

    pub(crate) fn has_type(&self, value: &Value, ty: &RtType) -> bool {
        self.matches_type::<true>(value, ty)
    }

    /// Whether `value` is of the type `ty` as it is. Changes nothing, so a list
    /// whose type isn't decided yet is no `[T]`, and a pointer to one struct is
    /// none to another, unlike for [`has_type`](Self::has_type), after which
    /// either is made a `ty`.
    #[cfg(feature = "jit")]
    pub(crate) fn has_type_already(&self, value: &Value, ty: &RtType) -> bool {
        self.matches_type::<false>(value, ty)
    }

    /// [`has_type`](Self::has_type), or without `DECIDE`,
    /// [`has_type_already`](Self::has_type_already).
    fn matches_type<const DECIDE: bool>(&self, value: &Value, ty: &RtType) -> bool {
        match (ty, value) {
            (RtType::Any, _) => true,
            (RtType::Prim(p), v) => Self::prim_matches(*p, v),
            (RtType::Unit, Value::Unit) => true,
            (RtType::Ptr(want), Value::Ptr(_) | Value::ForeignPtr(_)) => {
                DECIDE || points_at(value, want)
            }
            (RtType::List(want), Value::List(list)) => {
                (DECIDE || **want == RtType::Any || !is_undecided(list))
                    && self.list_has_type(list, want)
            }
            (RtType::Tuple(tys), Value::Tuple(items)) => {
                tys.len() == items.len()
                    && tys
                        .iter()
                        .zip(items.iter())
                        .all(|(ty, item)| self.matches_type::<DECIDE>(item, ty))
            }
            (RtType::Adt { def, args, .. }, Value::Adt(adt)) => {
                // A struct's constructor is its type, so that case needs no
                // lookup; a variant's type is its parent enum.
                let same_type = adt.ctor == *def || self.ctor_facts(adt.ctor).ty == *def;
                same_type && (args.is_empty() || self.fields_have_type_args::<DECIDE>(adt, args))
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
    fn fields_have_type_args<const DECIDE: bool>(
        &self,
        adt: &xur_runtime::Adt,
        args: &[RtType],
    ) -> bool {
        let params = &self.ctor_facts(adt.ctor).field_type_params;
        params.iter().zip(adt.fields.iter()).all(|(param, field)| {
            match param.and_then(|param| args.get(param)) {
                Some(arg) => self.matches_type::<DECIDE>(field, arg),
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
    /// is written (so a number takes `elem`'s width if it fits).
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
    /// written (so a number that fits takes its width), and setting the
    /// type of an empty list whose type isn't decided yet.
    pub(crate) fn admit(&self, list: &Arc<Mutex<ListData>>, item: Value) -> RunResult<Value> {
        if let Some(number) = admitted_number(&lock(list).elem, &item) {
            return Ok(number);
        }
        match self.list_elem(list) {
            ListElem::Untyped => Ok(item),
            ListElem::Unset => {
                let mut item = item;
                let elem = match self.elem_type_of(&item) {
                    Some(ty) => ListElem::Typed(Arc::new(ty)),
                    None => ListElem::Untyped,
                };
                give_integers_a_width(&elem, std::slice::from_mut(&mut item));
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
        if retype_undecided_numbers(list, want) {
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
    /// stays undecided. Integer literals among the items become the integers
    /// the list is then said to hold.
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
        // In place: another thread may have changed the items meanwhile.
        let mut data = lock(list);
        give_integers_a_width(&elem, &mut data.items);
        data.elem = elem.clone();
        elem
    }

    /// A list of `items`, of the type they all have, or untyped if they
    /// differ.
    pub(crate) fn list_of(&self, mut items: Vec<Value>) -> Value {
        let elem = self.infer_elem(&items);
        give_integers_a_width(&elem, &mut items);
        Value::list_with(elem, items)
    }

    /// The type all of `items` have, exactly (numbers of one width), or
    /// untyped if they differ.
    fn infer_elem(&self, items: &[Value]) -> ListElem {
        let Some(first) = items.first() else {
            return ListElem::Unset;
        };
        let Some(ty) = self.elem_type_of(first) else {
            return ListElem::Untyped;
        };
        // Pointers share a list whatever each points at.
        if let RtType::Ptr(_) = ty
            && items.iter().all(|item| item.as_pointer().is_some())
        {
            let alike = items.iter().all(|item| self.type_of(item) == ty);
            return ListElem::Typed(Arc::new(if alike {
                ty
            } else {
                RtType::Ptr(Box::new(RtType::Any))
            }));
        }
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

    /// Whether `value` is exactly of the element type `ty`: a number of
    /// that very width, a list of that very element type. (`Any`
    /// in `ty` stands for an untyped part, and holds anything.)
    fn is_exactly(&self, value: &Value, ty: &RtType) -> bool {
        match (ty, value) {
            (RtType::Any, _) => true,
            (RtType::Prim(PrimTy::Int(kind)), Value::Int(i)) => i.kind() == *kind,
            (RtType::Prim(PrimTy::Float(kind)), Value::Float(float)) => float.kind() == *kind,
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

/// Whether the pointer `value` is one to a `pointee`, or that says nothing of
/// what it points at.
fn points_at(value: &Value, pointee: &RtType) -> bool {
    let want = Pointee::of(pointee);
    want == Pointee::Unknown
        || value
            .as_pointer()
            .is_some_and(|pointer| pointer.pointee == want)
}

/// Whether the type of `list` isn't decided yet.
fn is_undecided(list: &Arc<Mutex<ListData>>) -> bool {
    lock(list).elem == ListElem::Unset
}

/// The type of `value` as it is, as [`Interp::type_of`] gives it but changing
/// nothing: a list whose type isn't decided yet is a `[_]`.
#[cfg(feature = "jit")]
pub(crate) fn type_already(interp: &Interp<'_>, value: &Value) -> RtType {
    match value {
        Value::List(list) if is_undecided(list) => RtType::List(Box::new(RtType::Any)),
        Value::Tuple(items) => RtType::Tuple(
            items
                .iter()
                .map(|item| type_already(interp, item))
                .collect(),
        ),
        value => interp.type_of(value),
    }
}

/// Makes each integer literal among `items`, which go into a list of `elem`s,
/// an integer of that type. A literal left without one would take the type of
/// whatever it is used with, though the list says it has its own.
fn give_integers_a_width(elem: &ListElem, items: &mut [Value]) {
    let ListElem::Typed(ty) = elem else {
        return;
    };
    let RtType::Prim(PrimTy::Int(kind)) = **ty else {
        return;
    };
    for item in items {
        if let Value::Int(int @ IntValue::Untyped(_)) = item
            && let Some(typed) = IntValue::as_type(int.to_i128(), kind)
        {
            *int = typed;
        }
    }
}

/// Gives the numbers of `list`, if its type isn't decided yet and its items
/// are all numbers that convert to the number type `want`, that type, making
/// it a `[want]`. Whether it did.
fn retype_undecided_numbers(list: &Arc<Mutex<ListData>>, want: &RtType) -> bool {
    if !matches!(want, RtType::Prim(PrimTy::Int(_) | PrimTy::Float(_))) {
        return false;
    }
    let mut data = lock(list);
    if data.elem != ListElem::Unset || data.items.is_empty() {
        return false;
    }
    let retyped: Option<Vec<Value>> = data
        .items
        .iter()
        .map(|item| convert_number(item, want))
        .collect();
    let Some(retyped) = retyped else {
        return false;
    };
    data.items = retyped;
    data.elem = ListElem::Typed(Arc::new(want.clone()));
    true
}

/// `value` as the number type `ty`: an integer that fits an integer type, or
/// a float rounded to a float type. `None` for anything else.
fn convert_number(value: &Value, ty: &RtType) -> Option<Value> {
    match (value, ty) {
        (Value::Int(int), RtType::Prim(PrimTy::Int(kind))) => {
            IntValue::as_type(int.to_i128(), *kind).map(Value::Int)
        }
        (Value::Float(float), RtType::Prim(PrimTy::Float(kind))) => {
            Some(Value::Float(float.as_type(*kind)))
        }
        _ => None,
    }
}

/// `item` as a list of `elem`s holds it, if it is a number already of that
/// type, or an untyped integer for a list of `i64`s. `None` is for anything
/// else, which takes the full check of [`Interp::admit`].
#[inline]
pub(crate) fn admitted_number(elem: &ListElem, item: &Value) -> Option<Value> {
    let ListElem::Typed(ty) = elem else {
        return None;
    };
    match (item, &**ty) {
        (Value::Int(IntValue::Untyped(int)), RtType::Prim(PrimTy::Int(IntKind::I64))) => {
            Some(Value::Int(IntValue::I64(*int)))
        }
        _ => is_exact_number(item, ty).then(|| item.clone()),
    }
}

/// The pointer `value` as one to the type a `*T` written as `ty` points at,
/// or `None` if it already is one, `ty` is `*_`, or either isn't a pointer.
/// Any pointer can become a pointer to anything: the program vouches for
/// what is there.
fn retype_pointer(value: &Value, ty: &RtType) -> Option<Value> {
    let (Some(pointer), RtType::Ptr(pointee)) = (value.as_pointer(), ty) else {
        return None;
    };
    let typed = pointer.typed(Pointee::of(pointee));
    (typed.pointee != pointer.pointee).then(|| value.with_pointer(typed))
}

/// Whether a list whose elements are `have` passes where `[want]` is
/// written: the same type, but for parts of `want` written `_`. Functions
/// match any function, and structs and enums by their definition, as
/// elsewhere.
fn elem_matches(want: &RtType, have: &RtType) -> bool {
    match (want, have) {
        (RtType::Any, _) => true,
        (RtType::Prim(a), RtType::Prim(b)) => a == b,
        (RtType::Unit, RtType::Unit) | (RtType::Ptr(_), RtType::Ptr(_)) => true,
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

/// Whether `value` is a number already of exactly the number type `ty`, so a
/// `check` of it changes nothing. This is the common case (an `i64` argument to
/// an `i64` parameter on every call) and a plain enum comparison. An untyped
/// literal is never exact: it always takes the target type, even `i64`.
#[inline]
pub(crate) fn is_exact_number(value: &Value, ty: &RtType) -> bool {
    match (value, ty) {
        (Value::Int(int), RtType::Prim(PrimTy::Int(target))) => {
            int.kind() == *target && !int.is_untyped()
        }
        (Value::Float(float), RtType::Prim(PrimTy::Float(target))) => float.kind() == *target,
        _ => false,
    }
}
