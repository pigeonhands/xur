use std::sync::atomic::{AtomicBool, Ordering};

use facet::Facet;
use runga::egui;
use xur_runtime::{Raise, Registry, RunResult, RuntimeError, XurFn, XurStr};

use xur_std::gui::EguiCtx;

use crate::stub::frame_bridge::{AlreadyRunning, FRAME_WAIT, FrameBridge};

#[derive(Facet)]
#[repr(C)]
// A script reads the variants and what they carry, through reflection.
#[allow(dead_code)]
enum EguiError {
    InvalidScale,
    NotInitialized,
}

/// The overlay's frames, from its render thread to the script's draw loop.
static BRIDGE: FrameBridge<egui::Context> = FrameBridge::new();

/// Whether `init` has hooked the overlay's frames up to [`BRIDGE`].
static INITIALISED: AtomicBool = AtomicBool::new(false);

fn init_early() {
    if INITIALISED.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::info!("overlay::egui: init_early called");

    let overlay = match runga::init() {
        Ok(overlay) => overlay,
        Err(e) => {
            INITIALISED.store(false, Ordering::SeqCst);
            crate::log_error(format_args!("overlay::egui: runga::init failed: {e}"));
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

/// The egui key `name` names, in any letter case.
fn key_named(name: &str) -> Option<egui::Key> {
    const KEYS: &[(&str, egui::Key)] = &[
        ("f1", egui::Key::F1),
        ("f2", egui::Key::F2),
        ("f3", egui::Key::F3),
        ("f4", egui::Key::F4),
        ("f5", egui::Key::F5),
        ("escape", egui::Key::Escape),
        ("esc", egui::Key::Escape),
        ("space", egui::Key::Space),
        ("tab", egui::Key::Tab),
        ("return", egui::Key::Enter),
        ("enter", egui::Key::Enter),
    ];
    KEYS.iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|(_, key)| *key)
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
                let f = factor as f32;
                if f <= 0.0 {
                    return Err(EguiError::InvalidScale);
                }
                let overlay = runga::overlay().ok_or(EguiError::NotInitialized)?;
                overlay.set_scale(f);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_name_is_matched_in_any_case() {
        assert_eq!(key_named("F1"), Some(egui::Key::F1));
        assert_eq!(key_named("Esc"), Some(egui::Key::Escape));
        assert_eq!(key_named("ENTER"), Some(egui::Key::Enter));
        assert_eq!(key_named("return"), Some(egui::Key::Enter));
        assert_eq!(key_named("f12"), None);
        assert_eq!(key_named(""), None);
    }
}
