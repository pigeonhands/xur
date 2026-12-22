//! Script bindings for common `UnityEngine` types, wrapping
//! [`hao_mono_unity`]'s typed wrappers over the attached Mono runtime.
//!
//! Each type is a managed object held by a GC handle, like the module's
//! [`Object`](super::register_object); its methods call the real Unity
//! property getters/setters through the runtime captured at
//! [`attach`](super::attach). Build one from an `Object` with
//! `Transform::from_object(obj)` (or `from_address(addr)`, which roots the
//! object at an address at once), or get one from another wrapper
//! (`component.transform()`, `game_object.transform()`, …); `object()` gives
//! the `Object` back.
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
use xur_runtime::registry::TypeBuilder;
use xur_runtime::{Raise, Registry, RuntimeError};

use super::MonoObject;
use super::managed::{self, Error, RUNTIME};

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

/// Pixels read back from a texture: RGBA8, rows top-down.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct Image(unity::Image);

/// A script type over a managed Unity object, held by GC handle.
trait UnityHandle: Facet<'static> + Clone + Send + Sync + 'static {
    fn of(object: MonoObject) -> Self;
    fn object(&self) -> &MonoObject;
}

/// Declares the script types over Unity objects.
macro_rules! unity_handles {
    ($($(#[$attribute:meta])* $handle:ident;)*) => {$(
        $(#[$attribute])*
        #[derive(Facet, Clone)]
        #[facet(opaque)]
        pub(super) struct $handle(MonoObject);

        impl UnityHandle for $handle {
            fn of(object: MonoObject) -> Self {
                Self(object)
            }

            fn object(&self) -> &MonoObject {
                &self.0
            }
        }
    )*};
}

unity_handles! {
    /// A managed `UnityEngine.Transform`.
    Transform;
    /// A managed `UnityEngine.GameObject`.
    GameObject;
    /// A managed `UnityEngine.Component`.
    Component;
    /// A managed `UnityEngine.Sprite`.
    Sprite;
    /// A managed `UnityEngine.Texture2D`.
    Texture2D;
    /// A managed `UnityEngine.Object`. Named `UnityObject` to avoid colliding
    /// with the module's `Object`.
    UnityObject;
}

/// Gives a handle a method returning the hao wrapper of the object it holds.
macro_rules! hao_wrappers {
    ($($handle:ident . $method:ident -> $wrapper:ident;)*) => {$(
        impl $handle {
            fn $method(&self) -> Result<unity::$wrapper, Error> {
                let address = managed::object::address(&self.0)?;
                // SAFETY: the address is null or that of the object the
                // handle roots, read just now on this thread, which the
                // runtime attaches for the call the wrapper makes next. The
                // script vouches that the object is of the wrapper's type.
                Ok(unsafe { unity::$wrapper::from_addr(address) })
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

/// The handle for the object at `address`, which a Unity getter just
/// returned.
fn returned<H: UnityHandle>(address: usize) -> Result<H, Error> {
    // SAFETY: the runtime just returned the address to this attached
    // thread, which has held it in a local since.
    unsafe { managed::object::at_address(address) }.map(H::of)
}

/// Registers what every handle has: `from_object`, `from_address`,
/// `address` and `object`.
fn register_handle<H: UnityHandle>(ty: &mut TypeBuilder<'_, H>) {
    ty.named_function("from_object", &["object"], |object: MonoObject| -> H {
        H::of(object)
    })
    // Roots the object at an address at once, like `mono::from_address`.
    .named_function("from_address", &["addr"], |addr: i64| -> Raise<H> {
        let address = usize::try_from(addr)
            .map_err(|_| RuntimeError::new(format!("{addr} is not an address")));
        Raise(address.and_then(|address| {
            // SAFETY: the script vouches that the address is null or that
            // of a live object it got on this thread and has held since.
            unsafe { managed::object::at_address(address) }
                .map(H::of)
                .map_err(|error| RuntimeError::new(format!("from_address: {error}")))
        }))
    })
    // Where the object is right now: an identity to compare or log.
    .method("address", |handle: &H| -> Raise<i64> {
        Raise(
            managed::object::address(handle.object())
                .map(|address| address as i64)
                .map_err(|error| RuntimeError::new(format!("address: {error}"))),
        )
    })
    .method("object", |handle: &H| -> MonoObject {
        handle.object().clone()
    });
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

        let mut transform = m.ty_named::<Transform>("Transform");
        register_handle(&mut transform);
        transform
            .method("position", |t: &Transform| -> Result<Vector3, Error> {
                Ok(Vector3::of(clr(t.hao()?.position(runtime()?))?))
            })
            .named_method(
                "set_position",
                &["position"],
                |t: &Transform, position: Vector3| -> Result<(), Error> {
                    clr(t.hao()?.set_position(runtime()?, position.hao()))
                },
            )
            .method("local_scale", |t: &Transform| -> Result<Vector3, Error> {
                Ok(Vector3::of(clr(t.hao()?.local_scale(runtime()?))?))
            })
            .named_method(
                "set_local_scale",
                &["scale"],
                |t: &Transform, scale: Vector3| -> Result<(), Error> {
                    clr(t.hao()?.set_local_scale(runtime()?, scale.hao()))
                },
            )
            .method("parent", |t: &Transform| -> Result<Transform, Error> {
                returned(clr(t.hao()?.parent(runtime()?))?.addr())
            });

        let mut game_object = m.ty_named::<GameObject>("GameObject");
        register_handle(&mut game_object);
        game_object
            .method("transform", |g: &GameObject| -> Result<Transform, Error> {
                returned(clr(g.hao()?.transform(runtime()?))?.addr())
            })
            .named_method(
                "set_active",
                &["active"],
                |g: &GameObject, active: bool| -> Result<(), Error> {
                    clr(g.hao()?.set_active(runtime()?, active))
                },
            )
            .method("active_self", |g: &GameObject| -> Result<bool, Error> {
                clr(g.hao()?.active_self(runtime()?))
            });

        let mut component = m.ty_named::<Component>("Component");
        register_handle(&mut component);
        component
            .method("transform", |c: &Component| -> Result<Transform, Error> {
                returned(clr(c.hao()?.transform(runtime()?))?.addr())
            })
            .method(
                "game_object",
                |c: &Component| -> Result<GameObject, Error> {
                    returned(clr(c.hao()?.game_object(runtime()?))?.addr())
                },
            );

        let mut sprite = m.ty_named::<Sprite>("Sprite");
        register_handle(&mut sprite);
        sprite
            .method("texture", |s: &Sprite| -> Result<Texture2D, Error> {
                returned(clr(s.hao()?.texture(runtime()?))?.addr())
            })
            // Main thread only (GPU readback): see the module docs.
            .method("read_rgba", |s: &Sprite| -> Result<Image, Error> {
                Ok(Image(clr(s.hao()?.read_rgba(runtime()?))?))
            });

        let mut texture = m.ty_named::<Texture2D>("Texture2D");
        register_handle(&mut texture);
        texture
            .method("width", |t: &Texture2D| -> Result<i64, Error> {
                Ok(clr(t.hao_texture()?.width(runtime()?))? as i64)
            })
            .method("height", |t: &Texture2D| -> Result<i64, Error> {
                Ok(clr(t.hao_texture()?.height(runtime()?))? as i64)
            })
            .method("is_readable", |t: &Texture2D| -> Result<bool, Error> {
                clr(t.hao_texture()?.is_readable(runtime()?))
            })
            // Main thread only (GPU readback when not CPU-readable).
            .method("read_rgba", |t: &Texture2D| -> Result<Image, Error> {
                Ok(Image(clr(t.hao()?.read_rgba(runtime()?))?))
            });

        m.ty_named::<Image>("Image")
            .method("width", |i: &Image| -> i64 { i.0.width as i64 })
            .method("height", |i: &Image| -> i64 { i.0.height as i64 })
            .method("data", |i: &Image| -> Vec<u8> { i.0.rgba.clone() });

        let mut unity_object = m.ty_named::<UnityObject>("UnityObject");
        register_handle(&mut unity_object);
        unity_object.method("name", |o: &UnityObject| -> Result<Option<String>, Error> {
            clr(o.hao()?.name(runtime()?))
        });
    });
}
