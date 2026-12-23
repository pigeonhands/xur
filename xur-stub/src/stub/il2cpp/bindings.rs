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
//! Each class wraps the raw-reflection [`XurUnityObject`] (`il2cpp::Object`),
//! so it keeps the managed object alive as that does; `of`/`object` go from
//! one to the other. hao resolves and checks every method, so this layer stays a
//! thin, hand-written delegation (hao cannot depend on xur, so the boundary is
//! not macro-generated); the set grows as mods need more.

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
#[derive(Facet, Clone)]
#[facet(opaque)]
struct Camera(XurUnityObject);

/// `UnityEngine.Transform`.
#[derive(Facet, Clone)]
#[facet(opaque)]
struct Transform(XurUnityObject);

/// `UnityEngine.GameObject`.
#[derive(Facet, Clone)]
#[facet(opaque)]
struct GameObject(XurUnityObject);

macro_rules! display_address {
    ($($t:ident),*) => {$(
        impl std::fmt::Display for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, concat!(stringify!($t), "(0x{:x})"), self.0.address())
            }
        }
    )*};
}
display_address!(Camera, Transform, GameObject);

impl Camera {
    fn hao(&self) -> unity::Camera {
        // SAFETY: only Unity's own `Camera.main` makes one.
        unsafe { unity::Camera::from_object(self.0.obj()) }
    }
}
impl Transform {
    fn hao(&self) -> unity::Transform {
        // SAFETY: `Transform.of` takes the script's word that its object is one.
        unsafe { unity::Transform::from_object(self.0.obj()) }
    }
}
impl GameObject {
    fn hao(&self) -> unity::GameObject {
        // SAFETY: only Unity's own `GameObject.Find` makes one.
        unsafe { unity::GameObject::from_object(self.0.obj()) }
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
            .map(|camera| Camera(XurUnityObject::from_obj(camera.object())))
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
        Transform(object)
    });
    ty.method("object", |transform: &Transform| -> XurUnityObject {
        transform.0.clone()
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
            .map(|found| GameObject(XurUnityObject::from_obj(found.object())))
    });
    ty.method(
        "transform",
        |game_object: &GameObject| -> Raise<Transform> {
            game_object
                .hao()
                .transform()
                .raise_with("GameObject.transform", |transform| {
                    Transform(XurUnityObject::from_obj(transform.object()))
                })
        },
    );
    ty.method("object", |game_object: &GameObject| -> XurUnityObject {
        game_object.0.clone()
    });
}

/// Where a transform is on the overlay, seen by the main camera; `None` when
/// it is behind the camera or anything along the way fails.
fn world_to_overlay(transform: rt::Object) -> Option<ScreenPos> {
    started::runtime().ok()?;
    let camera = unity::Camera::main().ok().flatten()?;
    // SAFETY: the script's word that the object is a transform.
    let transform = unsafe { unity::Transform::from_object(transform) };
    let position = transform.position().ok()?;
    let point = camera.world_to_overlay(position).ok().flatten()?;
    Some(ScreenPos {
        x: point.x.into(),
        y: point.y.into(),
    })
}
