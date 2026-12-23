//! Signatures read from an assembly written to disk, and hooks made with them.

use std::path::PathBuf;

use hao::dotnet::entries::well_known::SystemType;
use hao::dotnet::entries::{Field, Method, TypeDef, TypeDefOrRef};
use hao::dotnet::md::streams::tables_stream::{FieldFlags, MethodFlags, TypeAttributes};
use hao::dotnet::signature::{FieldSig, MethodSig, SignatureFlags, TypeSig};
use hao::prelude::*;
use hooking::native::{Struct, Type};

#[cfg(feature = "mono")]
use super::intern;
use super::{ManagedMethod, Metadata};

/// A folder holding `Game.dll`, with `struct Game.Vector3 { float x, y, z; }`
/// and `class Game.Player` with:
///
/// - `float Teleport(Vector3 position, float yaw, int a, int b, int c, int d)`
/// - `static void Damage(int amount)` and `static void Damage(int amount, int kind)`
/// - `float Heal(float amount, Mask mask)`, of `struct Game.Mask { uint bits; }`
/// - `Vector3 Position(int bone)`, `static Vector3 PositionOf(string name)`
///   and `static Vector3 PositionAt(int index)`
fn game_assembly() -> PathBuf {
    let mut module = Module::new("Game", ModuleKind::Dll, TargetRuntime::NetCore(9));
    let value_type = module.corlib_type(SystemType::ValueType).unwrap();
    let vector3 = module.add_type(TypeDef::new(
        TypeAttributes::Public | TypeAttributes::SequentialLayout,
        "Game",
        "Vector3",
        Some(value_type),
    ));
    for name in ["x", "y", "z"] {
        TypeDef::add_field(
            &vector3,
            Field::new(FieldFlags::Public, name, FieldSig::new(TypeSig::FLOAT32)),
        );
    }
    let value_type = module.corlib_type(SystemType::ValueType).unwrap();
    let mask = module.add_type(TypeDef::new(
        TypeAttributes::Public | TypeAttributes::SequentialLayout,
        "Game",
        "Mask",
        Some(value_type),
    ));
    TypeDef::add_field(
        &mask,
        Field::new(FieldFlags::Public, "bits", FieldSig::new(TypeSig::UINT32)),
    );
    let object = module.corlib_type(SystemType::Object).unwrap();
    let player = module.add_type(TypeDef::new(
        TypeAttributes::Public,
        "Game",
        "Player",
        Some(object),
    ));
    let mut teleport = MethodSig::new_static(
        TypeSig::FLOAT32,
        vec![
            TypeSig::ValueType(TypeDefOrRef::TypeDef(vector3.clone())),
            TypeSig::FLOAT32,
            TypeSig::INT32,
            TypeSig::INT32,
            TypeSig::INT32,
            TypeSig::INT32,
        ],
    );
    teleport.flags |= SignatureFlags::HAS_THIS;
    let abstract_method = MethodFlags::Public | MethodFlags::Abstract | MethodFlags::Virtual;
    TypeDef::add_method(&player, Method::new(abstract_method, "Teleport", teleport));
    let mut heal = MethodSig::new_static(
        TypeSig::FLOAT32,
        vec![
            TypeSig::FLOAT32,
            TypeSig::ValueType(TypeDefOrRef::TypeDef(mask)),
        ],
    );
    heal.flags |= SignatureFlags::HAS_THIS;
    TypeDef::add_method(&player, Method::new(abstract_method, "Heal", heal));
    for params in [vec![TypeSig::INT32], vec![TypeSig::INT32, TypeSig::INT32]] {
        let damage = MethodSig::new_static(TypeSig::VOID, params);
        TypeDef::add_method(&player, Method::new(abstract_method, "Damage", damage));
    }
    for (name, is_instance, param) in [
        ("Position", true, TypeSig::INT32),
        ("PositionOf", false, TypeSig::STRING),
        ("PositionAt", false, TypeSig::INT32),
    ] {
        let returned = TypeSig::ValueType(TypeDefOrRef::TypeDef(vector3.clone()));
        let mut position = MethodSig::new_static(returned, vec![param]);
        if is_instance {
            position.flags |= SignatureFlags::HAS_THIS;
        }
        TypeDef::add_method(&player, Method::new(abstract_method, name, position));
    }

    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "xur-stub-metadata-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Game.dll"), module.write().unwrap()).unwrap();
    dir
}

