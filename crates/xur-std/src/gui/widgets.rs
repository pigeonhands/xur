use std::collections::HashMap;
use std::sync::Mutex;

use std::sync::Arc;

use egui::{
    Color32, ColorImage, Grid, Image, ImageData, ScrollArea, Slider, TextureHandle, TextureId,
    TextureOptions, Vec2, Window,
};
use xur_runtime::desc::T;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Dyn, Opt, Raise, Registry, XurStr, lock};

use super::body::{Body, ErrorDisplay, run_body, run_body_or_unit, show_window};
use super::types::{EguiCtx, EguiUi, Texture};

static TEXTURES: Mutex<Option<HashMap<u64, TextureHandle>>> = Mutex::new(None);

pub(crate) fn register_ctx_methods(_registry: &Registry, m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<EguiCtx>("Ctx");

    // A method that runs a script body takes its receiver by value (a copy
    // of the handle): the body may use that same `Ctx` value, which a
    // borrowed receiver would keep locked for the whole call.
    ty.named_function(
        "window",
        &["self", "title", "body"],
        |ctx: EguiCtx, title: XurStr, body: Body| -> Opt<Dyn<T>> {
            let window = Window::new(&*title).default_width(400.0);
            show_window(ctx.ctx(), window, &body)
        },
    );

    ty.named_function(
        "window_sized",
        &["self", "title", "width", "body"],
        |ctx: EguiCtx, title: XurStr, width: f64, body: Body| -> Opt<Dyn<T>> {
            let width = width as f32;
            let window = Window::new(&*title).default_width(width).max_width(width);
            show_window(ctx.ctx(), window, &body)
        },
    );

    ty.named_method(
        "load_texture_rgba",
        &["name", "width", "height", "rgba"],
        |wrapper: &EguiCtx,
         name: String,
         width: i64,
         height: i64,
         rgba: Vec<u8>|
         -> Result<Texture, String> {
            let size = usize::try_from(width)
                .ok()
                .zip(usize::try_from(height).ok());
            let expected = size.and_then(|(w, h)| w.checked_mul(h)?.checked_mul(4));
            let (Some((w, h)), Some(expected)) = (size, expected) else {
                return Err(format!("{width}x{height} is not a texture size"));
            };
            if rgba.len() != expected {
                return Err(format!(
                    "expected {expected} bytes ({w}x{h}x4), got {}",
                    rgba.len()
                ));
            }
            let image = ColorImage::from_rgba_unmultiplied([w, h], &rgba);
            let ctx = wrapper.ctx();
            let tex_mngr = ctx.tex_manager();
            let tex_id = tex_mngr.write().alloc(
                name,
                ImageData::Color(Arc::new(image)),
                TextureOptions::LINEAR,
            );
            let TextureId::Managed(id) = tex_id else {
                return Err("unexpected texture id type".into());
            };
            let handle = TextureHandle::new(tex_mngr, tex_id);
            let mut map = lock(&TEXTURES);
            map.get_or_insert_with(HashMap::new).insert(id, handle);
            Ok(Texture::Managed(id as i64))
        },
    );

    ty.named_method(
        "free_texture",
        &["tex"],
        |_wrapper: &EguiCtx, tex: Texture| {
            if let Texture::Managed(id) = tex {
                let mut map = lock(&TEXTURES);
                if let Some(m) = map.as_mut() {
                    m.remove(&(id as u64));
                }
            }
        },
    );
}

