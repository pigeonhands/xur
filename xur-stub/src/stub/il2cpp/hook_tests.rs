//! What a method hook's callback sees and does, by the managed types of the
//! method: each argument's value, the bits a replaced argument is passed as,
//! and the return value an override or the original gives. The hooks are
//! real ones on functions of this file, compiled as a method's code is: the
//! parameters (`this` first), then a trailing `MethodInfo*`.

use std::hint::black_box;
use std::sync::atomic::{AtomicI64, Ordering};

use hao_il2cpp_runtime::element;
use xur_runtime::convert::into_value;
use xur_runtime::{FloatValue, Value};
use xur_vm::Vm;

use super::types::XurUnityObject;
use crate::stub::native_hook::test_scripts::{load, run_main};

/// One parameter of a described method.
#[derive(Clone, Copy)]
struct Parameter {
    name: &'static str,
    /// The `Il2CppTypeEnum` value of its type.
    element: i32,
}

/// A method as its metadata describes it.
struct Method {
    signature: &'static str,
    is_instance: bool,
    parameters: &'static [Parameter],
    return_element: i32,
}

/// The register a method's return value is in.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum ReturnRegister {
    Nothing,
    Integer,
    Pointer,
    Single,
    Double,
}

/// A return value's bits, in the register it is returned in.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Returned {
    /// `rax`.
    Integer(u64),
    /// `xmm0`'s low 64 bits.
    Float(u64),
}

/// The hook path these tests characterise.
mod path {
    use super::super::hook::{
        ScriptHook, marshal_arg, marshal_call_result, return_class, value_to_return,
        write_arg_to_regs,
    };
    use super::{Method, ReturnRegister, Returned};
    use hao_il2cpp_runtime as rt;
    use hooking::{DispatchResult, ReturnClass, ReturnValue};
    use std::ptr::NonNull;
    use xur_runtime::Value;
    use xur_runtime::convert::ConvertCx;

    fn type_info(element: i32) -> rt::TypeInfo {
        rt::TypeInfo {
            element,
            value_type: false,
            is_enum: false,
            byref: false,
            namespace: "",
            name: "",
        }
    }

    fn is_float(element: i32) -> bool {
        matches!(element, rt::element::R4 | rt::element::R8)
    }

    /// A parameter of `element` type in the first register of its kind.
    fn first_register(element: i32) -> rt::GenericParam {
        rt::GenericParam {
            slot: if is_float(element) {
                rt::ParamSlot::FloatReg(0)
            } else {
                rt::ParamSlot::IntReg(0)
            },
            type_info: type_info(element),
            name: "value".to_owned(),
        }
    }

    /// Runs `inspect` on saved registers whose first integer and first float
    /// register both hold `bits`, and gives what they hold afterwards.
    fn with_registers<T>(
        bits: u64,
        inspect: impl FnOnce(&hooking::SavedRegs) -> T,
    ) -> (T, u64, u64) {
        let mut int_regs = [0u64; hooking::hooks::INT_ARG_REGS];
        let mut sse_regs = [[0u8; 16]; hooking::hooks::SSE_ARG_REGS];
        int_regs[0] = bits;
        sse_regs[0][..8].copy_from_slice(&bits.to_le_bytes());
        // SAFETY: the arrays are as long as the accessors index and outlive
        // the registers made from them.
        let regs =
            unsafe { hooking::SavedRegs::from_raw(int_regs.as_mut_ptr(), sse_regs.as_mut_ptr()) };
        let result = inspect(&regs);
        let float = u64::from_le_bytes(sse_regs[0][..8].try_into().unwrap());
        (result, int_regs[0], float)
    }

    /// What a callback sees for an argument of `element` type whose register
    /// holds `bits`.
    pub(super) fn argument_value(cx: &dyn ConvertCx, element: i32, bits: u64) -> Value {
        let parameter = first_register(element);
        with_registers(bits, |regs| marshal_arg(cx, regs, &parameter).unwrap()).0
    }

