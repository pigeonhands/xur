use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use xur_resolve::Program;
use xur_span::MemoryFileLoader;

use crate::{compile_scripts_from, make_registry, resolve_from_dir};

// A fresh, empty temp directory unique to this test call, nested under one
// per-process parent so all test scratch dirs live in a single place.
fn unique_tmp() -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir()
        .join(format!("xur-stub-test-{}", std::process::id()))
        .join(n.to_string());
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn resolve_from_dir_cases() {
    let dir = unique_tmp();

    // Nothing configured -> error naming the options.
    let err = resolve_from_dir(&dir).unwrap_err();
    assert!(err.contains("xur-script"), "{err}");

    // A `xur/` directory next to the stub is used as a fallback.
    let xur_dir = dir.join("xur");
    std::fs::create_dir_all(&xur_dir).unwrap();
    assert_eq!(resolve_from_dir(&dir).unwrap(), xur_dir);

    // A `xur-script` pointer file takes precedence and can point elsewhere.
    let target = dir.join("elsewhere");
    std::fs::create_dir_all(&target).unwrap();
    let pointer = dir.join("xur-script");
    std::fs::write(&pointer, format!("{}\n", target.display())).unwrap();
    assert_eq!(resolve_from_dir(&dir).unwrap(), target);

    // Relative pointer resolves against the stub's directory, and may name
    // a file directly.
    std::fs::write(target.join("main.xur"), "fn main() {}").unwrap();
    std::fs::write(&pointer, "elsewhere/main.xur").unwrap();
    assert_eq!(resolve_from_dir(&dir).unwrap(), target.join("main.xur"));

    // Empty pointer, and a pointer at a missing path, both error.
    std::fs::write(&pointer, "   \n").unwrap();
    assert!(resolve_from_dir(&dir).unwrap_err().contains("empty"));
    std::fs::write(&pointer, "/no/such/path/here").unwrap();
    assert!(resolve_from_dir(&dir).unwrap_err().contains("not found"));

    std::fs::remove_dir_all(&dir).unwrap();
}

