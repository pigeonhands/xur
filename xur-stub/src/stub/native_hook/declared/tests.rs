//! Declared-signature hooks on local functions, installed from scripts.

use super::super::test_scripts::{load, run_main, run_main_text};
use std::hint::black_box;

// Eight integer arguments: two past the six System V registers, four past
// the four Win64 ones.
#[inline(never)]
extern "C" fn sum8(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64) -> i64 {
    black_box(a + b + c + d + e + f + g + h)
}

#[test]
fn reads_stack_arguments_and_overrides_the_return() {
    let target = sum8 as *const () as usize;
    let vm = load(&format!(
        r#"
use std::stub::hooking;

fn main() {{
    let hook = hooking::create_as::<fn(i64, i64, i64, i64, i64, i64, i64, i64) -> i64>({target},
        |a, b, c, d, e, f, g, h| {{
            // The last two arguments are on the stack on every platform.
            if h == 8 {{ Some(g * 1000 + h) }} else {{ None }}
        }}).unwrap();
    hook.apply().unwrap();
}}
"#
    ));
    run_main(&vm);
    let call: extern "C" fn(i64, i64, i64, i64, i64, i64, i64, i64) -> i64 = black_box(sum8);
    assert_eq!(call(1, 2, 3, 4, 5, 6, 7, 8), 7008);
    // `None`: the original runs, with its arguments as they were.
    assert_eq!(call(1, 2, 3, 4, 5, 6, 7, 9), 37);
}

#[test]
fn a_callback_param_of_another_type_fails_at_install() {
    let target = sum8 as *const () as usize;
    let vm = load(&format!(
        r#"
use std::fmt;
use std::stub::hooking;

fn main() -> str {{
    match hooking::create_as::<fn(i64, i64) -> i64>({target}, |a: i64, b: f64| None) {{
        Ok(_) => "installed",
        Err(e) => fmt::format("{{}}", e),
    }}
}}
"#
    ));
    let error = run_main_text(&vm);
    assert!(
        error.contains("parameter 1 is `i64` in the signature but `f64`"),
        "{error}"
    );
}

#[cfg(feature = "mono")]
mod value_types {
    use super::*;

    /// `UnityEngine.Vector3`, as the hooked functions take it.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Vector3 {
        x: f32,
        y: f32,
        z: f32,
    }

    /// Generates a hook target in which every argument weighs in, so a
    /// misread one shows in the result. Each test gets its own copy: a hook
    /// patches the function's code, so tests sharing a target would see each
    /// other's hooks when they run in parallel. The salt keeps the copies
    /// distinct, so the linker can't fold them into one address.
    macro_rules! teleport_target {
        ($name:ident, $salt:expr) => {
            #[inline(never)]
            extern "C" fn $name(
                this: i64,
                pos: Vector3,
                yaw: f32,
                a: i32,
                b: i32,
                c: i32,
                d: i32,
            ) -> f32 {
                black_box(
                    black_box($salt) * 0.0
                        + this as f32
                        + pos.x
                        + pos.y * 10.0
                        + pos.z * 100.0
                        + yaw * 1000.0
                        + (a + b * 2 + c * 3 + d * 4) as f32 * 10000.0,
                )
            }
        };
    }

    teleport_target!(teleport_for_script_hook, 1.0f32);
    teleport_target!(teleport_for_rewrite_hook, 2.0f32);

    type Teleport = extern "C" fn(i64, Vector3, f32, i32, i32, i32, i32) -> f32;

    #[test]
    fn reads_a_struct_by_value_and_returns_a_float() {
        let target = teleport_for_script_hook as *const () as usize;
        let vm = load(&format!(
            r#"
use std::stub::hooking;
use std::stub::mono;

fn main() {{
    let hook = hooking::create_as::<fn(i64, mono::unity::Vector3, f32, i32, i32, i32, i32) -> f32>(
        {target},
        |this, pos, yaw, a, b, c, d| {{
            if d == 7 {{ Some(pos.z() * 2.0) }} else {{ None }}
        }}).unwrap();
    hook.apply().unwrap();
}}
"#
        ));
        run_main(&vm);
        let call: Teleport = black_box(teleport_for_script_hook);
        let pos = Vector3 {
            x: 1.0,
            y: 2.0,
            z: 3.5,
        };
        assert_eq!(call(0, pos, 0.0, 0, 0, 0, 7), 7.0);
        assert_eq!(
            call(5, pos, 0.25, 1, 1, 1, 1),
            5.0 + 1.0 + 20.0 + 350.0 + 250.0 + 100000.0
        );
    }

    #[test]
    fn rewrites_a_struct_and_stack_arguments() {
        // The callback comes from a script; the hook is made from Rust, as
        // a method's `hook_args_as` makes it.
        let vm = load(
            r#"
use std::stub::mono;

fn main() -> fn(i64, mono::unity::Vector3, f32, i32, i32, i32, i32)
    -> (i64, mono::unity::Vector3, f32, i32, i32, i32, i32) {
    |this: i64, pos: mono::unity::Vector3, yaw: f32, a: i32, b: i32, c: i32, d: i32| {
        (this, mono::unity::Vector3::new(pos.x(), pos.y(), 9.0), yaw, a, b, c, d + 1)
    }
}
"#,
        );
        let callback = super::super::super::test_scripts::callback_from_main(&vm);
        let handle = vm.shared_handle();
        let registry = xur_runtime::convert::ConvertCx::registry(&handle);
        let vector3 = xur_resolve::RtType::Native {
            id: registry
                .type_of_shape(<crate::stub::mono::unity::Vector3 as facet::Facet>::SHAPE)
                .unwrap(),
            name: "Vector3".to_owned(),
        };
        let int = |kind| xur_resolve::RtType::Prim(xur_resolve::PrimTy::Int(kind));
        let f32_type =
            xur_resolve::RtType::Prim(xur_resolve::PrimTy::Float(xur_resolve::FloatKind::F32));
        let i32_type = int(xur_resolve::IntKind::I32);
        let params = [
            int(xur_resolve::IntKind::I64),
            vector3,
            f32_type.clone(),
            i32_type.clone(),
            i32_type.clone(),
            i32_type.clone(),
            i32_type,
        ];
        let hook = super::super::DeclaredHook::new(
            callback,
            super::super::Mode::RewriteArgs,
            &params,
            &f32_type,
            hooking::native::CallConv::default(),
        )
        .unwrap();
        let mut hook = super::super::install(
            super::super::super::code_address(teleport_for_rewrite_hook as *mut u8).unwrap(),
            hook,
        )
        .unwrap();
        unsafe { hook.apply_hook() }.unwrap();

        let call: Teleport = black_box(teleport_for_rewrite_hook);
        let pos = Vector3 {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        };
        // z becomes 9 and d 2; the rest reach the original unchanged.
        assert_eq!(
            call(5, pos, 0.25, 1, 1, 1, 1),
            5.0 + 1.0 + 20.0 + 900.0 + 250.0 + 140000.0
        );
        unsafe { hook.remove_hook() }.unwrap();
        assert_eq!(
            call(5, pos, 0.25, 1, 1, 1, 1),
            5.0 + 1.0 + 20.0 + 300.0 + 250.0 + 100000.0
        );
    }

    #[inline(never)]
    extern "C" fn take_vector(pos: Vector3) -> f32 {
        black_box(pos.x + pos.y + pos.z)
    }

    #[test]
    fn a_hook_with_no_declared_return_reads_a_struct_and_lets_the_call_run() {
        let target = take_vector as *const () as usize;
        // The hook resumes the original, so what it returns need not be
        // declared, though it is a float.
        let vm = load(&format!(
            r#"
use std::cell;
use std::stub::hooking;
use std::stub::mono;

fn main() -> fn() -> f64 {{
    let seen = cell::new(0.0);
    let hook = hooking::create({target}, |pos: mono::unity::Vector3| {{
        seen.set(pos.x() * 100.0 + pos.y() * 10.0 + pos.z());
        None
    }}).unwrap();
    hook.apply().unwrap();
    || seen.get()
}}
"#
        ));
        let seen = super::super::super::test_scripts::callback_from_main(&vm);
        let returned = black_box(take_vector)(Vector3 {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        });
        assert!(returned == 6.0);
        match seen.call(&[]).unwrap() {
            xur_runtime::Value::Float(xur_runtime::FloatValue::F32(seen)) => {
                assert_eq!(seen, 123.0)
            }
            xur_runtime::Value::Float(xur_runtime::FloatValue::F64(seen)) => {
                assert_eq!(seen, 123.0)
            }
            other => panic!("{}", other.kind()),
        }
    }
}

