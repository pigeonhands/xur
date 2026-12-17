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
pub(super) struct Vector3 {
    x: f32,
    y: f32,
    z: f32,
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

/// A managed `UnityEngine.Object`, held by object address. Named `UnityObject`
/// to avoid colliding with the module's `Object`.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
pub(super) struct UnityObject(usize);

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
                Ok(Vector3::of(
                    clr(unity::Transform(t.0).position(runtime()?))?,
                ))
            })
            .named_method(
                "set_position",
                &["position"],
                |t: &Transform, position: Vector3| -> Result<(), Error> {
                    clr(unity::Transform(t.0).set_position(runtime()?, position.hao()))
                },
            )
            .method("local_scale", |t: &Transform| -> Result<Vector3, Error> {
                Ok(Vector3::of(clr(
                    unity::Transform(t.0).local_scale(runtime()?)
                )?))
            })
            .named_method(
                "set_local_scale",
                &["scale"],
                |t: &Transform, scale: Vector3| -> Result<(), Error> {
                    clr(unity::Transform(t.0).set_local_scale(runtime()?, scale.hao()))
                },
            )
            .method("parent", |t: &Transform| -> Result<Transform, Error> {
                Ok(Transform(clr(unity::Transform(t.0).parent(runtime()?))?.0))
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
                Ok(Transform(
                    clr(unity::GameObject(g.0).transform(runtime()?))?.0,
                ))
            })
            .named_method(
                "set_active",
                &["active"],
                |g: &GameObject, active: bool| -> Result<(), Error> {
                    clr(unity::GameObject(g.0).set_active(runtime()?, active))
                },
            )
            .method("active_self", |g: &GameObject| -> Result<bool, Error> {
                clr(unity::GameObject(g.0).active_self(runtime()?))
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
                Ok(Transform(
                    clr(unity::Component(c.0).transform(runtime()?))?.0,
                ))
            })
            .method(
                "game_object",
                |c: &Component| -> Result<GameObject, Error> {
                    Ok(GameObject(
                        clr(unity::Component(c.0).game_object(runtime()?))?.0,
                    ))
                },
            );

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
                clr(unity::UnityObject(o.0).name(runtime()?))
            });
    });
}
