use eframe::egui;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, RunResult, RuntimeError, XurFn, XurStr};

use super::types::EguiUi;
use crate::error_text;

pub(crate) fn register_desktop(m: &mut ModuleBuilder<'_>) {
    register_run(m);
    register_desktop_ui_methods(m);
}

/// A script function drawing into a desktop window or panel.
type DrawBody = XurFn<fn(EguiUi)>;

fn register_run(m: &mut ModuleBuilder<'_>) {
    m.named_function(
        "run",
        &["title", "draw"],
        |title: XurStr, draw: DrawBody| -> Raise<()> {
            let viewport = egui::ViewportBuilder::default().with_inner_size([600.0, 400.0]);
            Raise(run_native(&title, draw, viewport))
        },
    );

    m.named_function(
        "dialog",
        &["title", "draw"],
        |title: XurStr, draw: DrawBody| -> Raise<()> {
            let viewport = egui::ViewportBuilder::default()
                .with_inner_size([600.0, 400.0])
                .with_window_type(egui::X11WindowType::Dialog);
            Raise(run_native(&title, draw, viewport))
        },
    );
}

/// Run `draw` against `ui`, showing an error it raises as a red label.
fn draw_or_show_error(draw: &DrawBody, ui: &mut egui::Ui) {
    if let Err(error) = EguiUi::scope(ui, |handle| draw.call(handle)) {
        let message = draw.describe_error(&error);
        tracing::error!("gui callback error: {message}");
        ui.colored_label(egui::Color32::RED, format!("error: {message}"));
    }
}

fn run_native(title: &str, draw: DrawBody, viewport: egui::ViewportBuilder) -> RunResult<()> {
    let options = eframe::NativeOptions {
        viewport,
        event_loop_builder: Some(Box::new(|builder| {
            #[cfg(target_os = "linux")]
            {
                use winit::platform::x11::EventLoopBuilderExtX11 as _;
                builder.with_any_thread(true);
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = builder;
            }
        })),
        ..Default::default()
    };

    struct XurApp {
        draw: DrawBody,
    }

    impl eframe::App for XurApp {
        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            ui.ctx().request_repaint();
            draw_or_show_error(&self.draw, ui);
        }
    }

    let app = XurApp { draw };
    eframe::run_native(title, options, Box::new(move |_cc| Ok(Box::new(app))))
        .map_err(|e| RuntimeError::new(error_text(e)))
}

fn register_desktop_ui_methods(m: &mut ModuleBuilder<'_>) {
    let mut ty = m.ty_existing::<EguiUi>();

    // These take the `Ui` by value (a copy of the handle), as every method
    // that runs a script body does: see `widgets::register_ui_methods`.
    ty.named_function(
        "window",
        &["self", "title", "body"],
        |parent: EguiUi, title: XurStr, body: DrawBody| -> Raise<()> {
            Raise(parent.with_ui(|ui| show_viewport(ui, &title, &body, None)))
        },
    );

    ty.named_function(
        "dialog",
        &["self", "title", "body"],
        |parent: EguiUi, title: XurStr, body: DrawBody| -> Raise<()> {
            Raise(
                parent.with_ui(|ui| {
                    show_viewport(ui, &title, &body, Some(egui::X11WindowType::Dialog))
                }),
            )
        },
    );

    ty.named_function(
        "panel_left",
        &["self", "id", "body"],
        |parent: EguiUi, id: XurStr, body: DrawBody| -> Raise<()> {
            Raise(parent.with_ui(|ui| {
                egui::Panel::left(id.to_string()).show(ui, |inner| {
                    draw_or_show_error(&body, inner);
                });
            }))
        },
    );
}

fn show_viewport(
    ui: &mut egui::Ui,
    title: &str,
    body: &DrawBody,
    window_type: Option<egui::X11WindowType>,
) {
    let ctx = ui.ctx().clone();
    let id = egui::ViewportId::from_hash_of(title);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(title)
        .with_inner_size([400.0, 300.0]);
    if let Some(window_type) = window_type {
        viewport = viewport.with_window_type(window_type);
    }
    ctx.show_viewport_immediate(id, viewport, |inner, _class| {
        draw_or_show_error(body, inner);
    });
}
