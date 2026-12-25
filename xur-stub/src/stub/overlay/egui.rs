use std::sync::atomic::{AtomicBool, Ordering};

use facet::Facet;
use runga::egui;
use xur_runtime::{Raise, Registry, RunResult, RuntimeError, XurFn, XurStr};

use xur_std::gui::EguiCtx;

use super::keys::key_named;
use crate::stub::frame_bridge::{AlreadyRunning, FRAME_WAIT, FrameBridge};
use crate::stub::panel_settings;

#[derive(Facet)]
#[repr(C)]
// A script reads the variants and what they carry, through reflection.
#[allow(dead_code)]
enum EguiError {
    InvalidScale,
    NotInitialized,
    AlreadyInitialized,
}

/// The overlay's frames, from its render thread to the script's draw loop.
static BRIDGE: FrameBridge<egui::Context> = FrameBridge::new();

/// Whether `init` has hooked the overlay's frames up to [`BRIDGE`].
static INITIALISED: AtomicBool = AtomicBool::new(false);

/// Whether `init` has the overlay keep the input its windows want from the
/// game.
static INPUT_BLOCKING: AtomicBool = AtomicBool::new(true);

fn init_early() {
    if INITIALISED.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::info!("overlay::egui: init_early called");

    let mut options = runga::Options::default();
    if !INPUT_BLOCKING.load(Ordering::SeqCst) {
        options = options.without_input_blocking();
    }
    let overlay = match runga::init_with_options(options) {
        Ok(overlay) => overlay,
        Err(e) => {
            INITIALISED.store(false, Ordering::SeqCst);
            crate::log_error(format_args!(
                "overlay::egui: starting the overlay failed: {e}"
            ));
            return;
        }
    };
    let ui = overlay.set_ui(runga::EguiUi::new());
    ui.on_frame(move |ctx| {
        if BRIDGE.frame_count() == 0 {
            tracing::info!("overlay: first frame from render thread");
        }
        // The overlay's render thread is not known to be an engine's main
        // thread, so it runs no engine queue while it waits.
        BRIDGE.offer(ctx.clone(), FRAME_WAIT, || {});
    });

    tracing::info!("overlay::egui: init complete");
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::overlay::egui", |m| {
        m.reflect_type::<EguiError>(EguiError::SHAPE.type_identifier);

        m.function("init", || {
            init_early();
        });

        m.named_function(
            "set_scale",
            &["factor"],
            |factor: f64| -> Result<(), EguiError> {
                let scale = panel_settings::scale(factor).ok_or(EguiError::InvalidScale)?;
                let overlay = runga::overlay().ok_or(EguiError::NotInitialized)?;
                overlay.set_scale(scale);
                Ok(())
            },
        );

        m.named_function(
            "set_input_blocking",
            &["enabled"],
            |enabled: bool| -> Result<(), EguiError> {
                // The game's input is hooked, or not, as the overlay starts.
                if INITIALISED.load(Ordering::SeqCst) {
                    return Err(EguiError::AlreadyInitialized);
                }
                INPUT_BLOCKING.store(enabled, Ordering::SeqCst);
                Ok(())
            },
        );

        register_run(m);

        m.function("frame_count", || -> i64 { BRIDGE.frame_count() as i64 });

        let mut ty = m.ty_existing::<EguiCtx>();
        ty.named_method("key", &["name"], |ctx: &EguiCtx, name: XurStr| -> bool {
            // A name that is no key is a key that is not down.
            key_named(&name).is_some_and(|key| ctx.ctx().input(|input| input.key_down(key)))
        });
    });
}

fn register_run(m: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    m.named_function("run", &["draw"], |draw: XurFn<fn(EguiCtx)>| -> Raise<()> {
        Raise(run_frames(&draw))
    });
}

/// Hand each frame's egui context to the script until the overlay shuts down:
/// first the `overlay::draw` shapes (under the windows), then `draw`.
fn run_frames(draw: &XurFn<fn(EguiCtx)>) -> RunResult<()> {
    if !INITIALISED.load(Ordering::SeqCst) {
        return Err(RuntimeError::new(
            "egui not initialised (call egui::init() in ctor)",
        ));
    }
    tracing::info!("overlay::egui: run() called");
    BRIDGE
        .run(|ctx| {
            if let Err(message) = super::canvas::run_draw(ctx) {
                show_script_error(ctx, "overlay draw error", &message);
            }
            if let Err(error) = draw.call(EguiCtx::from_ctx(ctx)) {
                show_script_error(ctx, "draw error", &draw.describe_error(&error));
            }
        })
        .map_err(|AlreadyRunning| {
            RuntimeError::new("egui::run is already running: a frame has one draw function")
        })
}

/// Log a script error and show it in an egui window on the overlay.
fn show_script_error(ctx: &egui::Context, what: &str, message: &str) {
    crate::log_error(format_args!("{what}: {message}"));
    egui::Window::new("xur error").show(ctx, |ui| {
        ui.colored_label(egui::Color32::RED, format!("{what}: {message}"));
    });
}
