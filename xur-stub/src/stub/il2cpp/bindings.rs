//! `std::stub::il2cpp::bindings` — typed Unity binding *classes* for scripts.
//!
//! Where `std::stub::il2cpp` reaches the game by raw reflection (class/field/
//! method lookup by string), these are the typed, signature-checked bindings of
//! [`hao_il2cpp_unity`] — `Camera`, `Transform`, `GameObject` — surfaced as
//! script types with methods. Unlike the raw path, they marshal Unity value
//! types (`Vector3`) by value, so a script can project a world position to the
//! screen:
//!
//! ```text
//! let cam = bindings::Camera::main()?;
//! let tf  = bindings::Transform::of(objective_target);
//! let sp  = cam.world_to_screen_point(tf.position());
//! ```
//!
//! and [`world_to_overlay`](fn@self::register) wraps the common ESP case
//! (project a transform to overlay points, flipping Unity's bottom-left origin
//! to egui's top-left) in one call.
//!
//! Each class is a `Copy` pointer wrapper over the managed object, bridged to
//! and from the raw-reflection [`XurUnityObject`] (`il2cpp::Object`) with
//! `of`/`object`. hao resolves and checks every method, so this layer stays a
//! thin, hand-written delegation (hao cannot depend on xur, so the boundary is
//! not macro-generated); the set grows as mods need more.

use std::ffi::c_void;

use facet::Facet;
use hao_il2cpp_runtime as rt;
use hao_il2cpp_unity as unity;
use hao_il2cpp_unity::Vector3;
use xur_runtime::{Raise, RaiseExt, Registry, XurStr};

use crate::stub::il2cpp::{XurUnityObject, started};

/// A point in overlay points (egui's coordinate space, top-left origin), from
/// [`world_to_overlay`].
#[derive(Facet, Clone, Copy)]
#[repr(C)]
struct ScreenPos {
    /// Distance from the left edge, in overlay points.
    x: f64,
    /// Distance from the top edge, in overlay points.
    y: f64,
}

/// `UnityEngine.Camera`.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
struct Camera(usize);
unsafe impl Send for Camera {}
unsafe impl Sync for Camera {}

/// `UnityEngine.Transform`.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
struct Transform(usize);
unsafe impl Send for Transform {}
unsafe impl Sync for Transform {}

/// `UnityEngine.GameObject`.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
struct GameObject(usize);
unsafe impl Send for GameObject {}
unsafe impl Sync for GameObject {}

macro_rules! display_ptr {
    ($($t:ident),*) => {$(
        impl std::fmt::Display for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, concat!(stringify!($t), "(0x{:x})"), self.0)
            }
        }
    )*};
}
display_ptr!(Camera, Transform, GameObject);

fn ptr_of(object: rt::Object) -> usize {
    object.as_ptr() as usize
}

fn object_at(ptr: usize) -> rt::Object {
    // SAFETY: the address is null, one the runtime gave the script, or one
    // the script vouches is a live managed object.
    unsafe { rt::Object::from_ptr(ptr as *mut c_void) }
}

impl Camera {
    fn hao(self) -> unity::Camera {
        unity::Camera(object_at(self.0))
    }
}
impl Transform {
    fn hao(self) -> unity::Transform {
        unity::Transform(object_at(self.0))
    }
}
impl GameObject {
    fn hao(self) -> unity::GameObject {
        unity::GameObject(object_at(self.0))
    }
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::il2cpp::bindings", |m| {
        started::note_used();
        m.reflect_type::<ScreenPos>(ScreenPos::SHAPE.type_identifier);

        register_camera(m);
        register_transform(m);
        register_game_object(m);

        m.named_function(
            "world_to_overlay",
            &["transform"],
            |transform: XurUnityObject| -> Option<ScreenPos> { world_to_overlay(transform.obj()) },
        );
    });
}

fn register_camera(m: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<Camera>("Camera");
    ty.function("main", || -> Option<Camera> {
        started::runtime().ok()?;
        unity::Camera::main()
            .ok()
            .flatten()
            .map(|c| Camera(ptr_of(c.0)))
    });
    ty.named_method(
        "world_to_screen_point",
        &["world"],
        |camera: &Camera, world: Vector3| -> Raise<Vector3> {
            camera
                .hao()
                .world_to_screen_point(world)
                .raise("Camera.WorldToScreenPoint")
        },
    );
    ty.method("pixel_width", |camera: &Camera| -> Raise<i64> {
        camera
            .hao()
            .pixel_width()
            .raise_with("Camera.pixelWidth", |w| w as i64)
    });
    ty.method("pixel_height", |camera: &Camera| -> Raise<i64> {
        camera
            .hao()
            .pixel_height()
            .raise_with("Camera.pixelHeight", |h| h as i64)
    });
}

fn register_transform(m: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<Transform>("Transform");
    ty.named_function("of", &["object"], |object: XurUnityObject| -> Transform {
        Transform(ptr_of(object.obj()))
    });
    ty.method("object", |transform: &Transform| -> XurUnityObject {
        XurUnityObject::from_obj(object_at(transform.0))
    });
    ty.method("position", |transform: &Transform| -> Raise<Vector3> {
        transform.hao().position().raise("Transform.position")
    });
    ty.named_method(
        "set_position",
        &["position"],
        |transform: &Transform, position: Vector3| -> Raise<()> {
            transform
                .hao()
                .set_position(position)
                .raise("Transform.set_position")
        },
    );
}

fn register_game_object(m: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<GameObject>("GameObject");
    ty.named_function("find", &["name"], |name: XurStr| -> Option<GameObject> {
        started::runtime().ok()?;
        unity::GameObject::find(&name)
            .ok()
            .flatten()
            .map(|g| GameObject(ptr_of(g.0)))
    });
    ty.method(
        "transform",
        |game_object: &GameObject| -> Raise<Transform> {
            game_object
                .hao()
                .transform()
                .raise_with("GameObject.transform", |t| Transform(ptr_of(t.0)))
        },
    );
    ty.method("object", |game_object: &GameObject| -> XurUnityObject {
        XurUnityObject::from_obj(object_at(game_object.0))
    });
}

/// Where a transform is on the overlay, seen by the main camera; `None` when
/// it is behind the camera or anything along the way fails.
fn world_to_overlay(transform: rt::Object) -> Option<ScreenPos> {
    started::runtime().ok()?;
    let camera = unity::Camera::main().ok().flatten()?;
    let position = unity::Transform(transform).position().ok()?;
    let point = camera.world_to_overlay(position).ok().flatten()?;
    Some(ScreenPos {
        x: point.x.into(),
        y: point.y.into(),
    })
}
