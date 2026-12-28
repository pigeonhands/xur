//! The common case of reading and writing a struct's fields and a list's
//! items: a number or a bool, where compiled code expects one.
//!
//! Each of these does exactly what the full helper for the same instruction
//! would (see [`ops`](super::ops)), or changes nothing and answers 0, on which
//! compiled code calls the full one. So none of them raises, runs a script's
//! code or drops a value that owns anything, and none needs `guarded`.

use super::*;
use xur_bytecode::FieldSlot;
use xur_resolve::{PrimTy, RtType};
use xur_runtime::{ListElem, lock};

/// Reads the field `slot` caches the place of from the struct at `base`, as
/// a cell of `kind` in `*result`.
pub(super) extern "C" fn read_field(
    base: *const u8,
    slot: *const u8,
    result: *mut i64,
    kind: u32,
) -> u8 {
    // SAFETY: `base` is a live borrowed `*const Value`, and `slot` the
    // instruction's `FieldSlot`, in the function the JIT keeps alive as long
    // as its code.
    let (base, slot) = unsafe { (&*(base as *const Value), &*(slot as *const FieldSlot)) };
    let Value::Adt(adt) = base else { return 0 };
    let value = slot
        .index_for(adt.ctor)
        .and_then(|index| adt.fields.get(index));
    // SAFETY: `result` is the caller's result cell.
    unsafe { give(value, result, kind) }
}

/// Sets the field `slot` caches the place of in the struct at `base`, if no
/// other value shares the struct, to the number or bool in a cell of `kind`.
pub(super) extern "C" fn write_field(
    interp: *mut u8,
    base: *mut u8,
    slot: *const u8,
    bits: i64,
    kind: u32,
) -> u8 {
    // SAFETY: `interp` is the live `*mut Interp`. `base` is a register's own
    // live slot, which nothing else refers to during the call. `slot` is as in
    // `read_field`.
    let (interp, base, slot) = unsafe {
        (
            &*(interp as *const Interp),
            &mut *(base as *mut Value),
            &*(slot as *const FieldSlot),
        )
    };
    let Value::Adt(adt) = base else { return 0 };
    let ctor = adt.ctor;
    let field = slot
        .index_for(ctor)
        .and_then(|index| Some((index, Arc::get_mut(adt)?.fields.get_mut(index)?)));
    let Some((index, field)) = field else {
        return 0;
    };
    let types = interp.field_type_cache.borrow();
    let Some(ty) = types.get(ctor).and_then(|types| types.get(index)) else {
        return 0;
    };
    // SAFETY: the JIT passes a cell that isn't a heap one.
    let value = unsafe { rebuild_value(bits, kind) };
    let value = match ty {
        Some(ty) => as_written(value, ty),
        None => Some(value),
    };
    replace(field, value)
}

/// Reads item `index` of the list at `base`, as a cell of `kind` in
/// `*result`.
pub(super) extern "C" fn read_item(base: *const u8, index: i64, result: *mut i64, kind: u32) -> u8 {
    // SAFETY: `base` is a live borrowed `*const Value`.
    let Value::List(list) = (unsafe { &*(base as *const Value) }) else {
        return 0;
    };
    let items = lock(list);
    let item = usize::try_from(index)
        .ok()
        .and_then(|index| items.get(index));
    // SAFETY: `result` is the caller's result cell.
    unsafe { give(item, result, kind) }
}

/// Sets item `index` of the list at `base` to the number or bool in a cell
/// of `kind`, if the list has a type.
pub(super) extern "C" fn write_item(base: *const u8, index: i64, bits: i64, kind: u32) -> u8 {
    // SAFETY: `base` is a live borrowed `*const Value`.
    let Value::List(list) = (unsafe { &*(base as *const Value) }) else {
        return 0;
    };
    let mut list = lock(list);
    let list = &mut *list;
    let ListElem::Typed(ty) = &list.elem else {
        return 0;
    };
    let item = usize::try_from(index)
        .ok()
        .and_then(|index| list.items.get_mut(index));
    let Some(item) = item else { return 0 };
    // SAFETY: the JIT passes a cell that isn't a heap one.
    replace(item, as_written(unsafe { rebuild_value(bits, kind) }, ty))
}

/// Adds the number or bool in a cell of `kind` to the list at `base`, if the
/// list has a type and its method `sym` is the one that does that.
pub(super) extern "C" fn push_item(
    interp: *mut u8,
    base: *const u8,
    sym: u32,
    bits: i64,
    kind: u32,
) -> u8 {
    // SAFETY: `interp` is the live `*mut Interp`.
    if !is_list_push(unsafe { &*(interp as *const Interp) }, sym) {
        return 0;
    }
    // SAFETY: `base` is a live borrowed `*const Value`.
    let Value::List(list) = (unsafe { &*(base as *const Value) }) else {
        return 0;
    };
    let mut list = lock(list);
    let ListElem::Typed(ty) = &list.elem else {
        return 0;
    };
    // SAFETY: the JIT passes a cell that isn't a heap one.
    match as_written(unsafe { rebuild_value(bits, kind) }, ty) {
        Some(item) => {
            list.items.push(item);
            1
        }
        None => 0,
    }
}

