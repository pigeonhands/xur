//! `std::stub::godot::bindings` — typed Godot binding *classes* for scripts.
//!
//! Where `std::stub::godot` reaches the game by raw reflection and scene-tree
//! traversal (nodes are [`ManagedObject`]s), these are the typed,
//! signature-checked bindings of [`hao_godot`] — `Control`, `Node2D` — surfaced
//! as script types with methods. Their value over the raw path is marshalling a
//! Godot `Vector2` by value (`coreclr::call` returns only a single integer, so a
//! struct-by-value return like `Control.GlobalPosition` is out of its reach),
//! reading a control's own tooltip text, and reading a node's name or checking it
//! is still alive without the script wiring those methods up by hand — so a script
//! can place an overlay label on a UI node:
//!
//! ```text
//! let point = godot::child(map_screen, i)?;   // a ManagedObject from traversal
//! let ctrl  = bindings::Control::of(point);
//! if ctrl.is_valid() && ctrl.is_visible_in_tree() {
//!     let pos   = ctrl.global_position();       // Vector2, viewport design px
//!     let size  = ctrl.size();                  // Vector2
//!     let label = ctrl.tooltip_text();          // the game's own text, or None
//!     let name  = ctrl.name();                  // the scene-node name, or None
//! }
//! ```
//!
//! `name` and `is_valid` are `Node`/`GodotObject` methods (a `Control` is both),
//! so they resolve through hao's [`node`](hao_godot::engine::node) and
//! [`godot_object`](hao_godot::engine::godot_object) bindings.
//!
//! Each class holds the managed object by the same GC handle as the
//! raw-reflection [`ManagedObject`] it is bridged to and from with
//! `of`/`object`. hao resolves and
//! checks every method, so this layer stays a thin, hand-written delegation (hao
//! cannot depend on xur, so the boundary is not macro-generated); the set grows
//! as mods need more.

use facet::Facet;
use hao_godot::Vector2;
use xur_runtime::{Raise, RaiseExt, Registry};

use crate::stub::coreclr::ManagedObject;
use crate::stub::managed::object::ObjectValue;
use crate::stub::managed::{self, Error};

/// `Godot.Control` — a UI node with a position, size, visibility and tooltip.
#[derive(Facet, Clone)]
#[facet(opaque)]
struct Control(ManagedObject);

/// `Godot.Node2D` — a 2D node with a global position.
#[derive(Facet, Clone)]
#[facet(opaque)]
struct Node2D(ManagedObject);

macro_rules! display_object {
    ($($t:ident),*) => {$(
        impl std::fmt::Display for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                managed::object::show(f, stringify!($t), self.0.rooted())
            }
        }
    )*};
}
display_object!(Control, Node2D);

/// The live CoreCLR runtime, for passing to the hao-godot engine bindings.
fn runtime() -> hao_runtime::Result<&'static hao_runtime::Runtime> {
    hao_godot::runtime()
}

/// Runs a binding call with the node's address (0 for a null node): the
/// bindings take their instance by address, and the node is held in place
/// until the call returns.
fn with_address<T>(
    node: &ManagedObject,
    call: impl FnOnce(usize) -> hao_runtime::Result<T>,
) -> hao_runtime::Result<T> {
    managed::object::with_address(node, |address| Ok(call(address)))
        .map_err(|error| hao_runtime::Error::Other(error.to_string()))?
}

fn control_global_position(node: &ManagedObject) -> hao_runtime::Result<Vector2> {
    let runtime = runtime()?;
    with_address(node, |node| {
        hao_godot::engine::control::get_global_position(runtime, node)
    })
}

fn control_tooltip_text(node: &ManagedObject) -> hao_runtime::Result<Option<String>> {
    let runtime = runtime()?;
    with_address(node, |node| {
        hao_godot::engine::control::get_tooltip_text(runtime, node)
    })
}

fn control_is_visible_in_tree(node: &ManagedObject) -> hao_runtime::Result<bool> {
    let runtime = runtime()?;
    with_address(node, |node| {
        hao_godot::engine::control::is_visible_in_tree(runtime, node)
    })
}

