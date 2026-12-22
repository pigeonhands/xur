//! `as` between a `#[repr(..)]` enum and integers: a variant converts to
//! its discriminant, and an integer to the first variant declared with
//! that value.

use xur_bytecode::{PrimTy, RtType};
use xur_resolve::{DefId, DefKind, Namespace, Res};
use xur_runtime::{IntValue, RunResult, RuntimeError, Value};

use crate::interp::Interp;

impl Interp<'_> {
    /// `value as ty`, if it's a repr enum's variant cast to an integer type
    /// or an integer cast to a repr enum; `None` if it's neither.
    pub(crate) fn cast_repr(&self, value: &Value, ty: &RtType) -> RunResult<Option<Value>> {
        match (value, ty) {
            (Value::Adt(adt), RtType::Prim(PrimTy::Int(kind))) => {
                let Some(Value::Int(n)) = self.coerce_repr(value) else {
                    return Ok(None);
                };
                match IntValue::as_type(n.to_i128(), *kind) {
                    Some(n) => Ok(Some(Value::Int(n))),
                    None => Err(RuntimeError::new(format!(
                        "`{}` is {n}, which doesn't fit in `{ty}`",
                        self.variant_name(adt.ctor)
                    ))),
                }
            }
            (Value::Int(n), RtType::Adt { def, name, .. }) => {
                let program = self.shared.program();
                let resolutions = program.resolutions();
                let variants: Vec<DefId> = resolutions
                    .scope_entries(*def, Namespace::Value)
                    .into_iter()
                    .filter_map(|(_, res)| match res {
                        Res::Def(DefKind::Variant, variant) => Some(variant),
                        _ => None,
                    })
                    .filter(|&variant| resolutions.repr_value_of(variant).is_some())
                    .collect();
                // Not a repr enum: the usual error.
                if variants.is_empty() {
                    return Ok(None);
                }
                // Variants may share a value: the one declared first, which
                // has the lowest id, is the one the number stands for.
                let found = variants
                    .into_iter()
                    .filter(|&variant| {
                        resolutions.repr_value_of(variant).map(i128::from) == Some(n.to_i128())
                    })
                    .min();
                match found {
                    Some(variant) => Ok(Some(Value::adt(variant, Vec::new()))),
                    None => Err(RuntimeError::new(format!("no variant of `{name}` is {n}"))),
                }
            }
            _ => Ok(None),
        }
    }

    /// `Enum::Variant`, for messages.
    fn variant_name(&self, variant: DefId) -> String {
        let program = self.shared.program();
        let defs = &program.resolutions().definitions();
        let data = defs.get(variant);
        match data.parent {
            Some(parent) => format!("{}::{}", defs.get(parent).name, data.name),
            None => data.name.to_string(),
        }
    }
}
