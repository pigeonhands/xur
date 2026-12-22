//! Configurable windows and fixed areas: `gui::Window::new(title)` with
//! chained options, drawn with `ctx.show(window, |ui| ..)`, and
//! `ctx.area(name, x, y, |ui| ..)` for undecorated widgets at a fixed spot.
//!
//! ```xur
//! let stats_open = cell::new(true);
//! let stats = gui::Window::new("stats")
//!     .anchor(gui::Anchor::TopRight, -10.0, 10.0)
//!     .resizable(false)
//!     .open(stats_open);
//! ctx.show(stats, |ui| { ui.label("..."); });
//! ctx.area("hud", 10.0, 10.0, |ui| { ui.label("HP 80/80"); });
//! ```

use facet::Facet;
use xur_runtime::desc::T;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Dyn, Opt, Value, XurStr};

use super::body::{Body, ErrorDisplay, run_body, show_window};
use super::types::EguiCtx;
use crate::cell::Cell;

/// A screen corner or edge a window is pinned to.
#[derive(Facet, Clone, Copy, PartialEq)]
#[repr(u8)]
pub enum Anchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl Anchor {
    fn align(self) -> egui::Align2 {
        match self {
            Anchor::TopLeft => egui::Align2::LEFT_TOP,
            Anchor::Top => egui::Align2::CENTER_TOP,
            Anchor::TopRight => egui::Align2::RIGHT_TOP,
            Anchor::Left => egui::Align2::LEFT_CENTER,
            Anchor::Center => egui::Align2::CENTER_CENTER,
            Anchor::Right => egui::Align2::RIGHT_CENTER,
            Anchor::BottomLeft => egui::Align2::LEFT_BOTTOM,
            Anchor::Bottom => egui::Align2::CENTER_BOTTOM,
            Anchor::BottomRight => egui::Align2::RIGHT_BOTTOM,
        }
    }
}

/// Where a window goes on screen.
#[derive(Clone, Copy)]
enum Placement {
    /// Starts here; the user can move it.
    Initial([f32; 2]),
    /// Stays here.
    Fixed([f32; 2]),
    /// Pinned to a corner or edge, offset by this much.
    Anchored(Anchor, [f32; 2]),
}

/// How big a window is.
#[derive(Clone, Copy)]
enum Sizing {
    /// Starts this size; the user can resize it (if resizable).
    Initial([f32; 2]),
    /// Always this size.
    Fixed([f32; 2]),
}

/// A window's description: its title and options, egui's defaults for any not
/// set. Each option method returns a new `Window`, so a stored one never
/// changes behind the script's back.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Window {
    title: String,
    placement: Option<Placement>,
    sizing: Option<Sizing>,
    resizable: Option<bool>,
    collapsible: Option<bool>,
    movable: Option<bool>,
    title_bar: Option<bool>,
    /// Shown only while this `Cell<bool>` is true; the close button sets it
    /// false.
    open: Option<Cell>,
}

impl std::fmt::Display for Window {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Window({})", self.title)
    }
}

impl Window {
    fn new(title: &str) -> Self {
        Self {
            title: title.to_owned(),
            placement: None,
            sizing: None,
            resizable: None,
            collapsible: None,
            movable: None,
            title_bar: None,
            open: None,
        }
    }

    /// A copy with `change` applied.
    fn with(&self, change: impl FnOnce(&mut Self)) -> Self {
        let mut window = self.clone();
        change(&mut window);
        window
    }