fn player_method(method: &str, param_count: Option<usize>) -> ManagedMethod {
    ManagedMethod {
        assembly: "Game".to_owned(),
        type_name: "Game.Player".to_owned(),
        method: method.to_owned(),
        param_count,
    }
}

#[test]
fn reads_a_method_signature_with_a_struct() {
    let dir = game_assembly();
    let mut metadata = Metadata::new(vec![dir.clone()]);
    let signature = metadata
        .native_signature(&player_method("Teleport", None), false)
        .unwrap();
    let vector3 = Struct::builder()
        .fields([Type::F32, Type::F32, Type::F32])
        .build();
    assert_eq!(
        signature.args(),
        [
            Type::Pointer,
            vector3.into(),
            Type::F32,
            Type::I32,
            Type::I32,
            Type::I32,
            Type::I32
        ]
    );
    assert_eq!(signature.ret(), &Type::F32);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mono_takes_a_first_object_before_the_pointer_to_return_a_struct_through() {
    let dir = game_assembly();
    let mut metadata = Metadata::new(vec![dir.clone()]);
    for (method, on_coreclr, on_mono) in [
        ("Position", true, true),
        ("PositionOf", false, true),
        ("PositionAt", false, false),
    ] {
        let mut signature = |is_mono| {
            metadata
                .native_signature(&player_method(method, None), is_mono)
                .unwrap()
        };
        let (coreclr, mono) = (signature(false), signature(true));
        assert_eq!(coreclr.this_before_hidden_return(), on_coreclr, "{method}");
        assert_eq!(mono.this_before_hidden_return(), on_mono, "{method}");
        assert_eq!(coreclr.args(), mono.args());
        assert_eq!(coreclr.ret(), mono.ret());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_overload_needs_its_parameter_count() {
    let dir = game_assembly();
    let mut metadata = Metadata::new(vec![dir.clone()]);
    let why = metadata
        .native_signature(&player_method("Damage", None), false)
        .unwrap_err();
    assert!(why.contains("has 2 overloads"), "{why}");
    let signature = metadata
        .native_signature(&player_method("Damage", Some(2)), false)
        .unwrap();
    assert_eq!(signature.args(), [Type::I32, Type::I32]);

    let why = metadata
        .native_signature(
            &ManagedMethod {
                assembly: "Missing".to_owned(),
                ..player_method("Damage", Some(1))
            },
            false,
        )
        .unwrap_err();
    assert!(why.contains("`Missing` was not found"), "{why}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "mono")]
mod hooks {
    use std::hint::black_box;

    use super::super::super::code_address;
    use super::super::super::declared::{DeclaredHook, Mode, install};
    use super::super::super::test_scripts::{callback_from_main, load, run_main};
    use super::*;
    use hooking::native::{CallConv, Signature};
    use xur_runtime::{FromValue, Value as XurValue, XurCallback};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Vector3 {
        x: f32,
        y: f32,
        z: f32,
    }

    /// `Player.Teleport`'s compiled code, as it would be called.
    #[inline(never)]
    extern "C" fn teleport(
        this: usize,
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

    #[test]
    fn hooks_with_the_signature_from_metadata() {
        let dir = game_assembly();
        let signature = Metadata::new(vec![dir.clone()])
            .native_signature(&player_method("Teleport", None), false)
            .unwrap();
        // Only the struct's type is declared; the rest come from metadata.
        let vm = load(
            r#"
use std::stub::mono;

fn main() -> fn(i64, mono::unity::Vector3, f32, i64, i64, i64, i64) -> Option<f32> {
    |this, pos: mono::unity::Vector3, yaw, a, b, c, d| {
        if d == 7 { Some(pos.z() + yaw) } else { None }
    }
}
"#,
        );
        let hook = DeclaredHook::from_signature(callback_from_main(&vm), Mode::Detour, &signature)
            .unwrap();
        let mut hook = install(code_address(teleport as *mut u8).unwrap(), hook).unwrap();
        unsafe { hook.apply_hook() }.unwrap();

        let call: extern "C" fn(usize, Vector3, f32, i32, i32, i32, i32) -> f32 =
            black_box(teleport);
        let pos = Vector3 {
            x: 1.0,
            y: 2.0,
            z: 3.0,
        };
        assert_eq!(call(0, pos, 0.5, 0, 0, 0, 7), 3.5);
        assert_eq!(
            call(5, pos, 0.25, 1, 1, 1, 1),
            5.0 + 1.0 + 20.0 + 300.0 + 250.0 + 100000.0
        );
        unsafe { hook.remove_hook() }.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What a method that returns three 64-bit integers returns, through the
    /// pointer it is passed.
    type Wide = [i64; 3];

    /// The compiled code of an instance method returning a [`Wide`], under
    /// the convention `$abi`: `this` first, then where to return, then its
    /// parameter.
    macro_rules! instance_method_returning_wide {
        ($name:ident, $abi:literal) => {
            #[inline(never)]
            extern $abi fn $name(this: usize, returned: *mut Wide, x: i64) -> *mut Wide {
                // SAFETY: the tests below pass a `Wide` of theirs.
                unsafe { *returned = black_box([this as i64, x, x * 2]) };
                returned
            }
        };
    }

    /// Hooks `$target` with the signature of the method it stands in for,
    /// under `$conv`, and calls it: the callback sees `this` and the
    /// parameter, and the original still returns where it was told to.
    macro_rules! assert_hooked_with_this_first {
        ($target:ident, $abi:literal, $conv:expr) => {
            let wide = Struct::builder()
                .fields([Type::I64, Type::I64, Type::I64])
                .build();
            let signature = Signature::builder()
                .conv($conv)
                .args([Type::Pointer, Type::I64])
                .ret(wide)
                .this_before_hidden_return()
                .build()
                .unwrap();
            let vm = load(
                r#"
use std::cell;

fn main() -> (fn(i64, i64) -> Option<i64>, fn() -> (i64, i64)) {
    let seen = cell::new((0, 0));
    (|this: i64, x: i64| { seen.set((this, x)); None }, || seen.get())
}
"#,
            );
            let XurValue::Tuple(closures) = run_main(&vm) else {
                panic!("main returned no tuple");
            };
            let handle = vm.shared_handle();
            let [callback, seen] = [0, 1]
                .map(|index| XurCallback::from_value(&handle, &closures[index]).unwrap());
            let hook = DeclaredHook::from_signature(callback, Mode::Detour, &signature).unwrap();
            let mut hook = install(code_address($target as *mut u8).unwrap(), hook).unwrap();
            // SAFETY: the hook's signature is the target's.
            unsafe { hook.apply_hook() }.unwrap();

            let call: extern $abi fn(usize, *mut Wide, i64) -> *mut Wide = black_box($target);
            // The hooked function's `this` is memory too, which a swapped
            // return would be written over.
            let instance: Wide = [-1; 3];
            let mut returned: Wide = [0; 3];
            let this = (&raw const instance) as usize;
            let at = call(this, &mut returned, 21);
            assert_eq!(
                seen.call(&[]).unwrap(),
                XurValue::Tuple(vec![XurValue::int(this as i64), XurValue::int(21)].into())
            );
            assert_eq!(black_box(&instance), &[-1; 3]);
            assert_eq!(returned, [this as i64, 21, 42]);
            assert_eq!(at, &raw mut returned);
            // SAFETY: no call of the target is running.
            unsafe { hook.remove_hook() }.unwrap();
        };
    }

    instance_method_returning_wide!(wide_of_the_host, "C");

    #[test]
    fn a_method_takes_this_before_the_pointer_it_returns_a_struct_through() {
        assert_hooked_with_this_first!(wide_of_the_host, "C", CallConv::default());
    }

    #[cfg(target_arch = "x86_64")]
    instance_method_returning_wide!(wide_of_win64, "win64");

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_method_takes_this_before_that_pointer_in_the_windows_convention_too() {
        assert_hooked_with_this_first!(wide_of_win64, "win64", CallConv::Win64);
    }

    /// The types a script declares for a method don't say where it takes the
    /// pointer it returns a struct through: its metadata does.
    #[test]
    fn a_declared_signature_takes_the_place_of_the_return_from_metadata() {
        let dir = game_assembly();
        // Where the metadata of this process's game is read from.
        let beside_the_test = std::env::current_exe().unwrap().with_file_name("Game.dll");
        std::fs::copy(dir.join("Game.dll"), &beside_the_test).unwrap();
        let vm = load(
            r#"
use std::stub::mono;

fn main() -> fn(i64, i32) -> Option<mono::unity::Vector3> {
    |this: i64, bone: i32| -> Option<mono::unity::Vector3> { None }
}
"#,
        );
        let callback = callback_from_main(&vm);
        for (method, expected) in [("Position", true), ("PositionAt", false)] {
            let hook = DeclaredHook::from_callback(callback.clone(), Mode::Detour)
                .unwrap()
                .returning_as_a_method(Some(intern(player_method(method, None))));
            assert_eq!(hook.this_before_hidden_return, expected, "{method}");
        }
        std::fs::remove_file(beside_the_test).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A struct of one `u32`, as the hooked function takes it.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Mask {
        bits: u32,
    }

    /// `Player.Heal`'s compiled code, as it would be called.
    #[inline(never)]
    extern "C" fn heal(this: usize, amount: f32, mask: Mask) -> f32 {
        black_box(this as f32 + amount + mask.bits as f32 * 100.0)
    }

    #[test]
    fn a_struct_of_one_integer_is_declared_as_the_integer() {
        let dir = game_assembly();
        let signature = Metadata::new(vec![dir.clone()])
            .native_signature(&player_method("Heal", None), false)
            .unwrap();
        let vm = load(
            r#"
fn main() -> fn(i64, f32, u32) -> Option<f32> {
    |this, amount: f32, mask: u32| if mask == 7 { Some(amount + 0.5) } else { None }
}
"#,
        );
        let hook = DeclaredHook::from_signature(callback_from_main(&vm), Mode::Detour, &signature)
            .unwrap();
        let mut hook = install(code_address(heal as *mut u8).unwrap(), hook).unwrap();
        unsafe { hook.apply_hook() }.unwrap();
        let call: extern "C" fn(usize, f32, Mask) -> f32 = black_box(heal);
        assert_eq!(call(1, 2.0, Mask { bits: 7 }), 2.5);
        assert_eq!(call(1, 2.0, Mask { bits: 3 }), 303.0);
        unsafe { hook.remove_hook() }.unwrap();

        // A float is passed in another register.
        let vm = load(
            r#"
fn main() -> fn(i64, f32, f32) -> Option<f32> {
    |this, amount: f32, mask: f32| None
}
"#,
        );
        let why = DeclaredHook::from_signature(callback_from_main(&vm), Mode::Detour, &signature)
            .err()
            .unwrap();
        assert!(why.starts_with("parameter 2: it is `Struct"), "{why}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_callback_type_unlike_the_metadata_fails() {
        let dir = game_assembly();
        let signature = Metadata::new(vec![dir.clone()])
            .native_signature(&player_method("Teleport", None), false)
            .unwrap();
        let vm = load(
            r#"
fn main() -> fn(i64, f32, f32, i64, i64, i64, i64) -> Option<f32> {
    |this, pos: f32, yaw, a, b, c, d| None
}
"#,
        );
        let why = DeclaredHook::from_signature(callback_from_main(&vm), Mode::Detour, &signature)
            .err()
            .unwrap();
        assert!(why.starts_with("parameter 1: it is `Struct"), "{why}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
