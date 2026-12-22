//! Running a script's widget body, the `fn(ui) -> T` a container method such
//! as `window` or `horizontal` takes, inside an egui container.

use egui::Color32;
use xur_runtime::desc::T;
use xur_runtime::{Dyn, Value, XurFn};

use super::types::EguiUi;

/// A script function that fills a container: it gets the container's `Ui` and
/// returns any value, which the container method passes back.
pub(crate) type Body = XurFn<fn(EguiUi) -> Dyn<T>>;

/// Where a body's error shows besides the log.
#[derive(Clone, Copy)]
pub(crate) enum ErrorDisplay {
    /// Only in the log: inline containers (rows, grids) stay tidy.
    LogOnly,
    /// Also as a red label in the container, so the window shows what broke.
    Label,
}

/// Run `body` on `ui`. `None` when it raised an error, which is logged with
/// its script location (and shown per `display`).
pub(crate) fn run_body(body: &Body, ui: &mut egui::Ui, display: ErrorDisplay) -> Option<Dyn<T>> {
    match EguiUi::scope(ui, |handle| body.call(handle)) {
        Ok(value) => Some(value),
        Err(error) => {
            let message = body.describe_error(&error);
            tracing::error!("gui callback error: {message}");
            match display {
                ErrorDisplay::LogOnly => {}
                ErrorDisplay::Label => {
                    ui.colored_label(Color32::RED, format!("error: {message}"));
                }
            }
            None
        }
    }
}

/// `run_body` for a container that returns the body's value as is: `()` when
/// the body raised an error.
pub(crate) fn run_body_or_unit(body: &Body, ui: &mut egui::Ui) -> Dyn<T> {
    run_body(body, ui, ErrorDisplay::LogOnly).unwrap_or_else(|| Dyn::new(Value::Unit))
}

/// Show `window` with `body` inside: `Some` of what the body returned, or
/// `None` when the window is collapsed or closed, or the body raised an error
/// (shown as a red label in the window).
pub(crate) fn show_window(
    ctx: &egui::Context,
    window: egui::Window<'_>,
    body: &Body,
) -> xur_runtime::Opt<Dyn<T>> {
    let shown = window.show(ctx, |ui| run_body(body, ui, ErrorDisplay::Label));
    xur_runtime::Opt(shown.and_then(|response| response.inner.flatten()))
}