    /// The egui window this describes, without its open flag.
    fn egui_window(&self) -> egui::Window<'static> {
        let mut window = egui::Window::new(&self.title);
        match self.placement {
            None => {}
            Some(Placement::Initial(position)) => window = window.default_pos(position),
            Some(Placement::Fixed(position)) => window = window.fixed_pos(position),
            Some(Placement::Anchored(anchor, offset)) => {
                window = window.anchor(anchor.align(), offset);
            }
        }
        match self.sizing {
            None => {}
            Some(Sizing::Initial(size)) => window = window.default_size(size),
            Some(Sizing::Fixed(size)) => window = window.fixed_size(size),
        }
        if let Some(resizable) = self.resizable {
            window = window.resizable(resizable);
        }
        if let Some(collapsible) = self.collapsible {
            window = window.collapsible(collapsible);
        }
        if let Some(movable) = self.movable {
            window = window.movable(movable);
        }
        if let Some(title_bar) = self.title_bar {
            window = window.title_bar(title_bar);
        }
        window
    }

    /// Draw the window with `body` inside; see [`show_window`].
    fn show(&self, ctx: &egui::Context, body: &Body) -> Opt<Dyn<T>> {
        let Some(open) = &self.open else {
            return show_window(ctx, self.egui_window(), body);
        };
        let mut is_open = matches!(open.value(), Value::Bool(true));
        if !is_open {
            return Opt(None);
        }
        let shown = show_window(ctx, self.egui_window().open(&mut is_open), body);
        if !is_open {
            open.set_value(Value::Bool(false));
        }
        shown
    }
}

fn point(x: f64, y: f64) -> [f32; 2] {
    [x as f32, y as f32]
}

pub(crate) fn register_window(m: &mut ModuleBuilder<'_>) {
    m.ty::<Anchor>();
    let mut ty = m.ty_named::<Window>("Window");
    ty.named_function("new", &["title"], |title: XurStr| Window::new(&title));
    ty.named_method("position", &["x", "y"], |w: &Window, x: f64, y: f64| {
        w.with(|w| w.placement = Some(Placement::Initial(point(x, y))))
    });
    ty.named_method(
        "fixed_position",
        &["x", "y"],
        |w: &Window, x: f64, y: f64| w.with(|w| w.placement = Some(Placement::Fixed(point(x, y)))),
    );
    ty.named_method(
        "anchor",
        &["anchor", "offset_x", "offset_y"],
        |w: &Window, anchor: Anchor, offset_x: f64, offset_y: f64| {
            w.with(|w| w.placement = Some(Placement::Anchored(anchor, point(offset_x, offset_y))))
        },
    );
    ty.named_method(
        "size",
        &["width", "height"],
        |w: &Window, width: f64, height: f64| {
            w.with(|w| w.sizing = Some(Sizing::Initial(point(width, height))))
        },
    );
    ty.named_method(
        "fixed_size",
        &["width", "height"],
        |w: &Window, width: f64, height: f64| {
            w.with(|w| w.sizing = Some(Sizing::Fixed(point(width, height))))
        },
    );
    ty.named_method("resizable", &["enabled"], |w: &Window, enabled: bool| {
        w.with(|w| w.resizable = Some(enabled))
    });
    ty.named_method("collapsible", &["enabled"], |w: &Window, enabled: bool| {
        w.with(|w| w.collapsible = Some(enabled))
    });
    ty.named_method("movable", &["enabled"], |w: &Window, enabled: bool| {
        w.with(|w| w.movable = Some(enabled))
    });
    ty.named_method("title_bar", &["enabled"], |w: &Window, enabled: bool| {
        w.with(|w| w.title_bar = Some(enabled))
    });
    ty.named_method("open", &["is_open"], |w: &Window, is_open: Cell| {
        w.with(|w| w.open = Some(is_open))
    });

    let mut ctx = m.ty_existing::<EguiCtx>();
    // By value, as every method that runs a script body: see
    // `widgets::register_ctx_methods`.
    ctx.named_function(
        "show",
        &["self", "window", "body"],
        |ctx: EguiCtx, window: Window, body: Body| -> Opt<Dyn<T>> { window.show(ctx.ctx(), &body) },
    );
    ctx.named_function(
        "area",
        &["self", "name", "x", "y", "body"],
        |ctx: EguiCtx, name: XurStr, x: f64, y: f64, body: Body| -> Opt<Dyn<T>> {
            let shown = egui::Area::new(egui::Id::unique(("xur area", &*name)))
                .fixed_pos(point(x, y))
                .show(ctx.ctx(), |ui| {
                    // An area has no width of its own to wrap at: text keeps to
                    // one line and the area grows to fit it.
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    run_body(&body, ui, ErrorDisplay::Label)
                });
            Opt(shown.inner)
        },
    );
}