fn control_size(node: &ManagedObject) -> hao_runtime::Result<Vector2> {
    let runtime = runtime()?;
    with_address(node, |node| {
        hao_godot::engine::control::get_size(runtime, node)
    })
}

fn control_name(node: &ManagedObject) -> hao_runtime::Result<Option<String>> {
    let runtime = runtime()?;
    with_address(node, |node| {
        hao_godot::engine::node::get_name_string(runtime, node)
    })
}

fn control_is_valid(node: &ManagedObject) -> hao_runtime::Result<bool> {
    let runtime = runtime()?;
    with_address(node, |node| {
        hao_godot::engine::godot_object::is_instance_valid(runtime, node)
    })
}

fn node2d_global_position(node: &ManagedObject) -> hao_runtime::Result<Vector2> {
    let runtime = runtime()?;
    with_address(node, |node| {
        hao_godot::engine::node2d::get_global_position(runtime, node)
    })
}

/// Resolve every binding the act-map label feature calls, so each is cached
/// before first use.
///
/// A [`Binding`](hao_runtime::binding::Binding) resolves lazily on its first
/// call by scanning the loaded-assembly list for its declaring type. Doing that
/// *while the game is loading a screen's assemblies* — which is exactly when a
/// map-only binding would first be touched — can hit a non-catchable CLR
/// fast-fail and abort the process. Resolving them ahead of time, at a quiet
/// moment (startup, before any map is opened), moves that scan to when the
/// assembly list is stable; the later calls then hit the cache and never scan.
fn warm_map_bindings() -> hao_runtime::Result<()> {
    let rt = runtime()?;
    hao_godot::engine::node::GET_CHILD_COUNT.resolve(rt)?;
    hao_godot::engine::node::GET_CHILD.resolve(rt)?;
    hao_godot::engine::node::GET_NAME.resolve(rt)?;
    hao_godot::engine::string_name::TO_STRING.resolve(rt)?;
    hao_godot::engine::godot_object::IS_INSTANCE_VALID.resolve(rt)?;
    hao_godot::engine::control::GET_GLOBAL_POSITION.resolve(rt)?;
    hao_godot::engine::control::GET_TOOLTIP_TEXT.resolve(rt)?;
    hao_godot::engine::control::IS_VISIBLE_IN_TREE.resolve(rt)?;
    hao_godot::engine::control::GET_SIZE.resolve(rt)?;
    Ok(())
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::godot::bindings", |m| {
        register_control(m);
        register_node2d(m);

        m.named_function("warm", &[], || -> Result<(), Error> {
            warm_map_bindings().map_err(Error::from)
        });
    });
}

fn register_control(m: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<Control>("Control");
    ty.named_function("of", &["object"], |object: ManagedObject| -> Control {
        Control(object)
    });
    ty.method("object", |control: &Control| -> ManagedObject {
        control.0.clone()
    });
    ty.method("global_position", |control: &Control| -> Raise<Vector2> {
        control_global_position(&control.0).raise("Control.get_GlobalPosition")
    });
    ty.method("size", |control: &Control| -> Raise<Vector2> {
        control_size(&control.0).raise("Control.get_Size")
    });
    ty.method(
        "tooltip_text",
        |control: &Control| -> Raise<Option<String>> {
            control_tooltip_text(&control.0).raise("Control.get_TooltipText")
        },
    );
    ty.method("is_visible_in_tree", |control: &Control| -> Raise<bool> {
        control_is_visible_in_tree(&control.0).raise("Control.IsVisibleInTree")
    });
    ty.method("name", |control: &Control| -> Raise<Option<String>> {
        control_name(&control.0).raise("Node.get_Name")
    });
    ty.method("is_valid", |control: &Control| -> Raise<bool> {
        control_is_valid(&control.0).raise("GodotObject.IsInstanceValid")
    });
}

fn register_node2d(m: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<Node2D>("Node2D");
    ty.named_function("of", &["object"], |object: ManagedObject| -> Node2D {
        Node2D(object)
    });
    ty.method("object", |node: &Node2D| -> ManagedObject {
        node.0.clone()
    });
    ty.method("global_position", |node: &Node2D| -> Raise<Vector2> {
        node2d_global_position(&node.0).raise("Node2D.get_GlobalPosition")
    });
}
