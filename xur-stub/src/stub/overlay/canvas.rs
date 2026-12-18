//! `std::stub::overlay`: shapes and text drawn straight onto the game's screen,
//! under every egui window, such as ESP boxes and labels.
//!
//! A script registers one draw function with `draw` (a later call replaces it;
//! `clear` removes it). The `egui::run` frame loop calls it each frame on the
//! script thread, just before the egui function, with a [`Canvas`] on that
//! frame's egui context: the render thread waits for the script meanwhile, so
//! the shapes land in the same frame.

use std::sync::Mutex;

use facet::Facet;
use runga::egui;
use xur_runtime::convert::into_value;
use xur_runtime::registry::{Context, ModuleBuilder, RawSig};
use xur_runtime::{Registry, RuntimeError, TypeDesc, Value, XurStr};

/// The script's draw function, from `draw`: run each frame by `egui::run`.
static DRAW: Mutex<Option<Value>> = Mutex::new(None);

/// What a draw function paints with: the frame's egui context, valid only
/// during the call. Shapes go on egui's background layer, under every window.
/// Positions and sizes are in points, which the overlay's scale applies to.
#[derive(Facet, Clone)]
#[facet(opaque)]
struct Canvas(usize);

// SAFETY: a Canvas only points at the frame's egui::Context while the render
// thread waits for the script (see the module docs); egui::Context is itself
// Send + Sync.
unsafe impl Send for Canvas {}
unsafe impl Sync for Canvas {}

impl Canvas {
    fn new(ctx: &egui::Context) -> Self {
        Self(ctx as *const egui::Context as usize)
    }

    fn painter(&self) -> egui::Painter {
        // SAFETY: see the Send impl; the context outlives the draw call.
        let ctx = unsafe { &*(self.0 as *const egui::Context) };
        ctx.layer_painter(egui::LayerId::background())
    }

    fn screen(&self) -> egui::Rect {
        // SAFETY: as in `painter`.
        unsafe { &*(self.0 as *const egui::Context) }.content_rect()
    }
}

impl std::fmt::Display for Canvas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Canvas")
    }
}

/// A colour, from `rgb` or `rgba`.
#[derive(Facet, Clone, Copy)]
struct Color {
    red: u8,
    green: u8,
    blue: u8,
    alpha: u8,
}

impl Color {
    fn egui(self) -> egui::Color32 {
        egui::Color32::from_rgba_unmultiplied(self.red, self.green, self.blue, self.alpha)
    }
}

impl std::fmt::Display for Color {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            red,
            green,
            blue,
            alpha,
        } = self;
        write!(f, "rgba({red}, {green}, {blue}, {alpha})")
    }
}

/// A colour channel from a script integer, clamped to 0..=255.
fn channel(value: i64) -> u8 {
    value.clamp(0, 255) as u8
}

fn stroke(color: Color, thickness: f64) -> egui::Stroke {
    egui::Stroke::new(thickness as f32, color.egui())
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(x as f32, y as f32),
        egui::vec2(width as f32, height as f32),
    )
}

pub(super) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::overlay", |m| {
        m.ty::<Color>();
        m.named_function(
            "rgb",
            &["red", "green", "blue"],
            |red: i64, green: i64, blue: i64| Color {
                red: channel(red),
                green: channel(green),
                blue: channel(blue),
                alpha: 255,
            },
        );
        m.named_function(
            "rgba",
            &["red", "green", "blue", "alpha"],
            |red: i64, green: i64, blue: i64, alpha: i64| Color {
                red: channel(red),
                green: channel(green),
                blue: channel(blue),
                alpha: channel(alpha),
            },
        );
        register_canvas(m);
        register_draw(m);
    });
}

fn register_canvas(m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<Canvas>("Canvas");
    ty.method("width", |canvas: &Canvas| -> f64 {
        canvas.screen().width() as f64
    });
    ty.method("height", |canvas: &Canvas| -> f64 {
        canvas.screen().height() as f64
    });
    ty.named_method(
        "rect",
        &["x", "y", "width", "height", "color", "thickness"],
        |canvas: &Canvas, x: f64, y: f64, width: f64, height: f64, color: Color, thickness: f64| {
            canvas.painter().rect_stroke(
                rect(x, y, width, height),
                0.0,
                stroke(color, thickness),
                egui::StrokeKind::Middle,
            );
        },
    );
    ty.named_method(
        "rect_filled",
        &["x", "y", "width", "height", "color"],
        |canvas: &Canvas, x: f64, y: f64, width: f64, height: f64, color: Color| {
            canvas
                .painter()
                .rect_filled(rect(x, y, width, height), 0.0, color.egui());
        },
    );
    ty.named_method(
        "line",
        &["x1", "y1", "x2", "y2", "color", "thickness"],
        |canvas: &Canvas, x1: f64, y1: f64, x2: f64, y2: f64, color: Color, thickness: f64| {
            canvas.painter().line_segment(
                [
                    egui::pos2(x1 as f32, y1 as f32),
                    egui::pos2(x2 as f32, y2 as f32),
                ],
                stroke(color, thickness),
            );
        },
    );
    ty.named_method(
        "circle",
        &["x", "y", "radius", "color", "thickness"],
        |canvas: &Canvas, x: f64, y: f64, radius: f64, color: Color, thickness: f64| {
            canvas.painter().circle_stroke(
                egui::pos2(x as f32, y as f32),
                radius as f32,
                stroke(color, thickness),
            );
        },
    );
    ty.named_method(
        "circle_filled",
        &["x", "y", "radius", "color"],
        |canvas: &Canvas, x: f64, y: f64, radius: f64, color: Color| {
            canvas.painter().circle_filled(
                egui::pos2(x as f32, y as f32),
                radius as f32,
                color.egui(),
            );
        },
    );
    ty.named_method(
        "text",
        &["x", "y", "text", "color", "size"],
        |canvas: &Canvas, x: f64, y: f64, text: XurStr, color: Color, size: f64| {
            canvas.painter().text(
                egui::pos2(x as f32, y as f32),
                egui::Align2::LEFT_TOP,
                &*text,
                egui::FontId::monospace(size as f32),
                color.egui(),
            );
        },
    );
}

fn register_draw(m: &mut ModuleBuilder<'_>) {
    let sig = RawSig::new().param(
        "draw",
        TypeDesc::func([TypeDesc::of::<Canvas>()], TypeDesc::UNIT),
    );
    m.raw_function_sig("draw", sig, |_cx, args| {
        let [draw] = args else {
            return Err(RuntimeError::new("`draw` takes a draw function"));
        };
        if !matches!(draw, Value::Closure(_) | Value::Fn(_)) {
            return Err(RuntimeError::new("`draw` must be a function or closure"));
        }
        *DRAW.lock().unwrap_or_else(|e| e.into_inner()) = Some(draw.clone());
        Ok(Value::Unit)
    });
    m.function("clear", || {
        *DRAW.lock().unwrap_or_else(|e| e.into_inner()) = None;
    });
}

/// Run the script's draw function, if it set one, on `ctx`'s frame. Called by
/// the `egui::run` loop on the script thread while the render thread waits.
pub(super) fn run_draw(cx: &mut dyn Context, ctx: &egui::Context) -> Result<(), RuntimeError> {
    let Some(draw) = DRAW.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return Ok(());
    };
    let canvas = into_value(cx, Canvas::new(ctx))?;
    cx.call(&draw, &[canvas]).map(|_| ())
}
