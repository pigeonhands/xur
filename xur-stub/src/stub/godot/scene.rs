//! Scene tree traversal — Godot's node methods called on handles.
//!
//! A node is a [`ManagedObject`]: each function here calls the node's
//! method with the node read out of its handle inside managed code, and
//! hands a node it returns back rooted in a handle of its own.

use hao_godot::engine::{engine, godot_object, node, scene_tree};
use hao_runtime::{Binding, ObjectHandle, Runtime};
use xur_runtime::registry::ModuleBuilder;

use super::GodotError;
use crate::stub::coreclr::ManagedObject;
use crate::stub::managed::object::ObjectValue;
use crate::stub::managed::rooted::Rooted;

fn failed(error: hao_runtime::Error) -> GodotError {
    GodotError::Failed(error.to_string())
}

/// Calls `method`, a method of `node`'s returning an object, on `node` with
/// `arguments`, and returns the result rooted. A null result is
/// [`GodotError::NullPointer`].
fn object_from(
    runtime: &Runtime,
    method: &Binding,
    node: &ManagedObject,
    arguments: &[u64],
) -> Result<ManagedObject, GodotError> {
    let pointer = method.resolve(runtime).map_err(failed)?;
    with_handle(runtime, node, |receiver| {
        // SAFETY: the binding is a method of the node's class taking these
        // arguments and returning an object, checked when it was resolved.
        unsafe { runtime.call_on_handle_returning_handle(pointer, receiver, arguments) }
    })
    .map(Rooted::from_handle)?
    .map(|rooted| ManagedObject::from_rooted(Some(rooted)))
    .ok_or(GodotError::NullPointer)
}

/// Runs `call` with `node`'s handle (the handle for `null` for a null node).
fn with_handle<T>(
    runtime: &Runtime,
    node: &ManagedObject,
    call: impl FnOnce(&ObjectHandle) -> hao_runtime::Result<T>,
) -> Result<T, GodotError> {
    // SAFETY: 0 is the handle for `null`, which owns nothing.
    let null = unsafe { ObjectHandle::from_raw(runtime, 0) };
    let handle = node.rooted().map_or(&null, |rooted| rooted.handle());
    call(handle).map_err(failed)
}

/// The game's `SceneTree` (`Engine.GetMainLoop()`).
fn scene_tree(runtime: &Runtime) -> Result<ManagedObject, GodotError> {
    let get_main_loop = engine::GET_MAIN_LOOP.resolve(runtime).map_err(failed)?;
    // SAFETY: `MainLoop Engine.GetMainLoop()` is static and takes nothing.
    let tree = unsafe { runtime.call_returning_handle(get_main_loop, &[]) }.map_err(failed)?;
    Rooted::from_handle(tree)
        .map(|rooted| ManagedObject::from_rooted(Some(rooted)))
        .ok_or(GodotError::NullPointer)
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.function("scene_tree", || -> Result<ManagedObject, GodotError> {
        scene_tree(hao_godot::runtime().map_err(failed)?)
    });

    m.function("root", || -> Result<ManagedObject, GodotError> {
        let runtime = hao_godot::runtime().map_err(failed)?;
        let tree = scene_tree(runtime)?;
        object_from(runtime, &scene_tree::GET_ROOT, &tree, &[])
    });

    m.named_function(
        "child",
        &["node", "index"],
        |node: ManagedObject, index: i64| -> Result<ManagedObject, GodotError> {
            let runtime = hao_godot::runtime().map_err(failed)?;
            let index = i32::try_from(index)
                .map_err(|_| GodotError::Failed(format!("{index} is not a child index")))?;
            // GetChild(int idx, bool includeInternal = false)
            object_from(runtime, &node::GET_CHILD, &node, &[index as u32 as u64, 0])
        },
    );

    m.named_function(
        "child_count",
        &["node"],
        |node: ManagedObject| -> Result<i64, GodotError> {
            let runtime = hao_godot::runtime().map_err(failed)?;
            let get_child_count = node::GET_CHILD_COUNT.resolve(runtime).map_err(failed)?;
            // GetChildCount(bool includeInternal = false)
            let count = with_handle(runtime, &node, |receiver| {
                // SAFETY: `int Node.GetChildCount(bool)`, called on the node.
                unsafe { runtime.call_on_handle(get_child_count, receiver, &[0]) }
            })?;
            Ok(i64::from(count as i32))
        },
    );

    m.named_function(
        "node_name",
        &["node"],
        |node: ManagedObject| -> Result<String, GodotError> {
            let runtime = hao_godot::runtime().map_err(failed)?;
            let to_string = godot_object::TO_STRING.resolve(runtime).map_err(failed)?;
            let name = with_handle(runtime, &node, |receiver| {
                // SAFETY: `string GodotObject.ToString()`, called on the node.
                unsafe { runtime.call_on_handle_returning_string(to_string, receiver, &[]) }
            })?;
            Ok(name.unwrap_or_else(|| "?".into()))
        },
    );
}
