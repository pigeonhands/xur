//! `std::stub::godot::bindings` — typed Godot binding *classes* for scripts.
//!
//! Where `std::stub::godot` reaches the game by raw reflection and scene-tree
//! traversal (nodes are [`ManagedObject`] pointers), these are the typed,
//! signature-checked bindings of [`hao_godot`] — `Control`, `Node2D` — surfaced
//! as script types with methods. Their value over the raw path is marshalling a
//! Godot `Vector2` by value (`coreclr::call` returns only a single integer, so a
//! struct-by-value return like `Control.GlobalPosition` is out of its reach) and
//! reading a control's own tooltip text, so a script can place an overlay label
//! on a UI node:
//!
//! ```text
//! let point = godot::child(map_screen, i)?;   // a ManagedObject from traversal
//! let ctrl  = bindings::Control::of(point);
//! if ctrl.is_visible_in_tree() {
//!     let where = bindings::to_overlay(ctrl.global_position());
//!     let label = ctrl.tooltip_text();         // the game's own text, or None
//! }
//! ```
//!
//! Each class is a `Copy` pointer wrapper over the managed object, bridged to and
//! from the raw-reflection [`ManagedObject`] with `of`/`object`. hao resolves and
//! checks every method, so this layer stays a thin, hand-written delegation (hao
//! cannot depend on xur, so the boundary is not macro-generated); the set grows
//! as mods need more.

use facet::Facet;
use hao_godot::Vector2;
use xur_runtime::{Raise, RaiseExt, Registry};

use crate::stub::coreclr::ManagedObject;

/// A point in overlay points (the egui coordinate space the overlay `Canvas`
/// draws in, top-left origin), from [`to_overlay`].
#[derive(Facet, Clone, Copy)]
#[repr(C)]
struct ScreenPos {
    /// Distance from the left edge, in overlay points.
    x: f64,
    /// Distance from the top edge, in overlay points.
    y: f64,
}

/// `Godot.Control` — a UI node with a position, size, visibility and tooltip.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
struct Control(usize);
unsafe impl Send for Control {}
unsafe impl Sync for Control {}

/// `Godot.Node2D` — a 2D node with a global position.
#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
struct Node2D(usize);
unsafe impl Send for Node2D {}
unsafe impl Sync for Node2D {}

macro_rules! display_ptr {
    ($($t:ident),*) => {$(
        impl std::fmt::Display for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, concat!(stringify!($t), "(0x{:x})"), self.0)
            }
        }
    )*};
}
display_ptr!(Control, Node2D);

/// The live CoreCLR runtime, for passing to the hao-godot engine bindings.
fn runtime() -> hao_runtime::Result<&'static hao_runtime::Runtime> {
    hao_godot::runtime()
}

fn control_global_position(ptr: usize) -> hao_runtime::Result<Vector2> {
    hao_godot::engine::control::get_global_position(runtime()?, ptr)
}

fn control_tooltip_text(ptr: usize) -> hao_runtime::Result<Option<String>> {
    hao_godot::engine::control::get_tooltip_text(runtime()?, ptr)
}

fn control_is_visible_in_tree(ptr: usize) -> hao_runtime::Result<bool> {
    hao_godot::engine::control::is_visible_in_tree(runtime()?, ptr)
}

fn node2d_global_position(ptr: usize) -> hao_runtime::Result<Vector2> {
    hao_godot::engine::node2d::get_global_position(runtime()?, ptr)
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::godot::bindings", |m| {
        m.reflect_type(ScreenPos::SHAPE.type_identifier, ScreenPos::SHAPE);

        register_control(m);
        register_node2d(m);

        m.named_function("to_overlay", &["global"], |global: Vector2| -> ScreenPos {
            to_overlay(global)
        });
    });
}

fn register_control(m: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<Control>("Control");
    ty.named_function("of", &["object"], |object: ManagedObject| -> Control {
        Control(object.0)
    });
    ty.method("object", |control: &Control| -> ManagedObject {
        ManagedObject(control.0)
    });
    ty.method("global_position", |control: &Control| -> Raise<Vector2> {
        control_global_position(control.0).raise("Control.get_GlobalPosition")
    });
    ty.method(
        "tooltip_text",
        |control: &Control| -> Raise<Option<String>> {
            control_tooltip_text(control.0).raise("Control.get_TooltipText")
        },
    );
    ty.method("is_visible_in_tree", |control: &Control| -> Raise<bool> {
        control_is_visible_in_tree(control.0).raise("Control.IsVisibleInTree")
    });
}

fn register_node2d(m: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<Node2D>("Node2D");
    ty.named_function("of", &["object"], |object: ManagedObject| -> Node2D {
        Node2D(object.0)
    });
    ty.method("object", |node: &Node2D| -> ManagedObject {
        ManagedObject(node.0)
    });
    ty.method("global_position", |node: &Node2D| -> Raise<Vector2> {
        node2d_global_position(node.0).raise("Node2D.get_GlobalPosition")
    });
}

/// Convert a Godot viewport position (`Control`/`Node2D` global position, in
/// viewport pixels with a top-left origin) to the overlay's coordinate space.
///
/// Godot's UI origin is already top-left, like egui's, so there is no Y flip
/// (unlike the Unity ESP path). The result is treated as overlay points 1:1 with
/// viewport pixels, which holds when the overlay renders at the viewport scale
/// (`pixels_per_point == 1`); under HiDPI scaling this is where a divide by the
/// overlay scale would go.
fn to_overlay(global: Vector2) -> ScreenPos {
    ScreenPos {
        x: global.x as f64,
        y: global.y as f64,
    }
}