    /// The bits an argument of `element` type is passed as once a callback
    /// has replaced it with `value`; `None` if the argument is left as it
    /// was.
    pub(super) fn argument_bits(element: i32, value: &Value) -> Option<u64> {
        const UNTOUCHED: u64 = 0xdead_beef_dead_beef;
        let parameter = first_register(element);
        let ((), integer, float) =
            with_registers(UNTOUCHED, |regs| write_arg_to_regs(regs, &parameter, value));
        let bits = if is_float(element) { float } else { integer };
        match element {
            // Only the low half of the register is the `float`.
            rt::element::R4 if bits as u32 != UNTOUCHED as u32 => Some(bits & 0xffff_ffff),
            rt::element::R4 => None,
            _ if bits != UNTOUCHED => Some(bits),
            _ => None,
        }
    }

    /// The register a method returning `element` returns in.
    pub(super) fn return_register(element: i32) -> ReturnRegister {
        match return_class(element) {
            ReturnClass::Void => ReturnRegister::Nothing,
            ReturnClass::Int => ReturnRegister::Integer,
            ReturnClass::Ptr => ReturnRegister::Pointer,
            ReturnClass::F32 => ReturnRegister::Single,
            ReturnClass::F64 => ReturnRegister::Double,
            other => panic!("{other:?}"),
        }
    }

    /// What a method returning `element` returns when a callback overrides
    /// its result with `value`.
    pub(super) fn override_bits(element: i32, value: Value) -> Returned {
        match value_to_return(value, element).unwrap() {
            ReturnValue::Void => Returned::Integer(0),
            ReturnValue::Int(bits) => Returned::Integer(bits),
            ReturnValue::Ptr(address) => Returned::Integer(address as u64),
            ReturnValue::F32(value) => Returned::Float(u64::from(value.to_bits())),
            ReturnValue::F64(value) => Returned::Float(value.to_bits()),
            other => panic!("{other:?}"),
        }
    }

    /// What `ctx.call()` gives a callback when the original, returning
    /// `element`, returned `returned`.
    pub(super) fn result_value(cx: &dyn ConvertCx, element: i32, returned: Returned) -> Value {
        let returned = match (return_class(element), returned) {
            (ReturnClass::Void, _) => ReturnValue::Void,
            (ReturnClass::Int, Returned::Integer(bits)) => ReturnValue::Int(bits),
            (ReturnClass::Ptr, Returned::Integer(bits)) => ReturnValue::Ptr(bits as usize),
            (ReturnClass::F32, Returned::Float(bits)) => {
                ReturnValue::F32(f32::from_bits(bits as u32))
            }
            (ReturnClass::F64, Returned::Float(bits)) => ReturnValue::F64(f64::from_bits(bits)),
            (class, returned) => panic!("{class:?} is not returned as {returned:?}"),
        };
        marshal_call_result(cx, returned, element).unwrap()
    }

