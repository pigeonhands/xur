//! Script bindings for common `UnityEngine` types, wrapping
//! [`hao_mono_unity`]'s typed wrappers over the attached Mono runtime.
//!
//! Each type is an opaque handle to a managed object, held by address; its
//! methods call the real Unity property getters/setters through the runtime
//! captured at [`attach`](super::attach). Build one from an
//! [`Object`](super::register_object) with `Transform::from_object(obj)` (or
//! `from_address(addr)`), or get one from another wrapper
//! (`component.transform()`, `game_object.transform()`, …).
//!
//! They live in the nested module `std::stub::mono::unity`:
//!
//! ```text
//! use std::stub::mono;
//! let t = mono::unity::Transform::from_object(obj);
//! let p = t.position();
//! t.set_position(mono::unity::Vector3::new(p.x() + 10.0, p.y(), p.z()));   // teleport
//! ```
//!
//! `Sprite` / `Texture2D` read a game image back to top-down RGBA8 as an
//! `Image`, ready for an overlay's `load_texture_rgba`. GPU-only textures (the
//! usual case for a game's assets) are read back through a render texture, so
//! this must run on Unity's main thread: queue it with `mono::dispatch` and
//! drain from a hook on a per-frame game method, then upload the `Image` from
//! the overlay.
//!
//! ```text
//! let img = mono::unity::Sprite::from_object(sprite).read_rgba()?;  // main thread
//! ctx.load_texture_rgba("icon", img.width(), img.height(), img.data()); // overlay
//! ```

use facet::Facet;
use hao_mono_unity::Vector3 as HaoVec3;
use hao_mono_unity::unity;
use xur_runtime::Registry;

use super::MonoObject;
use super::managed::{Error, RUNTIME};

/// The attached Mono runtime, or an error if `attach` hasn't run yet.
fn runtime() -> Result<&'static hao_runtime::Runtime, Error> {
    RUNTIME.get().ok_or(Error::NotInitialized)
}

/// Maps a hao-runtime error to the module's [`Error`].
fn clr<T>(r: hao_runtime::Result<T>) -> Result<T, Error> {
    r.map_err(|e| Error::Clr(e.to_string()))
}

/// A `UnityEngine.Vector3` value (three `f32`), used for positions and scales.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
#[repr(C)]
pub(crate) struct Vector3 {
    x: f32,
    y: f32,
    z: f32,
}

// SAFETY: Vector3 is repr(C) with exactly these three f32 fields.
unsafe impl hooking::native::NativeType for Vector3 {
    fn native_type() -> hooking::native::Type {
        use hooking::native::{Struct, Type};
        Struct::builder()
            .field(Type::F32)
            .field(Type::F32)
            .field(Type::F32)
            .build()
            .into()
    }
}

impl Vector3 {
    fn hao(self) -> HaoVec3 {
        HaoVec3 {
            x: self.x,
            y: self.y,
            z: self.z,
        }
    }

    fn of(v: HaoVec3) -> Self {
        Self {
            x: v.x,
            y: v.y,
            z: v.z,
        }
    }
}

/// A managed `UnityEngine.Transform`, held by object address.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
pub(super) struct Transform(usize);

/// A managed `UnityEngine.GameObject`, held by object address.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
pub(super) struct GameObject(usize);

/// A managed `UnityEngine.Component`, held by object address.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
pub(super) struct Component(usize);

/// A managed `UnityEngine.Sprite`, held by object address.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
pub(super) struct Sprite(usize);

/// A managed `UnityEngine.Texture2D`, held by object address.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
pub(super) struct Texture2D(usize);

/// Pixels read back from a texture: RGBA8, rows top-down.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct Image(unity::Image);

/// A managed `UnityEngine.Object`, held by object address. Named `UnityObject`
/// to avoid colliding with the module's `Object`.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
pub(super) struct UnityObject(usize);

/// Gives a handle a method returning the hao wrapper of the object it holds.
macro_rules! hao_wrappers {
    ($($handle:ident . $method:ident -> $wrapper:ident;)*) => {$(
        impl $handle {
            fn $method(&self) -> unity::$wrapper {
                // SAFETY: the script vouches that the address it made the
                // handle from is null or a live object of the wrapper's type;
                // an address from another wrapper's getter is the runtime's.
                unsafe { unity::$wrapper::from_addr(self.0) }
            }
        }
    )*};
}

hao_wrappers! {
    Transform.hao -> Transform;
    GameObject.hao -> GameObject;
    Component.hao -> Component;
    Sprite.hao -> Sprite;
    Texture2D.hao -> Texture2D;
    Texture2D.hao_texture -> Texture;
    UnityObject.hao -> UnityObject;
}

