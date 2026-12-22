use std::collections::HashMap;
use std::sync::Mutex;

use std::sync::Arc;

use egui::{
    Color32, ColorImage, Grid, Image, ImageData, ScrollArea, Slider, TextureHandle, TextureId,
    TextureOptions, Vec2, Window,
};
use xur_runtime::desc::T;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Dyn, Opt, Registry, XurStr};

use super::body::{Body, ErrorDisplay, run_body, run_body_or_unit, show_window};
use super::types::{EguiCtx, EguiUi, Texture};

static TEXTURES: Mutex<Option<HashMap<u64, TextureHandle>>> = Mutex::new(None);

pub(crate) fn register_ctx_methods(_registry: &Registry, m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<EguiCtx>("Ctx");

    ty.named_method(
        "window",
        &["title", "body"],
        |ctx: &EguiCtx, title: XurStr, body: Body| -> Opt<Dyn<T>> {
            let window = Window::new(&*title).default_width(400.0);
            show_window(ctx.ctx(), window, &body)
        },
    );

    ty.named_method(
        "window_sized",
        &["title", "width", "body"],
        |ctx: &EguiCtx, title: XurStr, width: f64, body: Body| -> Opt<Dyn<T>> {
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
            let w = width as usize;
            let h = height as usize;
            if rgba.len() != w * h * 4 {
                return Err(format!(
                    "expected {} bytes ({}x{}x4), got {}",
                    w * h * 4,
                    w,
                    h,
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
            let mut map = TEXTURES.lock().unwrap();
            map.get_or_insert_with(HashMap::new).insert(id, handle);
            Ok(Texture::Managed(id as i64))
        },
    );

    ty.named_method(
        "free_texture",
        &["tex"],
        |_wrapper: &EguiCtx, tex: Texture| {
            if let Texture::Managed(id) = tex {
                let mut map = TEXTURES.lock().unwrap();
                if let Some(m) = map.as_mut() {
                    m.remove(&(id as u64));
                }
            }
        },
    );
}

pub(crate) fn register_ui_methods(_registry: &Registry, m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<EguiUi>("Ui");

    ty.named_method("label", &["text"], |wrapper: &EguiUi, text: XurStr| {
        wrapper.ui().label(&*text);
    });

    ty.named_method("heading", &["text"], |wrapper: &EguiUi, text: XurStr| {
        wrapper.ui().heading(&*text);
    });

    ty.named_method("small", &["text"], |wrapper: &EguiUi, text: XurStr| {
        wrapper.ui().small(&*text);
    });

    ty.named_method(
        "button",
        &["text"],
        |wrapper: &EguiUi, text: XurStr| -> bool { wrapper.ui().button(&*text).clicked() },
    );

    ty.method("separator", |wrapper: &EguiUi| {
        wrapper.ui().separator();
    });

    ty.named_method(
        "checkbox",
        &["checked", "label"],
        |wrapper: &EguiUi, checked: bool, label: XurStr| -> bool {
            let mut val = checked;
            wrapper.ui().checkbox(&mut val, &*label);
            val
        },
    );

    ty.named_method(
        "slider_float",
        &["label", "value", "min", "max"],
        |wrapper: &EguiUi, label: XurStr, value: f64, min: f64, max: f64| -> f64 {
            let mut val = value as f32;
            wrapper
                .ui()
                .add(Slider::new(&mut val, min as f32..=max as f32).text(&*label));
            val as f64
        },
    );

    ty.named_method(
        "slider_int",
        &["label", "value", "min", "max"],
        |wrapper: &EguiUi, label: XurStr, value: i64, min: i64, max: i64| -> i64 {
            let mut val = value;
            wrapper
                .ui()
                .add(Slider::new(&mut val, min..=max).text(&*label));
            val
        },
    );

    ty.named_method(
        "text_edit",
        &["text"],
        |wrapper: &EguiUi, text: String| -> String {
            let mut buf = text;
            wrapper.ui().text_edit_singleline(&mut buf);
            buf
        },
    );

    ty.named_method(
        "text_edit_multiline",
        &["text"],
        |wrapper: &EguiUi, text: String| -> String {
            let mut buf = text;
            wrapper.ui().text_edit_multiline(&mut buf);
            buf
        },
    );

    ty.named_method(
        "horizontal",
        &["body"],
        |row: &EguiUi, body: Body| -> Dyn<T> {
            row.ui()
                .horizontal(|inner| run_body_or_unit(&body, inner))
                .inner
        },
    );

    ty.named_method(
        "vertical",
        &["body"],
        |column: &EguiUi, body: Body| -> Dyn<T> {
            column
                .ui()
                .vertical(|inner| run_body_or_unit(&body, inner))
                .inner
        },
    );

    ty.named_method(
        "group",
        &["body"],
        |parent: &EguiUi, body: Body| -> Dyn<T> {
            // A framed box around the body's widgets, to set related controls
            // apart from their neighbours. It takes the full width on offer, so
            // boxes stacked in a column line up whatever they hold.
            parent
                .ui()
                .group(|inner| {
                    inner.set_width(inner.available_width());
                    run_body_or_unit(&body, inner)
                })
                .inner
        },
    );

    ty.named_method(
        "collapsing",
        &["heading", "body"],
        |parent: &EguiUi, heading: XurStr, body: Body| -> Opt<Dyn<T>> {
            // Some(what the body returned), or None when it's collapsed or failed.
            let shown = parent.ui().collapsing(&*heading, |inner| {
                run_body(&body, inner, ErrorDisplay::LogOnly)
            });
            Opt(shown.body_returned.flatten())
        },
    );

    ty.named_method(
        "hover_text",
        &["tip", "body"],
        |parent: &EguiUi, tip: XurStr, body: Body| -> Dyn<T> {
            let ui = parent.ui();
            // scope() groups the body's widgets so the tooltip covers the whole
            // cell. In egui 0.37 the scope's response only *remembers* the rect
            // (it doesn't sense hover), so re-register an interactive hover region
            // over that rect — otherwise on_hover_text never fires.
            let scoped = ui.scope(|inner| run_body_or_unit(&body, inner));
            if !tip.is_empty() {
                let id = scoped.response.id.with("hover_text");
                ui.interact(scoped.response.rect, id, egui::Sense::hover())
                    .on_hover_text(&*tip);
            }
            scoped.inner
        },
    );

    ty.named_method(
        "scroll",
        &["max_height", "body"],
        |parent: &EguiUi, max_height: f64, body: Body| -> Dyn<T> {
            show_scroll(parent.ui(), None, max_height, &body)
        },
    );

    ty.named_method(
        "scroll_with_id",
        &["id", "max_height", "body"],
        |parent: &EguiUi, id: XurStr, max_height: f64, body: Body| -> Dyn<T> {
            show_scroll(parent.ui(), Some(&id), max_height, &body)
        },
    );

    ty.named_method(
        "grid",
        &["id", "columns", "body"],
        |parent: &EguiUi, id: XurStr, columns: i64, body: Body| -> Dyn<T> {
            Grid::new(&*id)
                .num_columns(usize::try_from(columns).unwrap_or(1))
                .striped(true)
                .show(parent.ui(), |inner| run_body_or_unit(&body, inner))
                .inner
        },
    );

    ty.method("end_row", |wrapper: &EguiUi| {
        wrapper.ui().end_row();
    });

    ty.named_method(
        "selectable",
        &["selected", "text"],
        |wrapper: &EguiUi, selected: bool, text: XurStr| -> bool {
            wrapper.ui().selectable_label(selected, &*text).clicked()
        },
    );

    ty.named_method(
        "colored_label",
        &["r", "g", "b", "text"],
        |wrapper: &EguiUi, r: i64, g: i64, b: i64, text: XurStr| {
            wrapper
                .ui()
                .colored_label(Color32::from_rgb(r as u8, g as u8, b as u8), &*text);
        },
    );

    ty.named_method("add_space", &["amount"], |wrapper: &EguiUi, amount: f64| {
        wrapper.ui().add_space(amount as f32);
    });

    ty.named_method(
        "image",
        &["tex", "width", "height"],
        |wrapper: &EguiUi, tex: Texture, width: f64, height: f64| {
            let ui = wrapper.ui();
            let sized = egui::load::SizedTexture::new(
                tex.texture_id(),
                Vec2::new(width as f32, height as f32),
            );
            ui.add(Image::new(sized));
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