    /// An applied hook.
    pub(super) struct Applied(hooking::SavedRegisterHook<'static>);

    impl Applied {
        pub(super) fn remove(mut self) {
            // SAFETY: no call of the target is running.
            unsafe { self.0.remove_hook() }.unwrap();
        }
    }

    /// Hooks the function at `target`, which is `method`'s compiled code,
    /// with the script `callback`.
    pub(super) fn hook(
        target: *mut u8,
        method: &Method,
        handle: xur_vm::SharedHandle,
        callback: Value,
    ) -> Applied {
        // Each parameter takes the next register of its kind.
        let mut integers = 0u8;
        let mut floats = 0u8;
        let mut params = Vec::new();
        let mut place = |name: &str, element: i32| {
            let slot = if is_float(element) {
                floats += 1;
                rt::ParamSlot::FloatReg(floats - 1)
            } else {
                integers += 1;
                rt::ParamSlot::IntReg(integers - 1)
            };
            params.push(rt::GenericParam {
                slot,
                type_info: type_info(element),
                name: name.to_owned(),
            });
        };
        if method.is_instance {
            place("this", rt::element::OBJECT);
        }
        for parameter in method.parameters {
            place(parameter.name, parameter.element);
        }
        let meta = rt::GenericHookMeta {
            params,
            return_type: type_info(method.return_element),
            return_through_pointer: false,
            is_instance: method.is_instance,
            signature: method.signature.to_owned(),
        };
        let script_hook = ScriptHook::new(
            handle,
            callback,
            method.signature.to_owned(),
            method.return_element,
        );
        // SAFETY: `target` is a function of this file taking `method`'s
        // parameters, all in registers.
        let mut hook = unsafe {
            hooking::HookBuilder::at(NonNull::new(target.cast()).unwrap()).detour_save_registers_fn(
                move |dispatch| -> DispatchResult {
                    script_hook.dispatch(dispatch.original.as_ptr() as usize, &meta, dispatch.regs)
                },
            )
        }
        .unwrap();
        // SAFETY: as above.
        unsafe { hook.apply_hook() }.unwrap();
        Applied(hook)
    }
}

/// What every script here starts with. The stub's modules register their
/// types when a program first looks inside them, which `modules` does.
const MODULES: &str = "use std::cell;\nuse std::stub::hooking;\nuse std::stub::il2cpp;\n\
    fn modules() { let _ = il2cpp::loaded; let _ = hooking::Skip; }\n";

/// A VM for conversions that need one.
fn any_vm() -> Vm {
    load(&format!("{MODULES}fn main() {{}}"))
}

fn object_address(value: &Value) -> Option<usize> {
    match value {
        Value::Native(native) => native.with(|object: &XurUnityObject| object.address()),
        _ => None,
    }
}

const OBJECT_ELEMENTS: [i32; 6] = [
    element::STRING,
    element::CLASS,
    element::OBJECT,
    element::GENERICINST,
    element::SZARRAY,
    element::ARRAY,
];

#[test]
fn an_integer_argument_is_read_at_the_width_and_sign_of_its_type() {
    let vm = any_vm();
    let cx = vm.shared_handle();
    // The bits above the type's width are whatever the caller left there.
    let cases: [(i32, u64, i64); 12] = [
        (element::I1, 0xffff_ffff_ffff_ff80, -128),
        (element::I1, 0x1234_5600_0000_017f, 127),
        (element::U1, 0x1234_5600_0000_01ff, 255),
        (element::I2, 0x1234_5600_0000_8000, -32768),
        (element::U2, 0x1234_5600_0001_ffff, 65535),
        (element::I4, 0x1234_5600_8000_0000, -2147483648),
        (element::I4, 0x0000_0000_0000_002a, 42),
        (element::U4, 0x1234_5600_ffff_ffff, 4294967295),
        (element::I8, 0xffff_ffff_ffff_fffe, -2),
        (element::I, 0xffff_ffff_ffff_fffd, -3),
        (element::CHAR, 0x41, 65),
        (element::PTR, 0x7f00_1234_5678, 0x7f00_1234_5678),
    ];
    for (element, bits, expected) in cases {
        assert_eq!(
            path::argument_value(&cx, element, bits),
            Value::int(expected),
            "element {element:#x}, bits {bits:#x}"
        );
    }
    assert_eq!(
        path::argument_value(&cx, element::U8, u64::MAX),
        Value::Int(u64::MAX.into())
    );
    assert_eq!(
        path::argument_value(&cx, element::BOOLEAN, 1),
        Value::Bool(true)
    );
    assert_eq!(
        path::argument_value(&cx, element::BOOLEAN, 0),
        Value::Bool(false)
    );
}

#[test]
fn a_float_argument_is_read_at_its_width() {
    let vm = any_vm();
    let cx = vm.shared_handle();
    // The upper half of the register is not part of a `float`.
    let single = 0xffff_ffff_0000_0000 | u64::from(1.5f32.to_bits());
    assert_eq!(
        path::argument_value(&cx, element::R4, single),
        Value::Float(FloatValue::F32(1.5))
    );
    assert_eq!(
        path::argument_value(&cx, element::R8, (-2.25f64).to_bits()),
        Value::Float(FloatValue::F64(-2.25))
    );
}

#[test]
fn an_object_argument_of_every_reference_type_is_an_object_value() {
    let vm = any_vm();
    let cx = vm.shared_handle();
    for element in OBJECT_ELEMENTS {
        let value = path::argument_value(&cx, element, 0x5000);
        assert_eq!(object_address(&value), Some(0x5000), "element {element:#x}");
        let null = path::argument_value(&cx, element, 0);
        assert_eq!(object_address(&null), Some(0), "element {element:#x}");
    }
}

#[test]
fn a_replaced_argument_is_passed_in_the_bits_of_its_type() {
    let vm = any_vm();
    let cx = vm.shared_handle();
    for element in [element::I4, element::I8, element::U8, element::I] {
        assert_eq!(
            path::argument_bits(element, &Value::int(7)),
            Some(7),
            "element {element:#x}"
        );
    }
    assert_eq!(
        path::argument_bits(element::I8, &Value::int(-2)),
        Some(-2i64 as u64)
    );
    assert_eq!(
        path::argument_bits(element::BOOLEAN, &Value::Bool(true)).map(|bits| bits & 0xff),
        Some(1)
    );
    assert_eq!(
        path::argument_bits(element::BOOLEAN, &Value::Bool(false)).map(|bits| bits & 0xff),
        Some(0)
    );
    // A float parameter takes a float or an integer, at its own width.
    assert_eq!(
        path::argument_bits(element::R4, &Value::float(1.5)),
        Some(u64::from(1.5f32.to_bits()))
    );
    assert_eq!(
        path::argument_bits(element::R4, &Value::int(3)),
        Some(u64::from(3.0f32.to_bits()))
    );
    assert_eq!(
        path::argument_bits(element::R8, &Value::float(1.5)),
        Some(1.5f64.to_bits())
    );
    assert_eq!(
        path::argument_bits(element::R8, &Value::int(3)),
        Some(3.0f64.to_bits())
    );
    // An object parameter takes an object, by its address.
    let object = into_value(&cx, XurUnityObject::at(0x6000)).unwrap();
    for element in OBJECT_ELEMENTS {
        assert_eq!(
            path::argument_bits(element, &object),
            Some(0x6000),
            "element {element:#x}"
        );
    }
    let null = into_value(&cx, XurUnityObject::NULL).unwrap();
    assert_eq!(path::argument_bits(element::OBJECT, &null), Some(0));
    // A value of no kind an argument can be is not written.
    assert_eq!(path::argument_bits(element::I4, &Value::str("seven")), None);
    assert_eq!(path::argument_bits(element::R8, &Value::str("seven")), None);
    assert_eq!(path::argument_bits(element::R4, &Value::Bool(true)), None);
}

#[test]
fn the_return_register_follows_the_managed_return_type() {
    use ReturnRegister::{Double, Integer, Nothing, Pointer, Single};
    assert_eq!(path::return_register(element::VOID), Nothing);
    assert_eq!(path::return_register(element::R4), Single);
    assert_eq!(path::return_register(element::R8), Double);
    for element in OBJECT_ELEMENTS {
        assert_eq!(path::return_register(element), Pointer, "{element:#x}");
    }
    for element in [
        element::BOOLEAN,
        element::CHAR,
        element::I1,
        element::U1,
        element::I2,
        element::U2,
        element::I4,
        element::U4,
        element::I8,
        element::U8,
        element::I,
        element::U,
        element::PTR,
    ] {
        assert_eq!(path::return_register(element), Integer, "{element:#x}");
    }
}

#[test]
fn an_override_is_returned_in_the_register_of_the_return_type() {
    let vm = any_vm();
    let cx = vm.shared_handle();
    let integer = |element, value| match path::override_bits(element, value) {
        Returned::Integer(bits) => bits,
        Returned::Float(bits) => panic!("float {bits:#x}"),
    };
    assert_eq!(integer(element::I4, Value::int(7)), 7);
    assert_eq!(integer(element::I8, Value::int(-2)), -2i64 as u64);
    assert_eq!(integer(element::I4, Value::int(-2)) as u32, -2i32 as u32);
    assert_eq!(integer(element::BOOLEAN, Value::Bool(true)) & 0xff, 1);
    assert_eq!(integer(element::BOOLEAN, Value::Bool(false)) & 0xff, 0);
    // A void method returns nothing, whatever the override.
    assert_eq!(
        path::override_bits(element::VOID, Value::Unit),
        Returned::Integer(0)
    );
    // `()` and `Skip` return zero from a method that returns a value.
    assert_eq!(integer(element::I4, Value::Unit), 0);
    let skip = into_value(&cx, crate::stub::hooking::XurSkip).unwrap();
    assert_eq!(integer(element::I4, skip.clone()), 0);
    assert_eq!(integer(element::OBJECT, skip), 0);
    // A float method takes a float or an integer, at its own width.
    assert_eq!(
        path::override_bits(element::R4, Value::float(1.5)),
        Returned::Float(u64::from(1.5f32.to_bits()))
    );
    assert_eq!(
        path::override_bits(element::R4, Value::int(2)),
        Returned::Float(u64::from(2.0f32.to_bits()))
    );
    assert_eq!(
        path::override_bits(element::R8, Value::float(1.5)),
        Returned::Float(1.5f64.to_bits())
    );
    assert_eq!(
        path::override_bits(element::R8, Value::int(2)),
        Returned::Float(2.0f64.to_bits())
    );
    // An object method returns an object's address, or an integer's.
    let object = into_value(&cx, XurUnityObject::at(0x6000)).unwrap();
    for element in OBJECT_ELEMENTS {
        assert_eq!(integer(element, object.clone()), 0x6000, "{element:#x}");
        assert_eq!(integer(element, Value::int(0x7000)), 0x7000, "{element:#x}");
    }
}

#[test]
fn the_originals_result_is_a_value_of_the_return_type() {
    let vm = any_vm();
    let cx = vm.shared_handle();
    let integer = |element, bits| path::result_value(&cx, element, Returned::Integer(bits));
    assert_eq!(integer(element::VOID, 0x1234), Value::Unit);
    assert_eq!(integer(element::BOOLEAN, 1), Value::Bool(true));
    assert_eq!(integer(element::BOOLEAN, 0), Value::Bool(false));
    // Only the type's own bits are the result.
    let cases: [(i32, u64, i64); 8] = [
        (element::I1, 0xffff_ff00_0000_0080, -128),
        (element::U1, 0xffff_ff00_0000_01ff, 255),
        (element::I2, 0xffff_ff00_0000_8000, -32768),
        (element::U2, 0xffff_ff00_0001_ffff, 65535),
        (element::I4, 0xffff_ff00_8000_0000, -2147483648),
        (element::U4, 0xffff_ff00_ffff_ffff, 4294967295),
        (element::I8, 0xffff_ffff_ffff_fffe, -2),
        (element::I, 0x7000, 0x7000),
    ];
    for (element, bits, expected) in cases {
        assert_eq!(integer(element, bits), Value::int(expected), "{element:#x}");
    }
    assert_eq!(integer(element::U8, u64::MAX), Value::Int(u64::MAX.into()));
    assert_eq!(
        path::result_value(
            &cx,
            element::R4,
            Returned::Float(u64::from(1.5f32.to_bits()))
        ),
        Value::Float(FloatValue::F32(1.5))
    );
    assert_eq!(
        path::result_value(&cx, element::R8, Returned::Float(2.5f64.to_bits())),
        Value::Float(FloatValue::F64(2.5))
    );
    for element in OBJECT_ELEMENTS {
        assert_eq!(
            object_address(&integer(element, 0x5000)),
            Some(0x5000),
            "{element:#x}"
        );
    }
}

/// The hook callback `main` returns, hooked on `target` as `method`.
fn hook(target: *mut u8, method: &Method, script: &str) -> (Vm, path::Applied) {
    let vm = load(&format!("{MODULES}{script}"));
    let callback = run_main(&vm);
    let applied = path::hook(target, method, vm.shared_handle(), callback);
    (vm, applied)
}

/// A method's trailing `MethodInfo*`, which the functions here ignore.
const METHOD_INFO: *const u8 = std::ptr::null();

const fn parameter(name: &'static str, element: i32) -> Parameter {
    Parameter { name, element }
}

#[inline(never)]
extern "C" fn weigh(count: i32, scale: f32, total: f64, id: i64, _method: *const u8) -> i32 {
    black_box(count + (scale * 10.0) as i32 + (total * 100.0) as i32 + (id as i32) * 1000)
}

const WEIGH: Method = Method {
    signature: "System.Int32 Scales::Weigh(System.Int32 count, System.Single scale, System.Double total, System.Int64 id)",
    is_instance: false,
    parameters: &[
        parameter("count", element::I4),
        parameter("scale", element::R4),
        parameter("total", element::R8),
        parameter("id", element::I8),
    ],
    return_element: element::I4,
};

#[test]
fn a_static_methods_arguments_are_read_by_index_and_by_name() {
    let (_vm, hook) = hook(
        weigh as *mut u8,
        &WEIGH,
        r#"
fn main() -> _ {
    |ctx| {
        let all = ctx.args();
        if ctx.arg(0) == -3 && ctx.arg("scale") == 0.5 && ctx.arg(2) == 0.25
            && ctx.arg("id") == 9 && all.len() == 4 && all[3] == 9
            && ctx.signature().contains("Scales::Weigh") {
            Some(77)
        } else {
            None
        }
    }
}
"#,
    );
    let call: extern "C" fn(i32, f32, f64, i64, *const u8) -> i32 = black_box(weigh);
    assert_eq!(call(-3, 0.5, 0.25, 9, METHOD_INFO), 77);
    // `None`: the original runs with its arguments.
    assert_eq!(call(1, 0.5, 0.25, 2, METHOD_INFO), 1 + 5 + 25 + 2000);
    hook.remove();
}

static HITS: AtomicI64 = AtomicI64::new(0);

#[inline(never)]
extern "C" fn take_hit(this: usize, amount: f32, source: usize, _method: *const u8) {
    HITS.fetch_add(
        black_box(this as i64 + (amount * 10.0) as i64 + source as i64 * 1000),
        Ordering::Relaxed,
    );
}

const TAKE_HIT: Method = Method {
    signature: "System.Void Player::TakeHit(System.Single amount, Game.Unit source)",
    is_instance: true,
    parameters: &[
        parameter("amount", element::R4),
        parameter("source", element::CLASS),
    ],
    return_element: element::VOID,
};

#[test]
fn an_instance_methods_arguments_start_with_this_and_can_be_replaced_or_the_call_skipped() {
    let (_vm, hook) = hook(
        take_hit as *mut u8,
        &TAKE_HIT,
        r#"
fn main() -> _ {
    |ctx| {
        let this = ctx.arg("this");
        if this.address() != ctx.arg(0).address() { return Some(hooking::Skip()); }
        if this.address() == 1 {
            // Skip the method.
            Some(hooking::Skip())
        } else if this.address() == 2 {
            // Double the damage, and say it came from `this`.
            ctx.set_arg("amount", ctx.arg("amount") * 2.0);
            ctx.set_arg(2, this);
            None
        } else {
            None
        }
    }
}
"#,
    );
    let call: extern "C" fn(usize, f32, usize, *const u8) = black_box(take_hit);
    call(1, 1.5, 7, METHOD_INFO);
    assert_eq!(HITS.swap(0, Ordering::Relaxed), 0);
    call(2, 1.5, 7, METHOD_INFO);
    assert_eq!(HITS.swap(0, Ordering::Relaxed), 2 + 30 + 2000);
    call(3, 1.5, 7, METHOD_INFO);
    assert_eq!(HITS.swap(0, Ordering::Relaxed), 3 + 15 + 7000);
    hook.remove();
}

static ROLLS: AtomicI64 = AtomicI64::new(0);

#[inline(never)]
extern "C" fn loot_roll(_this: usize, seed: i32, _method: *const u8) -> i32 {
    ROLLS.fetch_add(1, Ordering::Relaxed);
    black_box(seed % 10)
}

const LOOT_ROLL: Method = Method {
    signature: "System.Int32 Loot::Roll(System.Int32 seed)",
    is_instance: true,
    parameters: &[parameter("seed", element::I4)],
    return_element: element::I4,
};

#[test]
fn the_original_runs_once_from_the_callback_and_its_result_can_be_kept_or_replaced() {
    let (_vm, hook) = hook(
        loot_roll as *mut u8,
        &LOOT_ROLL,
        r#"
fn main() -> _ {
    |ctx| {
        if ctx.arg("seed") >= 100 {
            // The original runs with the replaced argument.
            ctx.set_arg("seed", ctx.arg("seed") - 100 + 3);
        }
        let result = ctx.call();
        if result != ctx.call() { return Some(-1); }
        if result < 2 { Some(5) } else { None }
    }
}
"#,
    );
    let call: extern "C" fn(usize, i32, *const u8) -> i32 = black_box(loot_roll);
    assert_eq!(call(1, 21, METHOD_INFO), 5);
    assert_eq!(ROLLS.swap(0, Ordering::Relaxed), 1);
    // `None` after `ctx.call()` returns what the original did, and does not
    // run it again.
    assert_eq!(call(1, 27, METHOD_INFO), 7);
    assert_eq!(ROLLS.swap(0, Ordering::Relaxed), 1);
    assert_eq!(call(1, 104, METHOD_INFO), 7);
    assert_eq!(ROLLS.swap(0, Ordering::Relaxed), 1);
    hook.remove();
}

#[inline(never)]
extern "C" fn speed(this: usize, _method: *const u8) -> f32 {
    black_box(this as f32 + 0.5)
}

#[inline(never)]
extern "C" fn distance(this: usize, _method: *const u8) -> f64 {
    black_box(this as f64 + 0.25)
}

#[inline(never)]
extern "C" fn is_alive(this: usize, _method: *const u8) -> bool {
    black_box(this > 100)
}

#[inline(never)]
extern "C" fn owner(this: usize, _method: *const u8) -> usize {
    black_box(this + 0x1000)
}

const fn getter(signature: &'static str, return_element: i32) -> Method {
    Method {
        signature,
        is_instance: true,
        parameters: &[],
        return_element,
    }
}

#[test]
fn a_float_a_bool_and_an_object_are_returned_as_the_method_returns_them() {
    let (_single_vm, single) = hook(
        speed as *mut u8,
        &getter("System.Single Unit::get_Speed()", element::R4),
        "fn main() -> _ { |ctx| if ctx.arg(0).address() == 1 { Some(2.5) } else if ctx.arg(0).address() == 2 { Some(ctx.call() * 2.0) } else { None } }",
    );
    let call: extern "C" fn(usize, *const u8) -> f32 = black_box(speed);
    assert_eq!(call(1, METHOD_INFO), 2.5);
    assert_eq!(call(2, METHOD_INFO), 5.0);
    assert_eq!(call(3, METHOD_INFO), 3.5);
    single.remove();

    let (_double_vm, double) = hook(
        distance as *mut u8,
        &getter("System.Double Unit::get_Distance()", element::R8),
        "fn main() -> _ { |ctx| if ctx.arg(0).address() == 1 { Some(2.5) } else if ctx.arg(0).address() == 2 { Some(ctx.call() * 2.0) } else { None } }",
    );
    let call: extern "C" fn(usize, *const u8) -> f64 = black_box(distance);
    assert_eq!(call(1, METHOD_INFO), 2.5);
    assert_eq!(call(2, METHOD_INFO), 4.5);
    assert_eq!(call(3, METHOD_INFO), 3.25);
    double.remove();

    let (_bool_vm, boolean) = hook(
        is_alive as *mut u8,
        &getter("System.Boolean Unit::get_IsAlive()", element::BOOLEAN),
        "fn main() -> _ { |ctx| if ctx.arg(0).address() == 1 { Some(true) } else if ctx.arg(0).address() == 200 { Some(!ctx.call()) } else { None } }",
    );
    let call: extern "C" fn(usize, *const u8) -> bool = black_box(is_alive);
    assert!(call(1, METHOD_INFO));
    assert!(!call(200, METHOD_INFO));
    assert!(call(300, METHOD_INFO));
    assert!(!call(3, METHOD_INFO));
    boolean.remove();

    let (_object_vm, object) = hook(
        owner as *mut u8,
        &getter("Game.Unit Unit::get_Owner()", element::CLASS),
        "fn main() -> _ { |ctx| if ctx.arg(0).address() == 1 { Some(ctx.arg(0)) } else if ctx.arg(0).address() == 2 { let owner = ctx.call(); if owner.address() == 4098 { Some(owner) } else { Some(ctx.arg(0)) } } else { None } }",
    );
    let call: extern "C" fn(usize, *const u8) -> usize = black_box(owner);
    assert_eq!(call(1, METHOD_INFO), 1);
    assert_eq!(call(2, METHOD_INFO), 0x1002);
    assert_eq!(call(3, METHOD_INFO), 0x1003);
    object.remove();
}

#[inline(never)]
extern "C" fn tick(this: usize, frame: i64, _method: *const u8) -> i64 {
    black_box(this as i64 + frame)
}

const TICK: Method = Method {
    signature: "System.Int64 Clock::Tick(System.Int64 frame)",
    is_instance: true,
    parameters: &[parameter("frame", element::I8)],
    return_element: element::I8,
};

#[test]
fn a_context_kept_past_its_hook_raises_and_its_arguments_stay_readable() {
    let vm = load(&format!(
        "{MODULES}{}",
        r#"
fn main() -> _ {
    let kept = cell::new(());
    (
        |ctx| { kept.set(ctx); None },
        || kept.get().arg("frame"),
        || kept.get().set_arg("frame", 1),
        || kept.get().call(),
    )
}
"#
    ));
    let Value::Tuple(closures) = run_main(&vm) else {
        panic!("main returns a tuple");
    };
    let handle = vm.shared_handle();
    let hook = path::hook(tick as *mut u8, &TICK, handle.clone(), closures[0].clone());
    let call: extern "C" fn(usize, i64, *const u8) -> i64 = black_box(tick);
    assert_eq!(call(1, 41, METHOD_INFO), 42);
    // The argument values are the script's to keep.
    assert_eq!(
        handle.call_closure(&closures[1], &[]).unwrap(),
        Value::int(41)
    );
    // The call is over: nothing of it can be changed or run.
    for after in [&closures[2], &closures[3]] {
        let error = handle.call_closure(after, &[]).unwrap_err();
        assert!(
            error.message().contains("has returned"),
            "{}",
            error.message()
        );
    }
    hook.remove();
    assert_eq!(call(1, 41, METHOD_INFO), 42);
}

#[inline(never)]
extern "C" fn failing(this: usize, _method: *const u8) -> i64 {
    black_box(this as i64 + 40)
}

#[test]
fn a_callback_that_raises_leaves_the_call_to_the_original() {
    let (_vm, hook) = hook(
        failing as *mut u8,
        &getter("System.Int64 Unit::Failing()", element::I8),
        "fn main() -> _ { |ctx| { let items = [1]; Some(items[ctx.arg(0).address()]) } }",
    );
    let call: extern "C" fn(usize, *const u8) -> i64 = black_box(failing);
    assert_eq!(call(0, METHOD_INFO), 1);
    assert_eq!(call(2, METHOD_INFO), 42);
    hook.remove();
}

#[inline(never)]
extern "C" fn measured_pass(this: usize, frame: i64, _method: *const u8) -> i64 {
    black_box(this as i64 + frame)
}

#[inline(never)]
extern "C" fn measured_read(this: usize, frame: i64, _method: *const u8) -> i64 {
    black_box(this as i64 + frame)
}

#[inline(never)]
extern "C" fn measured_call(this: usize, frame: i64, _method: *const u8) -> i64 {
    black_box(this as i64 + frame)
}

/// Calls per second through `call`, over enough calls to settle.
fn calls_per_second(mut call: impl FnMut(i64) -> i64) -> f64 {
    const CALLS: i64 = 400_000;
    let mut sum = 0i64;
    for warm_up in 0..CALLS / 10 {
        sum = sum.wrapping_add(call(warm_up));
    }
    let started = std::time::Instant::now();
    for index in 0..CALLS {
        sum = sum.wrapping_add(call(index));
    }
    black_box(sum);
    CALLS as f64 / started.elapsed().as_secs_f64()
}

#[test]
#[ignore = "a measurement: run with --release -- --ignored --nocapture --test-threads 1"]
fn per_call_cost_of_a_method_hook() {
    let (_pass_vm, _pass) = hook(
        measured_pass as *mut u8,
        &TICK,
        "fn main() -> _ { |ctx| None }",
    );
    let call: extern "C" fn(usize, i64, *const u8) -> i64 = black_box(measured_pass);
    let pass = calls_per_second(|index| call(1, index, METHOD_INFO));

    let (_read_vm, _read) = hook(
        measured_read as *mut u8,
        &TICK,
        "fn main() -> _ { |ctx| if ctx.arg(1) < 0 { Some(0) } else { None } }",
    );
    let call: extern "C" fn(usize, i64, *const u8) -> i64 = black_box(measured_read);
    let read = calls_per_second(|index| call(1, index, METHOD_INFO));

    let (_call_vm, _call) = hook(
        measured_call as *mut u8,
        &TICK,
        "fn main() -> _ { |ctx| Some(ctx.call() + 1) }",
    );
    let call: extern "C" fn(usize, i64, *const u8) -> i64 = black_box(measured_call);
    let called = calls_per_second(|index| call(1, index, METHOD_INFO));

    println!("method hook, `|ctx| None`: {pass:.0} calls/s");
    println!("method hook, reading an argument: {read:.0} calls/s");
    println!("method hook, `Some(ctx.call() + 1)`: {called:.0} calls/s");
}