#[cfg(feature = "hao-runtime")]
mod entered_from_managed_code {
    use super::super::super::test_scripts::{callback_from_main, load};
    use super::super::super::{EnteredFrom, code_address};
    use super::super::{DeclaredHook, Mode, install};
    use hooking::native::CallConv;
    use std::hint::black_box;
    use std::sync::atomic::{AtomicBool, Ordering};
    use xur_resolve::{IntKind, PrimTy, RtType};

    static RAN_COOPERATIVE: AtomicBool = AtomicBool::new(false);

    // Stands in for a JIT-compiled method, and notes the GC mode it runs
    // in. The hook resumes it once the detour is over.
    #[inline(never)]
    extern "C" fn managed_stand_in(
        value: i64,
        _b: i64,
        _c: i64,
        _d: i64,
        _e: i64,
        _f: i64,
        on_the_stack: i64,
    ) -> i64 {
        RAN_COOPERATIVE.store(hao_runtime::gc_mode::is_cooperative(), Ordering::Relaxed);
        black_box(value * 2 + on_the_stack)
    }

    #[test]
    fn the_cooperative_mark_of_a_hook_on_coreclr_code_ends_before_the_original_runs() {
        let vm = load(
            "fn main() -> fn(i64, i64, i64, i64, i64, i64, i64) -> (i64, i64, i64, i64, i64, i64, i64) { \
                 |value, b, c, d, e, f, g| (value + 1, b, c, d, e, f, g) }",
        );
        let int = RtType::Prim(PrimTy::Int(IntKind::I64));
        let hook = DeclaredHook::new(
            callback_from_main(&vm),
            Mode::RewriteArgs,
            &vec![int.clone(); 7],
            &int,
            CallConv::default(),
        )
        .unwrap()
        .entered_from(EnteredFrom::CoreClrManaged);
        let target = managed_stand_in as *const () as *mut u8;
        let mut hook = install(code_address(target).unwrap(), hook).unwrap();
        // SAFETY: the hook's signature is `managed_stand_in`'s.
        unsafe { hook.apply_hook() }.unwrap();

        let call: extern "C" fn(i64, i64, i64, i64, i64, i64, i64) -> i64 =
            black_box(managed_stand_in);
        RAN_COOPERATIVE.store(true, Ordering::Relaxed);
        assert_eq!(call(20, 0, 0, 0, 0, 0, 5), 47);
        // The detour's mark ended with the detour, before the original ran.
        assert!(!RAN_COOPERATIVE.load(Ordering::Relaxed));
        assert!(!hao_runtime::gc_mode::is_cooperative());
        // SAFETY: no call of the target is running.
        unsafe { hook.remove_hook() }.unwrap();
    }
}
