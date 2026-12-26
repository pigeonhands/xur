//! Assigning to a variable without a written type, which keeps the type of the
//! value it holds.

use xur_bytecode::RtType;
use xur_runtime::{IntValue, ListElem, Pointee, RunResult, RuntimeError, RuntimeErrorKind, Value};

use crate::interp::Interp;

impl Interp<'_> {
    /// `value` as a variable now holding `current` stores it: of the same
    /// type. A number is converted, as where its type is written: an integer
    /// has to fit, and a float is rounded. A record takes the struct's type,
    /// and a struct becomes a record. Anything else of another type raises.
    ///
    /// Lists compare by what they hold, structs and enums by their definition
    /// (`None` may become `Some(5)`), and functions are all alike.
    /// `may_be_unset` says a `()` is there because the variable was declared
    /// without a value.
    #[inline]
    pub(crate) fn keep_type(
        &self,
        current: &Value,
        value: Value,
        may_be_unset: bool,
    ) -> RunResult<Value> {
        match (current, &value) {
            // An integer literal takes the type of the first typed integer.
            (Value::Int(IntValue::Untyped(_)), Value::Int(_)) => Ok(value),
            (Value::Int(held), Value::Int(int))
                if held.kind() == int.kind() && !int.is_untyped() =>
            {
                Ok(value)
            }
            (Value::Float(held), Value::Float(float)) => {
                Ok(Value::Float(float.as_type(held.kind())))
            }
            (Value::Bool(_), Value::Bool(_)) | (Value::Str(_), Value::Str(_)) => Ok(value),
            _ => self.keep_type_slow(current, value, may_be_unset),
        }
    }

    #[cold]
    fn keep_type_slow(
        &self,
        current: &Value,
        value: Value,
        may_be_unset: bool,
    ) -> RunResult<Value> {
        if may_be_unset && matches!(current, Value::Unit) {
            return Ok(value);
        }
        if let (Value::Int(held), Value::Int(int)) = (current, &value) {
            return match IntValue::as_type(int.to_i128(), held.kind()) {
                Some(int) => Ok(Value::Int(int)),
                None => Err(self.type_error(&value, &held.rt_type())),
            };
        }
        // A pointer still points at what it did, and one to something unknown
        // takes the type of the first that says.
        if let (Some(held), Some(pointer)) = (current.as_pointer(), value.as_pointer()) {
            let typed = pointer.typed(held.pointee);
            return if pointer.pointee == Pointee::Unknown || pointer.pointee == typed.pointee {
                Ok(value.with_pointer(typed))
            } else {
                Err(self.changes_type_error(current, &value))
            };
        }
        if self.is_same_type(current, &value) {
            return Ok(value);
        }
        // A record given to a struct's variable, or the other way round.
        let converts = matches!(
            (current, &value),
            (Value::Adt(_), Value::Record(_)) | (Value::Record(_), Value::Adt(_))
        );
        if converts
            && let Some(converted) = self.strict_check_type(&value, &self.type_of(current))?
        {
            return Ok(converted);
        }
        Err(self.changes_type_error(current, &value))
    }

    /// Whether `a` and `b` are of one type, as far as a variable keeps it.
    fn is_same_type(&self, a: &Value, b: &Value) -> bool {
        let is_function = |value: &Value| {
            matches!(
                value,
                Value::Fn(_) | Value::Ctor(_) | Value::NativeFn(_) | Value::Closure(_)
            )
        };
        match (a, b) {
            (Value::Adt(a), Value::Adt(b)) => {
                a.ctor == b.ctor || self.ctor_facts(a.ctor).ty == self.ctor_facts(b.ctor).ty
            }
            (Value::List(a), Value::List(b)) => match (self.list_elem(a), self.list_elem(b)) {
                (ListElem::Typed(a), ListElem::Typed(b)) => {
                    a == b || matches!((&*a, &*b), (RtType::Ptr(_), RtType::Ptr(_)))
                }
                // Empty, so it can still become a list of anything.
                (ListElem::Unset, _) | (_, ListElem::Unset) => true,
                // A list that holds values of any type.
                (ListElem::Untyped, _) => true,
                (ListElem::Typed(_), ListElem::Untyped) => false,
            },
            (Value::Tuple(a), Value::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(a, b)| self.is_same_type(a, b))
            }
            (a, b) if is_function(a) => is_function(b),
            // What a native type's value or a record is of.
            (
                Value::Native(_) | Value::NativeEnum(_) | Value::Record(_),
                Value::Native(_) | Value::NativeEnum(_) | Value::Record(_),
            ) => self.type_of(a) == self.type_of(b),
            // Numbers in a tuple match whatever their width.
            _ => std::mem::discriminant(a) == std::mem::discriminant(b),
        }
    }

    fn changes_type_error(&self, current: &Value, value: &Value) -> RuntimeError {
        let name = |value: &Value| match self.type_of(value) {
            RtType::Any => value.kind().to_owned(),
            ty => format!("`{ty}`"),
        };
        let hint = if matches!((current, value), (Value::Int(_), Value::Float(_))) {
            "make that a float, as in `0.0`"
        } else {
            "`let` it again, or declare it `let x: _`"
        };
        RuntimeError::of_kind(
            RuntimeErrorKind::Type,
            format!(
                "expected {}, found {}: a variable keeps the type of its first value; {hint}",
                name(current),
                name(value),
            ),
        )
    }
}