pub(crate) fn register_ui_methods(_registry: &Registry, m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<EguiUi>("Ui");

    ty.named_method(
        "label",
        &["text"],
        |handle: &EguiUi, text: XurStr| -> Raise<()> {
            Raise(handle.with_ui(|ui| {
                ui.label(&*text);
            }))
        },
    );

    ty.named_method(
        "heading",
        &["text"],
        |handle: &EguiUi, text: XurStr| -> Raise<()> {
            Raise(handle.with_ui(|ui| {
                ui.heading(&*text);
            }))
        },
    );

    ty.named_method(
        "small",
        &["text"],
        |handle: &EguiUi, text: XurStr| -> Raise<()> {
            Raise(handle.with_ui(|ui| {
                ui.small(&*text);
            }))
        },
    );

    ty.named_method(
        "button",
        &["text"],
        |handle: &EguiUi, text: XurStr| -> Raise<bool> {
            Raise(handle.with_ui(|ui| ui.button(&*text).clicked()))
        },
    );

    ty.method("separator", |handle: &EguiUi| -> Raise<()> {
        Raise(handle.with_ui(|ui| {
            ui.separator();
        }))
    });

    ty.named_method(
        "checkbox",
        &["checked", "label"],
        |handle: &EguiUi, checked: bool, label: XurStr| -> Raise<bool> {
            Raise(handle.with_ui(|ui| {
                let mut value = checked;
                ui.checkbox(&mut value, &*label);
                value
            }))
        },
    );

    ty.named_method(
        "slider_float",
        &["label", "value", "min", "max"],
        |handle: &EguiUi, label: XurStr, value: f64, min: f64, max: f64| -> Raise<f64> {
            Raise(handle.with_ui(|ui| {
                let mut value = value as f32;
                ui.add(Slider::new(&mut value, min as f32..=max as f32).text(&*label));
                value as f64
            }))
        },
    );

    ty.named_method(
        "slider_int",
        &["label", "value", "min", "max"],
        |handle: &EguiUi, label: XurStr, value: i64, min: i64, max: i64| -> Raise<i64> {
            Raise(handle.with_ui(|ui| {
                let mut value = value;
                ui.add(Slider::new(&mut value, min..=max).text(&*label));
                value
            }))
        },
    );

    ty.named_method(
        "text_edit",
        &["text"],
        |handle: &EguiUi, text: String| -> Raise<String> {
            Raise(handle.with_ui(|ui| {
                let mut buffer = text;
                ui.text_edit_singleline(&mut buffer);
                buffer
            }))
        },
    );

    ty.named_method(
        "text_edit_multiline",
        &["text"],
        |handle: &EguiUi, text: String| -> Raise<String> {
            Raise(handle.with_ui(|ui| {
                let mut buffer = text;
                ui.text_edit_multiline(&mut buffer);
                buffer
            }))
        },
    );

    // The container methods below run a script body, so they take the `Ui`
    // by value (a copy of the handle): the body may name this same `Ui`
    // value, which a borrowed receiver would keep locked for the whole call.
    // Drawing through it there is then reported by `EguiUi::with_ui`.
    ty.named_function(
        "horizontal",
        &["self", "body"],
        |row: EguiUi, body: Body| -> Raise<Dyn<T>> {
            Raise(row.with_ui(|ui| ui.horizontal(|inner| run_body_or_unit(&body, inner)).inner))
        },
    );

    ty.named_function(
        "vertical",
        &["self", "body"],
        |column: EguiUi, body: Body| -> Raise<Dyn<T>> {
            Raise(column.with_ui(|ui| ui.vertical(|inner| run_body_or_unit(&body, inner)).inner))
        },
    );

    ty.named_function(
        "group",
        &["self", "body"],
        |parent: EguiUi, body: Body| -> Raise<Dyn<T>> {
            // A framed box around the body's widgets, to set related controls
            // apart from their neighbours. It takes the full width on offer, so
            // boxes stacked in a column line up whatever they hold.
            Raise(parent.with_ui(|ui| {
                ui.group(|inner| {
                    inner.set_width(inner.available_width());
                    run_body_or_unit(&body, inner)
                })
                .inner
            }))
        },
    );

    ty.named_function(
        "collapsing",
        &["self", "heading", "body"],
        |parent: EguiUi, heading: XurStr, body: Body| -> Raise<Opt<Dyn<T>>> {
            // Some(what the body returned), or None when it's collapsed or failed.
            Raise(parent.with_ui(|ui| {
                let shown = ui.collapsing(&*heading, |inner| {
                    run_body(&body, inner, ErrorDisplay::LogOnly)
                });
                Opt(shown.body_returned.flatten())
            }))
        },
    );

    ty.named_function(
        "hover_text",
        &["self", "tip", "body"],
        |parent: EguiUi, tip: XurStr, body: Body| -> Raise<Dyn<T>> {
            Raise(parent.with_ui(|ui| {
                // scope() groups the body's widgets so the tooltip covers the
                // whole cell. The scope's response only *remembers* the rect
                // (it doesn't sense hover), so re-register an interactive hover
                // region over that rect: otherwise on_hover_text never fires.
                let scoped = ui.scope(|inner| run_body_or_unit(&body, inner));
                if !tip.is_empty() {
                    let id = scoped.response.id.with("hover_text");
                    ui.interact(scoped.response.rect, id, egui::Sense::hover())
                        .on_hover_text(&*tip);
                }
                scoped.inner
            }))
        },
    );

    ty.named_function(
        "scroll",
        &["self", "max_height", "body"],
        |parent: EguiUi, max_height: f64, body: Body| -> Raise<Dyn<T>> {
            Raise(parent.with_ui(|ui| show_scroll(ui, None, max_height, &body)))
        },
    );

    ty.named_function(
        "scroll_with_id",
        &["self", "id", "max_height", "body"],
        |parent: EguiUi, id: XurStr, max_height: f64, body: Body| -> Raise<Dyn<T>> {
            Raise(parent.with_ui(|ui| show_scroll(ui, Some(&id), max_height, &body)))
        },
    );

    ty.named_function(
        "grid",
        &["self", "id", "columns", "body"],
        |parent: EguiUi, id: XurStr, columns: i64, body: Body| -> Raise<Dyn<T>> {
            Raise(parent.with_ui(|ui| {
                Grid::new(&*id)
                    .num_columns(usize::try_from(columns).unwrap_or(1))
                    .striped(true)
                    .show(ui, |inner| run_body_or_unit(&body, inner))
                    .inner
            }))
        },
    );

    ty.method("end_row", |handle: &EguiUi| -> Raise<()> {
        Raise(handle.with_ui(|ui| ui.end_row()))
    });

    ty.named_method(
        "selectable",
        &["selected", "text"],
        |handle: &EguiUi, selected: bool, text: XurStr| -> Raise<bool> {
            Raise(handle.with_ui(|ui| ui.selectable_label(selected, &*text).clicked()))
        },
    );

    ty.named_method(
        "colored_label",
        &["r", "g", "b", "text"],
        |handle: &EguiUi, r: i64, g: i64, b: i64, text: XurStr| -> Raise<()> {
            let component = |name: &str, value: i64| {
                u8::try_from(value).map_err(|_| {
                    xur_runtime::RuntimeError::new(format!(
                        "colored_label: {name} is {value}, and a colour component is 0 to 255"
                    ))
                })
            };
            Raise((|| {
                let colour = Color32::from_rgb(
                    component("red", r)?,
                    component("green", g)?,
                    component("blue", b)?,
                );
                handle.with_ui(|ui| {
                    ui.colored_label(colour, &*text);
                })
            })())
        },
    );

    ty.named_method(
        "add_space",
        &["amount"],
        |handle: &EguiUi, amount: f64| -> Raise<()> {
            Raise(handle.with_ui(|ui| ui.add_space(amount as f32)))
        },
    );

    ty.named_method(
        "image",
        &["tex", "width", "height"],
        |handle: &EguiUi, tex: Texture, width: f64, height: f64| -> Raise<()> {
            Raise(handle.with_ui(|ui| {
                let sized = egui::load::SizedTexture::new(
                    tex.texture_id(),
                    Vec2::new(width as f32, height as f32),
                );
                ui.add(Image::new(sized));
            }))
        },
    );
}

/// A vertical scroll area up to `max_height` tall with `body` inside. `id`
/// tells apart scroll areas that would otherwise share one (same parent).
fn show_scroll(ui: &mut egui::Ui, id: Option<&str>, max_height: f64, body: &Body) -> Dyn<T> {
    let mut scroll = ScrollArea::vertical()
        .auto_shrink([false, true])
        .max_height(max_height as f32);
    if let Some(id) = id {
        scroll = scroll.id_salt(id);
    }
    scroll.show(ui, |inner| run_body_or_unit(body, inner)).inner
}
