//! Signatures read from an assembly written to disk, and hooks made with them.

use std::path::PathBuf;

use hao::dotnet::entries::well_known::SystemType;
use hao::dotnet::entries::{Field, Method, TypeDef, TypeDefOrRef};
use hao::dotnet::md::streams::tables_stream::{FieldFlags, MethodFlags, TypeAttributes};
use hao::dotnet::signature::{FieldSig, MethodSig, SignatureFlags, TypeSig};
use hao::prelude::*;
use hooking::native::{Struct, Type};

use super::{ManagedMethod, Metadata};

/// A folder holding `Game.dll`, with `struct Game.Vector3 { float x, y, z; }`
/// and `class Game.Player` with:
///
/// - `float Teleport(Vector3 position, float yaw, int a, int b, int c, int d)`
/// - `static void Damage(int amount)` and `static void Damage(int amount, int kind)`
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
            TypeSig::ValueType(TypeDefOrRef::TypeDef(vector3)),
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
    for params in [vec![TypeSig::INT32], vec![TypeSig::INT32, TypeSig::INT32]] {
        let damage = MethodSig::new_static(TypeSig::VOID, params);
        TypeDef::add_method(&player, Method::new(abstract_method, "Damage", damage));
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
        .native_signature(&player_method("Teleport", None))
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
fn an_overload_needs_its_parameter_count() {
    let dir = game_assembly();
    let mut metadata = Metadata::new(vec![dir.clone()]);
    let why = metadata
        .native_signature(&player_method("Damage", None))
        .unwrap_err();
    assert!(why.contains("has overloads"), "{why}");
    let signature = metadata
        .native_signature(&player_method("Damage", Some(2)))
        .unwrap();
    assert_eq!(signature.args(), [Type::I32, Type::I32]);

    let why = metadata
        .native_signature(&ManagedMethod {
            assembly: "Missing".to_owned(),
            ..player_method("Damage", Some(1))
        })
        .unwrap_err();
    assert!(why.contains("`Missing` not found"), "{why}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "mono")]
mod hooks {
    use std::hint::black_box;

    use super::super::super::declared::{DeclaredHook, DeclaredTarget, Mode, install};
    use super::super::super::test_scripts::{callback_from_main, load};
    use super::*;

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
            .native_signature(&player_method("Teleport", None))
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
        let mut hook = install(DeclaredTarget::Address(teleport as *mut u8), hook).unwrap();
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

    #[test]
    fn a_callback_type_unlike_the_metadata_fails() {
        let dir = game_assembly();
        let signature = Metadata::new(vec![dir.clone()])
            .native_signature(&player_method("Teleport", None))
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