pub(super) fn register_unity(registry: &Registry) {
    registry.lazy_module("std::stub::mono::unity", |m| {
        m.ty_named::<Vector3>("Vector3")
            .named_function(
                "new",
                &["x", "y", "z"],
                |x: f64, y: f64, z: f64| -> Vector3 {
                    Vector3 {
                        x: x as f32,
                        y: y as f32,
                        z: z as f32,
                    }
                },
            )
            .method("x", |v: &Vector3| -> f64 { v.x as f64 })
            .method("y", |v: &Vector3| -> f64 { v.y as f64 })
            .method("z", |v: &Vector3| -> f64 { v.z as f64 });

        m.ty_named::<Transform>("Transform")
            .named_function(
                "from_object",
                &["object"],
                |object: MonoObject| -> Transform { Transform(object.0) },
            )
            .named_function("from_address", &["addr"], |addr: i64| -> Transform {
                Transform(addr as usize)
            })
            .method("address", |t: &Transform| -> i64 { t.0 as i64 })
            .method("position", |t: &Transform| -> Result<Vector3, Error> {
                Ok(Vector3::of(clr(t.hao().position(runtime()?))?))
            })
            .named_method(
                "set_position",
                &["position"],
                |t: &Transform, position: Vector3| -> Result<(), Error> {
                    clr(t.hao().set_position(runtime()?, position.hao()))
                },
            )
            .method("local_scale", |t: &Transform| -> Result<Vector3, Error> {
                Ok(Vector3::of(clr(t.hao().local_scale(runtime()?))?))
            })
            .named_method(
                "set_local_scale",
                &["scale"],
                |t: &Transform, scale: Vector3| -> Result<(), Error> {
                    clr(t.hao().set_local_scale(runtime()?, scale.hao()))
                },
            )
            .method("parent", |t: &Transform| -> Result<Transform, Error> {
                Ok(Transform(clr(t.hao().parent(runtime()?))?.addr()))
            });

        m.ty_named::<GameObject>("GameObject")
            .named_function(
                "from_object",
                &["object"],
                |object: MonoObject| -> GameObject { GameObject(object.0) },
            )
            .named_function("from_address", &["addr"], |addr: i64| -> GameObject {
                GameObject(addr as usize)
            })
            .method("address", |g: &GameObject| -> i64 { g.0 as i64 })
            .method("transform", |g: &GameObject| -> Result<Transform, Error> {
                Ok(Transform(clr(g.hao().transform(runtime()?))?.addr()))
            })
            .named_method(
                "set_active",
                &["active"],
                |g: &GameObject, active: bool| -> Result<(), Error> {
                    clr(g.hao().set_active(runtime()?, active))
                },
            )
            .method("active_self", |g: &GameObject| -> Result<bool, Error> {
                clr(g.hao().active_self(runtime()?))
            });

        m.ty_named::<Component>("Component")
            .named_function(
                "from_object",
                &["object"],
                |object: MonoObject| -> Component { Component(object.0) },
            )
            .named_function("from_address", &["addr"], |addr: i64| -> Component {
                Component(addr as usize)
            })
            .method("address", |c: &Component| -> i64 { c.0 as i64 })
            .method("transform", |c: &Component| -> Result<Transform, Error> {
                Ok(Transform(clr(c.hao().transform(runtime()?))?.addr()))
            })
            .method(
                "game_object",
                |c: &Component| -> Result<GameObject, Error> {
                    Ok(GameObject(clr(c.hao().game_object(runtime()?))?.addr()))
                },
            );

        m.ty_named::<Sprite>("Sprite")
            .named_function("from_object", &["object"], |object: MonoObject| -> Sprite {
                Sprite(object.0)
            })
            .named_function("from_address", &["addr"], |addr: i64| -> Sprite {
                Sprite(addr as usize)
            })
            .method("address", |s: &Sprite| -> i64 { s.0 as i64 })
            .method("texture", |s: &Sprite| -> Result<Texture2D, Error> {
                Ok(Texture2D(clr(s.hao().texture(runtime()?))?.addr()))
            })
            // Main thread only (GPU readback): see the module docs.
            .method("read_rgba", |s: &Sprite| -> Result<Image, Error> {
                Ok(Image(clr(s.hao().read_rgba(runtime()?))?))
            });

        m.ty_named::<Texture2D>("Texture2D")
            .named_function(
                "from_object",
                &["object"],
                |object: MonoObject| -> Texture2D { Texture2D(object.0) },
            )
            .named_function("from_address", &["addr"], |addr: i64| -> Texture2D {
                Texture2D(addr as usize)
            })
            .method("address", |t: &Texture2D| -> i64 { t.0 as i64 })
            .method("width", |t: &Texture2D| -> Result<i64, Error> {
                Ok(clr(t.hao_texture().width(runtime()?))? as i64)
            })
            .method("height", |t: &Texture2D| -> Result<i64, Error> {
                Ok(clr(t.hao_texture().height(runtime()?))? as i64)
            })
            .method("is_readable", |t: &Texture2D| -> Result<bool, Error> {
                clr(t.hao_texture().is_readable(runtime()?))
            })
            // Main thread only (GPU readback when not CPU-readable).
            .method("read_rgba", |t: &Texture2D| -> Result<Image, Error> {
                Ok(Image(clr(t.hao().read_rgba(runtime()?))?))
            });

        m.ty_named::<Image>("Image")
            .method("width", |i: &Image| -> i64 { i.0.width as i64 })
            .method("height", |i: &Image| -> i64 { i.0.height as i64 })
            .method("data", |i: &Image| -> Vec<u8> { i.0.rgba.clone() });

        m.ty_named::<UnityObject>("UnityObject")
            .named_function(
                "from_object",
                &["object"],
                |object: MonoObject| -> UnityObject { UnityObject(object.0) },
            )
            .named_function("from_address", &["addr"], |addr: i64| -> UnityObject {
                UnityObject(addr as usize)
            })
            .method("address", |o: &UnityObject| -> i64 { o.0 as i64 })
            .method("name", |o: &UnityObject| -> Result<Option<String>, Error> {
                clr(o.hao().name(runtime()?))
            });
    });
}
