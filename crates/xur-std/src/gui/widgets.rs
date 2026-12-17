use std::collections::HashMap;
use std::sync::Mutex;

use std::sync::Arc;

use egui::{
    Color32, ColorImage, Frame, Grid, Image, ImageData, ScrollArea, Slider, TextureHandle,
    TextureId, TextureOptions, Vec2, Window,
};
use xur_runtime::convert::into_value;
use xur_runtime::registry::{Context, ModuleBuilder, RawSig};
use xur_runtime::{Registry, RuntimeError, Value, XurStr};

use super::types::{EguiCtx, EguiUi, Texture, with_ctx, with_ui};
use xur_runtime::TypeDesc;

static TEXTURES: Mutex<Option<HashMap<u64, TextureHandle>>> = Mutex::new(None);

/// A widget-callback error with its source location appended, so logs point at
/// the offending line (e.g. `expected i64, found float (at main.xur:42:9)`)
/// instead of just the bare message. Falls back to the message when the error
/// carries no span.
fn located(cx: &dyn Context, e: &RuntimeError) -> String {
    match e.span() {
        Some(span) => format!("{} (at {})", e.message(), cx.describe_span(span)),
        None => e.message().to_owned(),
    }
}

pub(crate) fn register_ctx_methods(_registry: &Registry, m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_named::<EguiCtx>("Ctx");

    ty.raw_method_sig(
        "window",
        RawSig::new()
            .param("title", TypeDesc::STR)
            .param(
                "body",
                TypeDesc::func([TypeDesc::of::<EguiUi>()], TypeDesc::T),
            )
            .returns(TypeDesc::option(TypeDesc::T)),
        |cx, args| {
            let [this, Value::Str(title), body] = args else {
                return Err(RuntimeError::new(
                    "`window` takes (title: str, body: fn(ui))",
                ));
            };
            if !matches!(body, Value::Closure(_) | Value::Fn(_)) {
                return Err(RuntimeError::new("body must be a function"));
            }
            let body = body.clone();
            let title = title.clone();
            let cx_ptr = cx as *mut dyn xur_runtime::registry::Context;
            with_ctx(this, |ctx| {
                let frame =
                    Frame::window(&ctx.style_of(ctx.theme())).fill(Color32::from_rgb(24, 24, 28));
                // Some(what the body returned), or None when it didn't run.
                let mut ret = None;
                Window::new(title.as_ref())
                    .frame(frame)
                    .default_width(400.0)
                    .show(ctx, |ui| {
                        let cx = unsafe { &mut *cx_ptr };
                        let ui_val =
                            into_value(cx, EguiUi::from_ui(ui)).expect("EguiUi registered");
                        match cx.call(&body, &[ui_val]) {
                            Ok(val) => ret = Some(val),
                            Err(e) => {
                                let msg = located(cx, &e);
                                tracing::error!("{msg}");
                                ui.colored_label(Color32::RED, format!("error: {msg}"));
                            }
                        }
                    });
                Ok(crate::option(cx, ret))
            })
        },
    );

    ty.raw_method_sig(
        "window_sized",
        RawSig::new()
            .param("title", TypeDesc::STR)
            .param("width", TypeDesc::of::<f64>())
            .param(
                "body",
                TypeDesc::func([TypeDesc::of::<EguiUi>()], TypeDesc::T),
            )
            .returns(TypeDesc::option(TypeDesc::T)),
        |cx, args| {
            let [this, Value::Str(title), Value::Float(width), body] = args else {
                return Err(RuntimeError::new(
                    "`window_sized` takes (title: str, width: float, body: fn(ui))",
                ));
            };
            if !matches!(body, Value::Closure(_) | Value::Fn(_)) {
                return Err(RuntimeError::new("body must be a function"));
            }
            let body = body.clone();
            let title = title.clone();
            let w = width.as_f32();
            let cx_ptr = cx as *mut dyn xur_runtime::registry::Context;
            with_ctx(this, |ctx| {
                let frame =
                    Frame::window(&ctx.style_of(ctx.theme())).fill(Color32::from_rgb(24, 24, 28));
                // Some(what the body returned), or None when it didn't run.
                let mut ret = None;
                Window::new(title.as_ref())
                    .frame(frame)
                    .default_width(w)
                    .max_width(w)
                    .show(ctx, |ui| {
                        let cx = unsafe { &mut *cx_ptr };
                        let ui_val =
                            into_value(cx, EguiUi::from_ui(ui)).expect("EguiUi registered");
                        match cx.call(&body, &[ui_val]) {
                            Ok(val) => ret = Some(val),
                            Err(e) => {
                                let msg = located(cx, &e);
                                tracing::error!("{msg}");
                                ui.colored_label(Color32::RED, format!("error: {msg}"));
                            }
                        }
                    });
                Ok(crate::option(cx, ret))
            })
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

    ty.raw_method_sig(
        "horizontal",
        RawSig::new()
            .param(
                "body",
                TypeDesc::func([TypeDesc::of::<EguiUi>()], TypeDesc::T),
            )
            .returns(TypeDesc::T),
        |cx, args| {
            let [this, body] = args else {
                return Err(RuntimeError::new("`horizontal` takes a function"));
            };
            if !matches!(body, Value::Closure(_) | Value::Fn(_)) {
                return Err(RuntimeError::new("body must be a function"));
            }
            let body = body.clone();
            let cx_ptr = cx as *mut dyn xur_runtime::registry::Context;
            with_ui(this, |ui| {
                let mut ret = Value::Unit;
                ui.horizontal(|inner_ui| {
                    let cx = unsafe { &mut *cx_ptr };
                    let inner =
                        into_value(cx, EguiUi::from_ui(inner_ui)).expect("EguiUi registered");
                    match cx.call(&body, &[inner]) {
                        Ok(val) => ret = val,
                        Err(e) => {
                            tracing::error!("gui callback error: {}", located(cx, &e));
                        }
                    }
                });
                Ok(ret)
            })
        },
    );

    ty.raw_method_sig(
        "vertical",
        RawSig::new()
            .param(
                "body",
                TypeDesc::func([TypeDesc::of::<EguiUi>()], TypeDesc::T),
            )
            .returns(TypeDesc::T),
        |cx, args| {
            let [this, body] = args else {
                return Err(RuntimeError::new("`vertical` takes a function"));
            };
            if !matches!(body, Value::Closure(_) | Value::Fn(_)) {
                return Err(RuntimeError::new("body must be a function"));
            }
            let body = body.clone();
            let cx_ptr = cx as *mut dyn xur_runtime::registry::Context;
            with_ui(this, |ui| {
                let mut ret = Value::Unit;
                ui.vertical(|inner_ui| {
                    let cx = unsafe { &mut *cx_ptr };
                    let inner =
                        into_value(cx, EguiUi::from_ui(inner_ui)).expect("EguiUi registered");
                    match cx.call(&body, &[inner]) {
                        Ok(val) => ret = val,
                        Err(e) => {
                            tracing::error!("gui callback error: {}", located(cx, &e));
                        }
                    }
                });
                Ok(ret)
            })
        },
    );

    ty.raw_method_sig(
        "collapsing",
        RawSig::new()
            .param("heading", TypeDesc::STR)
            .param(
                "body",
                TypeDesc::func([TypeDesc::of::<EguiUi>()], TypeDesc::T),
            )
            .returns(TypeDesc::option(TypeDesc::T)),
        |cx, args| {
            let [this, Value::Str(heading), body] = args else {
                return Err(RuntimeError::new(
                    "`collapsing` takes (heading: str, body: fn)",
                ));
            };
            if !matches!(body, Value::Closure(_) | Value::Fn(_)) {
                return Err(RuntimeError::new("body must be a function"));
            }
            let body = body.clone();
            let heading = heading.clone();
            let cx_ptr = cx as *mut dyn xur_runtime::registry::Context;
            with_ui(this, |ui| {
                // Some(what the body returned), or None when it didn't run.
                let mut ret = None;
                ui.collapsing(heading.as_ref(), |inner_ui| {
                    let cx = unsafe { &mut *cx_ptr };
                    let inner =
                        into_value(cx, EguiUi::from_ui(inner_ui)).expect("EguiUi registered");
                    match cx.call(&body, &[inner]) {
                        Ok(val) => ret = Some(val),
                        Err(e) => {
                            tracing::error!("gui callback error: {}", located(cx, &e));
                        }
                    }
                });
                Ok(crate::option(cx, ret))
            })
        },
    );

    ty.raw_method_sig(
        "hover_text",
        RawSig::new()
            .param("tip", TypeDesc::STR)
            .param(
                "body",
                TypeDesc::func([TypeDesc::of::<EguiUi>()], TypeDesc::T),
            )
            .returns(TypeDesc::T),
        |cx, args| {
            let [this, Value::Str(tip), body] = args else {
                return Err(RuntimeError::new("`hover_text` takes (tip: str, body: fn)"));
            };
            if !matches!(body, Value::Closure(_) | Value::Fn(_)) {
                return Err(RuntimeError::new("body must be a function"));
            }
            let body = body.clone();
            let tip = tip.clone();
            let cx_ptr = cx as *mut dyn xur_runtime::registry::Context;
            with_ui(this, |ui| {
                let mut ret = Value::Unit;
                // scope() groups the body's widgets so the tooltip covers the whole
                // cell. In egui 0.37 the scope's response only *remembers* the rect
                // (it doesn't sense hover), so re-register an interactive hover region
                // over that rect — otherwise on_hover_text never fires.
                let scoped = ui.scope(|inner_ui| {
                    let cx = unsafe { &mut *cx_ptr };
                    let inner =
                        into_value(cx, EguiUi::from_ui(inner_ui)).expect("EguiUi registered");
                    match cx.call(&body, &[inner]) {
                        Ok(val) => ret = val,
                        Err(e) => {
                            tracing::error!("gui callback error: {}", located(cx, &e));
                        }
                    }
                });
                if !tip.is_empty() {
                    let id = scoped.response.id.with("hover_text");
                    ui.interact(scoped.response.rect, id, egui::Sense::hover())
                        .on_hover_text(tip.as_ref());
                }
                Ok(ret)
            })
        },
    );

    ty.raw_method_sig(
        "scroll",
        RawSig::new()
            .optional("id", TypeDesc::STR)
            .optional("max_height", TypeDesc::of::<f64>())
            .param("body", TypeDesc::func([TypeDesc::of::<EguiUi>()], TypeDesc::T))
            .returns(TypeDesc::T),
        |cx, args| {
            let cx_ptr = cx as *mut dyn xur_runtime::registry::Context;
            let (this_val, id_salt, max_height, body_fn) = match args {
                [this_val, Value::Str(id), Value::Float(h), b] if matches!(b, Value::Closure(_) | Value::Fn(_)) => {
                    (this_val, Some(id.clone()), Some(h.as_f32()), b.clone())
                }
                [this_val, Value::Str(id), b] if matches!(b, Value::Closure(_) | Value::Fn(_)) => {
                    (this_val, Some(id.clone()), None, b.clone())
                }
                [this_val, Value::Float(h), b] if matches!(b, Value::Closure(_) | Value::Fn(_)) => {
                    (this_val, None, Some(h.as_f32()), b.clone())
                }
                [this_val, b] if matches!(b, Value::Closure(_) | Value::Fn(_)) => {
                    (this_val, None, None, b.clone())
                }
                _ => {
                    return Err(RuntimeError::new(
                        "`scroll` takes fn(ui), (max_height, fn(ui)), (id, fn(ui)), or (id, max_height, fn(ui))"
                    ));
                }
            };
            with_ui(this_val, |ui| {
                let mut scroll = ScrollArea::vertical().auto_shrink([false, true]);
                if let Some(id) = &id_salt {
                    scroll = scroll.id_salt(&**id);
                }
                if let Some(h) = max_height {
                    scroll = scroll.max_height(h);
                }
                let mut ret = Value::Unit;
                scroll.show(ui, |inner_ui| {
                    let cx = unsafe { &mut *cx_ptr };
                    let inner = into_value(cx, EguiUi::from_ui(inner_ui)).expect("EguiUi registered");
                    match cx.call(&body_fn, &[inner]) {
                        Ok(val) => ret = val,
                        Err(e) => { tracing::error!("gui callback error: {}", located(cx, &e)); }
                    }
                });
                Ok(ret)
            })
        },
    );

    ty.raw_method_sig(
        "grid",
        RawSig::new()
            .param("id", TypeDesc::STR)
            .param("columns", TypeDesc::of::<i64>())
            .param(
                "body",
                TypeDesc::func([TypeDesc::of::<EguiUi>()], TypeDesc::T),
            )
            .returns(TypeDesc::T),
        |cx, args| {
            let [this, Value::Str(id), Value::Int(cols), body] = args else {
                return Err(RuntimeError::new(
                    "`grid` takes (id: str, columns: int, body: fn(ui))",
                ));
            };
            if !matches!(body, Value::Closure(_) | Value::Fn(_)) {
                return Err(RuntimeError::new("body must be a function"));
            }
            let id = id.clone();
            let cols = cols.to_usize().unwrap_or(1);
            let body = body.clone();
            let cx_ptr = cx as *mut dyn xur_runtime::registry::Context;
            with_ui(this, |ui| {
                let mut ret = Value::Unit;
                Grid::new(id.as_ref())
                    .num_columns(cols)
                    .striped(true)
                    .show(ui, |grid_ui| {
                        let cx = unsafe { &mut *cx_ptr };
                        let inner =
                            into_value(cx, EguiUi::from_ui(grid_ui)).expect("EguiUi registered");
                        match cx.call(&body, &[inner]) {
                            Ok(val) => ret = val,
                            Err(e) => {
                                tracing::error!("gui callback error: {}", located(cx, &e));
                            }
                        }
                    });
                Ok(ret)
            })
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