// The project root of every script the stub runs is the directory it was
// given, or the directory of the file it was given: `use ::name;` loads
// `name.xur` from there.
#[test]
fn scripts_use_files_from_the_directory_given() {
    let project_roots = |path: &Path| -> Vec<(PathBuf, PathBuf)> {
        compile_scripts_from(path)
            .unwrap()
            .iter()
            .map(|script| {
                let root = script.vm.program().project_root().to_path_buf();
                (script.path.clone(), root)
            })
            .collect()
    };

    // With a `main.xur`, it alone is run and the others are its modules.
    let dir = unique_tmp();
    std::fs::create_dir_all(dir.join("ui")).unwrap();
    std::fs::write(
        dir.join("main.xur"),
        "use ::helper;\nuse ::ui::panel;\nfn main() { helper::f(); panel::g(); }",
    )
    .unwrap();
    std::fs::write(dir.join("helper.xur"), "pub fn f() {}").unwrap();
    std::fs::write(
        dir.join("ui/panel.xur"),
        "use ::helper;\nuse super::helper as same;\npub fn g() { helper::f(); same::f(); }",
    )
    .unwrap();
    assert_eq!(project_roots(&dir), [(dir.join("main.xur"), dir.clone())]);
    // The file itself can be given instead of its directory.
    assert_eq!(
        project_roots(&dir.join("main.xur")),
        [(dir.join("main.xur"), dir.clone())]
    );
    std::fs::remove_dir_all(&dir).unwrap();

    // Without one, every script of the directory is run, each a program
    // of its own with the directory as its root.
    let dir = unique_tmp();
    std::fs::write(
        dir.join("first.xur"),
        "use ::second;\nfn main() { second::f(); }",
    )
    .unwrap();
    std::fs::write(
        dir.join("second.xur"),
        "use ::first;\npub fn f() {}\nfn main() {}",
    )
    .unwrap();
    assert_eq!(
        project_roots(&dir),
        [
            (dir.join("first.xur"), dir.clone()),
            (dir.join("second.xur"), dir.clone())
        ]
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

// Only the example tests compile scripts, and most need every default feature.
#[cfg_attr(not(feature = "core"), allow(dead_code))]
fn compile(name: &str, src: &str) {
    compile_files(&[(name, src)]);
}

// Only the example tests compile scripts, and most need every default feature.
#[cfg_attr(not(feature = "core"), allow(dead_code))]
fn compile_files(files: &[(&str, &str)]) {
    let registry = make_registry();
    let root = files[0].0;
    let loader = MemoryFileLoader::new(files.iter().copied());
    let (program, diags) = Program::load(
        Path::new(root),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diags.iter().map(|d| d.message.as_str()).collect();
    assert!(diags.is_empty(), "{root}: {messages:#?}");

    // Compiling resolves names but not members: a misspelt field or a
    // method called with the wrong argument types only fails when the game
    // runs that line. The type checker catches those here.
    let items = xur_resolve::ItemIndex::new(&program);
    let types = xur_types::check_program_with(
        &program,
        &items,
        &registry,
        xur_types::Options { strict: false },
    );
    let errors = types.diagnostics(&program, &registry, xur_errors::Level::Error);
    let messages: Vec<_> = errors.iter().map(|d| d.message.as_str()).collect();
    assert!(errors.is_empty(), "{root}: type errors: {messages:#?}");
}

/// The vectors `Control.global_position` and `Node2D.global_position` return.
#[cfg(feature = "core")]
#[test]
fn a_script_can_name_a_godot_vector_and_read_its_fields() {
    compile(
        "vector.xur",
        "use std::stub::godot::Vector2;
use std::stub::godot::bindings;

fn sum(v: Vector2) -> f32 {
    v.x + v.y
}

fn main() {
    let _ = |control: bindings::Control| sum(control.global_position());
    let _ = sum(Vector2 { x: 1.5, y: 2.0 });
}
",
    );
}

// The examples use modules from every default feature.
#[cfg(feature = "core")]
#[test]
fn examples_compile() {
    compile("hello.xur", include_str!("../example/hello.xur"));
    compile("tracing.xur", include_str!("../example/tracing.xur"));
    compile("hooking.xur", include_str!("../example/hooking.xur"));
    compile(
        "game_inspector.xur",
        include_str!("../example/game_inspector.xur"),
    );
    compile("godot.xur", include_str!("../example/godot.xur"));
    compile(
        "megabonk_discover.xur",
        include_str!("../example/megabonk_discover.xur"),
    );
    // `std::re::dotnet` / `re::elf` / `re::asm::x86` static analysis — no live
    // stub module, so they compile under the base registry.
    compile(
        "megabonk_disasm.xur",
        include_str!("../example/megabonk_disasm.xur"),
    );
    compile(
        "sts2_discover.xur",
        include_str!("../example/sts2_discover.xur"),
    );
    compile(
        "sts2/discover.xur",
        include_str!("../example/sts2/discover.xur"),
    );
    // RoR2 is a Mono game: discovery reads its managed assemblies via
    // `std::re::dotnet` (no live stub module), like the sts2 discover above.
    compile(
        "ror2_discover.xur",
        include_str!("../example/ror2_discover.xur"),
    );
}

#[test]
#[cfg(feature = "il2cpp-runtime")]
fn il2cpp_examples_compile() {
    compile(
        "il2cpp_hooks.xur",
        include_str!("../example/il2cpp_hooks.xur"),
    );
}

#[test]
#[cfg(feature = "mono")]
fn mono_examples_compile() {
    compile("mono_hello.xur", include_str!("../example/mono_hello.xur"));
}

// `#[mono_proxy]` with both field forms: a typed `FieldOf<T>` (gaining a
// bound view with a `Field<T>`) and a raw `i64` offset. Checks the macro
// expansion resolves — the typed `cb.max_health.set(..)` path and the raw
// `.deref(..)` path both type-check.
#[test]
#[cfg(feature = "mono")]
fn mono_proxy_typed_fields_expand_and_resolve() {
    compile(
        "mono_typed_proxy.xur",
        r#"
use std::stub::mono;
use std::stub::mono::mono_proxy;

#[mono_proxy(asm="RoR2", ns="RoR2", class="CharacterBody")]
struct Body {
#[mono_field="maxHealth"]
max_health: mono::FieldOf<f32>
#[mono_field="level"]
level: mono::FieldOf<i32>
#[mono_field="master"]
master_off: i64
}

fn tweak(rt: mono::Runtime, obj: mono::Object) -> Result<()> {
let body = Body::from_runtime(rt)?;
// Bound view: one bind, then typed get/set across fields.
let cb = body.bind(obj);
cb.max_health.set(cb.max_health.get() + 100.0);
cb.level.set(99);
// Per-field bind also works, and the raw offset drives `deref`.
let _ = body.max_health.bind(obj).get();
let _ = obj.deref(body.master_off);
Ok(())
}

fn main() {}
"#,
    );
}

// The common UnityEngine wrappers (hao-mono-unity) exposed as script types:
// build from an Object, read/write Transform position/scale via Vector3, walk
// Component -> Transform/GameObject, and read a UnityObject's name.
#[test]
#[cfg(feature = "mono")]
fn mono_unity_wrappers_resolve() {
    compile(
        "mono_unity.xur",
        r#"
use std::stub::mono;

fn demo(obj: mono::Object) -> Result<()> {
let t = mono::unity::Transform::from_object(obj);
let p = t.position()?;
t.set_position(mono::unity::Vector3::new(p.x() + 10.0, p.y(), p.z()))?;
t.set_local_scale(mono::unity::Vector3::new(2.0, 2.0, 2.0))?;
let _parent = t.parent()?;

let comp = mono::unity::Component::from_object(obj);
let _ = comp.transform()?;
let go = comp.game_object()?;
go.set_active(true)?;
let _active = go.active_self()?;
let _t2 = go.transform()?;

let uo = mono::unity::UnityObject::from_address(obj.address());
match uo.name()? {
    Some(n) => std::io::println("{}", n),
    None => {}
}
Ok(())
}

fn main() {}
"#,
    );
}

// `Field` / `FieldOf` values are made, bound and passed around by a script
// with no runtime attached; reading one then is an error the script gets,
// not a read of whatever is at the offset. (Reads and writes of a live
// object's fields are in `tests/mono_objects.rs`, against a real Mono.)
#[test]
#[cfg(feature = "mono")]
fn mono_fields_round_trip_through_the_vm() {
    let src = r#"
use std::stub::mono;

fn main() -> bool {
    let obj = mono::null();
    // A resolved offset+width bound to the object (what #[mono_field] makes).
    let speed = mono::field_of::<f32>(8);
    let bound = speed.bind(obj);
    let level = mono::field::<i32>(obj, 16);
    bound.address() == 8 && level.address() == 16
}
"#;
    let registry = make_registry();
    let loader = MemoryFileLoader::new([("fields.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("fields.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(
        diags.is_empty(),
        "{:?}",
        diags.iter().map(|d| &d.message).collect::<Vec<_>>()
    );
    let vm = xur_vm::Vm::new(program, registry, Box::new(std::io::sink()));
    match vm.run_fn("main") {
        Some(Ok(value)) => assert_eq!(value, xur_runtime::Value::Bool(true)),
        Some(Err(e)) => panic!("{}", e.message()),
        None => panic!("no main"),
    }
}

// Hooks with a declared signature, on CoreCLR and Mono method pointers:
// the turbofish is checked, and the callback's parameters take its types.
#[test]
#[cfg(all(feature = "mono", feature = "hao-runtime"))]
fn method_hook_as_resolves() {
    compile(
        "hook_as.xur",
        r#"
use std::stub::coreclr;
use std::stub::mono;

fn hook_clr(teleport: coreclr::MethodPtr) -> Result<()> {
teleport.hook_as::<fn(coreclr::ManagedObject, mono::unity::Vector3, f32) -> f32>(
    |this, pos, yaw| if pos.y() < -100.0 { Some(0.0) } else { None })?;
teleport.hook_args_as::<fn(coreclr::ManagedObject, i32, i32, i32, i32, i32)>(
    |this, a, b, c, d, e| (this, a, b, c, d, 0))?;
Ok(())
}

fn hook_mono(teleport: mono::MethodPtr) -> Result<()> {
teleport.hook_as::<fn(mono::Object, mono::unity::Vector3)>(|this, pos| Some(()))?;
Ok(())
}

fn main() {}
"#,
    );
}

// Texture readback as script types: a Sprite / Texture2D reads back to an
// Image whose width/height/data feed an overlay upload.
#[test]
#[cfg(feature = "mono")]
fn mono_unity_texture_readback_resolves() {
    compile(
        "mono_unity_texture.xur",
        r#"
use std::stub::mono;

fn icon(obj: mono::Object) -> Result<bytes> {
let sprite = mono::unity::Sprite::from_object(obj);
let tex = sprite.texture()?;
let _ = (tex.width()?, tex.height()?, tex.is_readable()?);
let img = sprite.read_rgba()?;
let _ = img.width() * img.height();
let _direct = mono::unity::Texture2D::from_address(tex.address()).read_rgba()?;
Ok(img.data())
}

fn main() {}
"#,
    );
}

// Overloads that share a count, picked by parameter types via `sig=`, and
// a reflective call on an object's runtime class with `Object.invoke`.
#[test]
#[cfg(feature = "mono")]
fn mono_sig_and_invoke_resolve() {
    compile(
        "mono_sig_invoke.xur",
        r#"
use std::stub::mono;
use std::stub::mono::mono_proxy;

#[mono_proxy(asm="RoR2", ns="RoR2", class="PickupCatalog")]
struct PickupCat {
#[mono_method(name="FindPickupIndex", sig="RoR2.ItemIndex")]
find_pickup_index: mono::MethodPtr
#[mono_method(name="GetPickupDef", params=1)]
get_pickup_def: mono::MethodPtr
}

fn icon(rt: mono::Runtime, def: mono::Object) -> Result<mono::Object> {
let cat = PickupCat::from_runtime(rt)?;
let _ = cat.find_pickup_index.call(3);
let blit = rt.find_method_sig("UnityEngine.CoreModule", "UnityEngine.Graphics", "Blit",
    ["UnityEngine.Texture", "UnityEngine.RenderTexture"])?;
let _ = blit.address();
let aodr = def.invoke("GetIconAODR", false, (), ())?;
Ok(aodr.invoke("WaitForCompletion")?)
}

fn main() {}
"#,
    );
}

#[test]
#[cfg(all(feature = "mono", feature = "overlay"))]
fn ror2_trainer_compiles() {
    compile_files(&[
        ("ror2/main.xur", include_str!("../example/ror2/main.xur")),
        (
            "ror2/proxies.xur",
            include_str!("../example/ror2/proxies.xur"),
        ),
        ("ror2/ui.xur", include_str!("../example/ror2/ui.xur")),
    ]);
}

#[test]
#[cfg(feature = "egui")]
fn egui_overlay_example_compiles() {
    compile(
        "egui_overlay.xur",
        include_str!("../example/egui_overlay.xur"),
    );
}

// The Megabonk trainer draws the objective box with the typed Unity bindings
// (il2cpp-unity) onto the shape Canvas (overlay), so it needs all three
// surfaces registered to resolve.
#[test]
#[cfg(all(feature = "egui", feature = "il2cpp-unity", feature = "overlay"))]
fn megabonk_trainer_compiles() {
    compile_files(&[
        (
            "megabonk/main.xur",
            include_str!("../example/megabonk/main.xur"),
        ),
        (
            "megabonk/proxies.xur",
            include_str!("../example/megabonk/proxies.xur"),
        ),
        (
            "megabonk/ui.xur",
            include_str!("../example/megabonk/ui.xur"),
        ),
    ]);
}

#[test]
#[cfg(feature = "core")]
fn overlay_examples_compile() {
    compile_files(&[
        ("sts2/main.xur", include_str!("../example/sts2/main.xur")),
        (
            "sts2/proxies.xur",
            include_str!("../example/sts2/proxies.xur"),
        ),
        ("sts2/ui.xur", include_str!("../example/sts2/ui.xur")),
        (
            "sts2/catalog.xur",
            include_str!("../example/sts2/catalog.xur"),
        ),
        ("sts2/map.xur", include_str!("../example/sts2/map.xur")),
        (
            "sts2/forecast.xur",
            include_str!("../example/sts2/forecast.xur"),
        ),
        ("sts2/ahead.xur", include_str!("../example/sts2/ahead.xur")),
        (
            "sts2/unknown.xur",
            include_str!("../example/sts2/unknown.xur"),
        ),
    ]);
    compile(
        "overlay_draw.xur",
        include_str!("../example/overlay_draw.xur"),
    );
    compile(
        "overlay_windows.xur",
        include_str!("../example/overlay_windows.xur"),
    );
    // Same coreclr + godot + egui surface as sts2, in a single file.
    compile(
        "godot_scene.xur",
        include_str!("../example/godot_scene.xur"),
    );
}

#[cfg(feature = "core")]
mod sts2_map;