/// Whether a list's method `sym` adds an item to its end. The host can
/// register another in its place at any time, so this is looked up again
/// whenever the registry has changed.
fn is_list_push(interp: &Interp, sym: u32) -> bool {
    let registry = &interp.shared.registry;
    let asked = (registry.epoch(), sym);
    if interp.list_push.get() == Some(asked) {
        return true;
    }
    let is_push = crate::jit_native_results::is_list_push(registry, Symbol::from_u32(sym));
    if is_push {
        interp.list_push.set(Some(asked));
    }
    is_push
}

/// Writes `value` to `*result` as a cell of `kind`, if there is one and it is
/// of that kind.
///
/// # Safety
/// `result` points at a result cell.
unsafe fn give(value: Option<&Value>, result: *mut i64, kind: u32) -> u8 {
    match value.and_then(|value| native_bits(value, cell_kind(kind))) {
        Some(bits) => {
            // SAFETY: by the caller's promise.
            unsafe { *result = bits };
            1
        }
        None => 0,
    }
}

/// `value` as one written as `ty` holds it, if it is a number or bool of that
/// type already, or an integer with no type yet that fits. `None` is for
/// anything else, which takes the full check.
fn as_written(value: Value, ty: &RtType) -> Option<Value> {
    match (&value, ty) {
        (Value::Bool(_), RtType::Prim(PrimTy::Bool)) => Some(value),
        (Value::Int(int), RtType::Prim(PrimTy::Int(kind))) if int.is_untyped() => {
            IntValue::as_type(int.to_i128(), *kind).map(Value::Int)
        }
        _ => crate::types::is_exact_number(&value, ty).then_some(value),
    }
}

/// Puts `value` in `place`, if there is one and what is there owns nothing.
fn replace(place: &mut Value, value: Option<Value>) -> u8 {
    match (&*place, value) {
        (Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::Unit, Some(value)) => {
            *place = value;
            1
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(list: &Value, index: i64, kind: CellKind) -> Option<i64> {
        let mut bits = 0;
        let list = std::ptr::from_ref(list).cast();
        (read_item(list, index, &mut bits, kind as u32) == 1).then_some(bits)
    }

    fn set_item(list: &Value, index: i64, bits: i64, kind: CellKind) -> bool {
        write_item(std::ptr::from_ref(list).cast(), index, bits, kind as u32) == 1
    }

    fn typed(items: Vec<Value>, ty: PrimTy) -> Value {
        let elem = ListElem::Typed(Arc::new(RtType::Prim(ty)));
        Value::List(Arc::new(std::sync::Mutex::new(xur_runtime::ListData {
            elem,
            items,
        })))
    }

    #[test]
    fn items_of_the_kind_asked_for_are_read() {
        let list = Value::list(vec![Value::int(4), Value::Bool(true), Value::str("a")]);
        assert_eq!(item(&list, 0, CellKind::I64), Some(4));
        assert_eq!(item(&list, 0, CellKind::U8), None);
        assert_eq!(item(&list, 1, CellKind::Bool), Some(1));
        assert_eq!(item(&list, 2, CellKind::I64), None);
        assert_eq!(item(&list, 3, CellKind::I64), None);
        assert_eq!(item(&list, -1, CellKind::I64), None);
        assert_eq!(item(&Value::int(1), 0, CellKind::I64), None);
    }

    #[test]
    fn items_are_set_only_as_the_lists_own_type() {
        let list = typed(vec![Value::Int(IntValue::U8(1))], PrimTy::Int(IntKind::U8));
        assert!(set_item(&list, 0, 7, CellKind::U8));
        assert!(set_item(&list, 0, 9, CellKind::UntypedInt));
        assert_eq!(item(&list, 0, CellKind::U8), Some(9));
        assert!(!set_item(&list, 0, 300, CellKind::UntypedInt));
        assert!(!set_item(&list, 0, 7, CellKind::I64));
        assert!(!set_item(&list, 1, 7, CellKind::U8));
        assert_eq!(item(&list, 0, CellKind::U8), Some(9));
        // The full access decides what a list with no type yet holds.
        let undecided = Value::list(vec![Value::untyped_int(1)]);
        assert!(!set_item(&undecided, 0, 7, CellKind::I64));
    }
}
