//! Declared-signature hooks on local functions, installed from scripts.

use std::hint::black_box;
use std::path::Path;
use std::sync::Arc;

use xur_resolve::Program;
use xur_span::MemoryFileLoader;
use xur_vm::Vm;

/// Loads `src` as `main.xur`, failing on any diagnostic.
fn load(src: &str) -> Vm {
    let registry = crate::make_registry();
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diags.iter().map(|d| d.message.as_str()).collect();
    assert!(diags.is_empty(), "{messages:#?}");
    Vm::new(program, registry, Box::new(std::io::sink()))
}

/// Runs `main`, returning its value; a run error fails the test.
fn run_main(vm: &Vm) -> xur_runtime::Value {
    match vm.run_fn("main").expect("no main") {
        Ok(value) => value,
        Err(e) => panic!("{}", e.message()),
    }
}

/// Runs `main`, which returns text.
fn run_main_text(vm: &Vm) -> String {
    match run_main(vm) {
        xur_runtime::Value::Str(text) => text.to_string(),
        other => panic!("main returned {}, not text", other.kind()),
    }
}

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

    /// Every argument weighs in, so a misread one shows in the result.
    #[inline(never)]
    extern "C" fn teleport(
        this: i64,
        pos: Vector3,
        yaw: f32,
        a: i32,
        b: i32,
        c: i32,
        d: i32,
    ) -> f32 {
        black_box(
            this as f32
                + pos.x
                + pos.y * 10.0
                + pos.z * 100.0
                + yaw * 1000.0
                + (a + b * 2 + c * 3 + d * 4) as f32 * 10000.0,
        )
    }

    type Teleport = extern "C" fn(i64, Vector3, f32, i32, i32, i32, i32) -> f32;

    #[test]
    fn reads_a_struct_by_value_and_returns_a_float() {
        let target = teleport as *const () as usize;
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
        let call: Teleport = black_box(teleport);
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
        let closure = run_main(&vm);
        let handle = vm.shared_handle();
        let callback =
            <xur_runtime::XurCallback as xur_runtime::FromValue>::from_value(&handle, &closure)
                .unwrap();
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
            super::super::DeclaredTarget::Address(teleport as *mut u8),
            hook,
        )
        .unwrap();
        unsafe { hook.apply_hook() }.unwrap();

        let call: Teleport = black_box(teleport);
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
    fn a_register_hook_refuses_a_struct_and_names_hook_as() {
        let target = take_vector as *const () as usize;
        let vm = load(&format!(
            r#"
use std::fmt;
use std::stub::hooking;
use std::stub::mono;

fn main() -> str {{
    match hooking::create({target}, |pos: mono::unity::Vector3| None) {{
        Ok(_) => "installed",
        Err(e) => fmt::format("{{}}", e),
    }}
}}
"#
        ));
        let error = run_main_text(&vm);
        assert!(error.contains("hook_as::<fn"), "{error}");
        assert!(
            black_box(take_vector)(Vector3 {
                x: 1.0,
                y: 2.0,
                z: 3.0
            }) == 6.0
        );
    }
}
