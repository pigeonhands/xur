//! Checking values against the types written in the source.
//!
//! `check_type` returns `Ok(None)` when the value already matches, and
//! `Ok(Some(coerced))` when it was converted to match — currently only
//! Record → Adt coercion for JSON-parsed values assigned to typed structs.
//!
//! Missing fields whose type is `Option` are filled with `None` unless the
//! struct is marked `#[coerce(strict)]`.

use crate::interp::Interp;
use xur_ast::MetaItemKind;
use xur_bytecode::{PrimTy, RtType};
use xur_resolve::{DefId, DefKind};
use xur_runtime::{IntValue, RunResult, RuntimeError, Value};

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
        if let Some(coerced) = self.try_coerce(value, ty)? {
            return Ok(Some(coerced));
        }
        let found = match value {
            Value::Int(i) if matches!(ty, RtType::Prim(PrimTy::Int(_))) => i.to_string(),
            other => self.describe_type(other),
        };
        Err(RuntimeError::new(format!("expected `{ty}`, found {found}")))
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
        let found = match value {
            Value::Int(i) if matches!(ty, RtType::Prim(PrimTy::Int(_))) => i.to_string(),
            other => self.describe_type(other),
        };
        Err(RuntimeError::new(format!("expected `{ty}`, found {found}")))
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
        // Fast path: already exactly this type (the common case — e.g. an `i64`
        // arg to an `i64` parameter on every call), a plain enum comparison.
        if i.kind() == *target {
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
        let RtType::Adt { def, name } = ty else {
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
        let Some(attrs) = self.shared.ctor_attrs(def) else {
            return false;
        };
        attrs.iter().any(|attr| {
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
        })
    }

    fn has_type(&self, value: &Value, ty: &RtType) -> bool {
        match (ty, value) {
            (RtType::Any, _) => true,
            (RtType::Prim(p), v) => Self::prim_matches(*p, v),
            (RtType::Unit, Value::Unit)
            | (RtType::Ptr, Value::Ptr(_))
            | (RtType::List, Value::List(_)) => true,
            (RtType::Tuple(tys), Value::Tuple(items)) => {
                tys.len() == items.len()
                    && tys
                        .iter()
                        .zip(items.iter())
                        .all(|(ty, item)| self.has_type(item, ty))
            }
            (RtType::Adt { def, .. }, Value::Adt(adt)) => {
                let program = self.shared.program();
                let ctor = program.resolutions().defs.get(adt.ctor);
                let ty = match ctor.kind {
                    DefKind::Variant => ctor.parent,
                    _ => Some(adt.ctor),
                };
                ty == Some(*def)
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
}
