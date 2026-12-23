//! Scene tree traversal: a script's nodes are [`ManagedObject`]s, on which
//! the functions here call hao-godot's [`SceneTree`] and [`Node`].

use hao_godot::engine::godot_object;
use hao_godot::{Node, SceneTree};
use hao_runtime::{ObjectHandle, SharedObjectHandle};
use xur_runtime::registry::ModuleBuilder;

use super::GodotError;
use crate::stub::coreclr::ManagedObject;
use crate::stub::managed::object::ObjectValue;

fn failed(error: hao_runtime::Error) -> GodotError {
    GodotError::Failed(error.to_string())
}

/// The handle of a script's object: the one for `null` for a null object.
pub(super) fn handle_of(
    runtime: &hao_runtime::Runtime,
    object: &ManagedObject,
) -> SharedObjectHandle {
    object.handle().cloned().unwrap_or_else(|| {
        // SAFETY: 0 is the handle for `null`, which owns nothing.
        unsafe { ObjectHandle::from_raw(runtime, 0) }.into()
    })
}

/// The node a script passed.
fn node_of(object: &ManagedObject) -> Result<Node, GodotError> {
    let runtime = hao_godot::runtime().map_err(failed)?;
    // SAFETY: the script vouches the object is a node; a null one is an
    // error to use.
    Ok(unsafe { Node::from_handle(handle_of(runtime, object)) })
}

/// A node as the object a script gets.
fn to_script(node: &Node) -> ManagedObject {
    ManagedObject::from_handle(Some(node.handle().clone()))
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.function("scene_tree", || -> Result<ManagedObject, GodotError> {
        let tree = SceneTree::current().map_err(failed)?;
        Ok(ManagedObject::from_handle(Some(tree.handle().clone())))
    });

    m.function("root", || -> Result<ManagedObject, GodotError> {
        let root = SceneTree::current().and_then(|tree| tree.root());
        root.map(|root| to_script(&root)).map_err(failed)
    });

    m.named_function(
        "child",
        &["node", "index"],
        |node: ManagedObject, index: i64| -> Result<ManagedObject, GodotError> {
            let index = i32::try_from(index)
                .map_err(|_| GodotError::Failed(format!("{index} is not a child index")))?;
            let child = node_of(&node)?.child(index).map_err(failed)?;
            child
                .map(|child| to_script(&child))
                .ok_or(GodotError::NullPointer)
        },
    );

    m.named_function(
        "child_count",
        &["node"],
        |node: ManagedObject| -> Result<i64, GodotError> {
            node_of(&node)?.child_count().map(i64::from).map_err(failed)
        },
    );

    m.named_function(
        "node_name",
        &["node"],
        |node: ManagedObject| -> Result<String, GodotError> {
            let runtime = hao_godot::runtime().map_err(failed)?;
            let to_string = godot_object::TO_STRING.resolve(runtime).map_err(failed)?;
            let node = handle_of(runtime, &node);
            // SAFETY: `string GodotObject.ToString()`, called on the node.
            let name = unsafe { runtime.call_on_handle_returning_string(to_string, &node, &[]) }
                .map_err(failed)?;
            Ok(name.unwrap_or_else(|| "?".into()))
        },
    );
}
