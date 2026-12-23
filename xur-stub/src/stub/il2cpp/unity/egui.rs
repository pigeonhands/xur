use std::sync::atomic::{AtomicBool, Ordering};

use facet::Facet;
use hao_egui::Context;
use hao_il2cpp_unity::egui as hao_egui;
use hao_il2cpp_unity::egui::TextureId;
use hao_il2cpp_unity::{KeyCode, input};
use xur_runtime::{Raise, Registry, RunResult, RuntimeError, XurFn, XurStr};

use xur_std::gui::{EguiCtx, Texture};

use crate::stub::frame_bridge::{AlreadyRunning, FRAME_WAIT, FrameBridge};
use crate::stub::il2cpp::XurUnityObject;

#[derive(Facet)]
#[repr(C)]
enum EguiError {
    InvalidScale,
}

/// The overlay's frames, from Unity's main thread to the script's draw loop.
static BRIDGE: FrameBridge<Context> = FrameBridge::new();

/// Whether `init` has hooked the overlay's frames up to [`BRIDGE`].
static INITIALISED: AtomicBool = AtomicBool::new(false);

fn init_early() {
    if INITIALISED.swap(true, Ordering::SeqCst) {
        return;
    }
    hao_il2cpp_unity::on_init(move |_il2cpp| {
        let watched = hao_il2cpp_unity::on_quit(|_exit_code| {
            hao_il2cpp_unity::shutdown();
            BRIDGE.shut_down();
        });
        if let Err(error) = watched {
            crate::log_error(format_args!(
                "egui: the overlay is not shut down when the game quits: {error}"
            ));
        }

        // Unity draws on its main thread, so while that thread waits for the
        // script it runs what the script queues for it.
        hao_il2cpp_unity::dispatch::set_waker(|| BRIDGE.wake());

        hao_egui::on_egui(move |ctx| {
            if hao_il2cpp_unity::is_shutting_down() {
                BRIDGE.shut_down();
                return;
            }
            #[cfg(feature = "overlay")]
            look_like_the_overlay(ctx);
            BRIDGE.offer(
                ctx.clone(),
                FRAME_WAIT,
                hao_il2cpp_unity::dispatch::drain_pending,
            );
        })?;
        Ok(())
    });
}

/// Gives `ctx`, the first time, the dark theme of the overlay other games
/// have (`std::stub::overlay`), so that a script's panel looks the same in
/// both.
#[cfg(feature = "overlay")]
fn look_like_the_overlay(ctx: &Context) {
    static THEMED: std::sync::Once = std::sync::Once::new();
    THEMED.call_once(|| {
        ctx.set_theme(hao_egui::Theme::Dark);
        ctx.set_style_of(hao_egui::Theme::Dark, runga::egui_theme());
    });
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::il2cpp::unity::egui", |m| {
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
                hao_egui::set_ui_scale(f);
                Ok(())
            },
        );

        m.named_function(
            "register_texture",
            &["obj"],
            |obj: XurUnityObject| -> Result<Texture, String> {
                crate::stub::il2cpp::started::runtime()
                    .map_err(|why| format!("register_texture: {why}"))?;
                let tex_id = hao_egui::register_user_texture(obj.obj())
                    .map_err(|e| format!("register_texture: {e}"))?;
                match tex_id {
                    TextureId::User(id) => Ok(Texture::User(id as i64)),
                    TextureId::Managed(_) => Err("register_texture: unexpected texture id".into()),
                }
            },
        );

        m.named_function("unregister_texture", &["tex"], |tex: Texture| {
            if let Texture::User(id) = tex {
                hao_egui::unregister_user_texture(TextureId::User(id as u64));
            }
        });

        register_run(m);

        // The shape vocabulary (Color, rgb/rgba, Canvas) is shared with the runga
        // overlay; here it paints on this frame's Unity egui context.
        #[cfg(feature = "overlay")]
        crate::stub::overlay::canvas::register_shapes(m);

        m.function("frame_count", || -> i64 { BRIDGE.frame_count() as i64 });

        let mut ty = m.ty_existing::<EguiCtx>();
        ty.named_method("key", &["name"], |_ctx: &EguiCtx, name: XurStr| -> bool {
            // An unknown key name is simply "not pressed" (false), matching the
            // overlay egui `key` and the `if f1 && !f1_down` toggle pattern.
            parse_keycode(&name).is_some_and(|code| input::key(code).unwrap_or(false))
        });
        // A Canvas on this frame's context, for shapes under every egui window
        // (ESP boxes, labels). Valid only during the draw callback.
        #[cfg(feature = "overlay")]
        ty.method(
            "canvas",
            |ctx: &EguiCtx| -> crate::stub::overlay::canvas::Canvas {
                crate::stub::overlay::canvas::Canvas::new(ctx.ctx())
            },
        );
    });
}

fn register_run(m: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    m.named_function("run", &["draw"], |draw: XurFn<fn(EguiCtx)>| -> Raise<()> {
        Raise(run_frames(&draw))
    });
}

/// Hand each frame's egui context to `draw` until the game shuts down.
fn run_frames(draw: &XurFn<fn(EguiCtx)>) -> RunResult<()> {
    if !INITIALISED.load(Ordering::SeqCst) {
        return Err(RuntimeError::new(
            "egui not initialised (call egui::init() in ctor)",
        ));
    }
    BRIDGE
        .run(|ctx| {
            if let Err(error) = draw.call(EguiCtx::from_ctx(ctx)) {
                let message = draw.describe_error(&error);
                crate::log_error(format_args!("draw error: {message}"));
                hao_egui::Window::new("xur error").show(ctx, |ui| {
                    ui.colored_label(hao_egui::Color32::RED, format!("draw error: {message}"));
                });
            }
        })
        .map_err(|AlreadyRunning| {
            RuntimeError::new("egui::run is already running: a frame has one draw function")
        })
}

/// The Unity key `name` names, in any letter case: by a short name most keys
/// of a trainer have, or the one Unity gives it.
fn parse_keycode(name: &str) -> Option<KeyCode> {
    const SHORT_NAMES: &[(&str, KeyCode)] = &[
        ("esc", KeyCode::ESCAPE),
        ("enter", KeyCode::RETURN),
        ("ins", KeyCode::INSERT),
        ("del", KeyCode::DELETE),
        ("lshift", KeyCode::LEFT_SHIFT),
        ("rshift", KeyCode::RIGHT_SHIFT),
        ("lctrl", KeyCode::LEFT_CONTROL),
        ("rctrl", KeyCode::RIGHT_CONTROL),
        ("lalt", KeyCode::LEFT_ALT),
        ("ralt", KeyCode::RIGHT_ALT),
    ];
    SHORT_NAMES
        .iter()
        .find(|(short, _)| short.eq_ignore_ascii_case(name))
        .map(|&(_, code)| code)
        .or_else(|| KeyCode::from_name(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_has_its_short_name_and_the_one_unity_gives_it() {
        for (name, key) in [
            ("f1", KeyCode::F1),
            ("F6", KeyCode::F6),
            ("esc", KeyCode::ESCAPE),
            ("escape", KeyCode::ESCAPE),
            ("space", KeyCode::SPACE),
            ("tab", KeyCode::TAB),
            ("enter", KeyCode::RETURN),
            ("return", KeyCode::RETURN),
            ("backspace", KeyCode::BACKSPACE),
            ("ins", KeyCode::INSERT),
            ("insert", KeyCode::INSERT),
            ("del", KeyCode::DELETE),
            ("delete", KeyCode::DELETE),
            ("home", KeyCode::HOME),
            ("end", KeyCode::END),
            ("left", KeyCode::LEFT),
            ("right", KeyCode::RIGHT),
            ("up", KeyCode::UP),
            ("down", KeyCode::DOWN),
            ("LShift", KeyCode::LEFT_SHIFT),
            ("rshift", KeyCode::RIGHT_SHIFT),
            ("lctrl", KeyCode::LEFT_CONTROL),
            ("rctrl", KeyCode::RIGHT_CONTROL),
            ("lalt", KeyCode::LEFT_ALT),
            ("ralt", KeyCode::RIGHT_ALT),
            ("LeftShift", KeyCode::LEFT_SHIFT),
        ] {
            assert_eq!(parse_keycode(name), Some(key), "{name}");
        }
        assert_eq!(parse_keycode("no such key"), None);
    }

    #[cfg(feature = "overlay")]
    #[test]
    fn a_panel_has_the_look_of_the_overlay() {
        let ctx = Context::default();
        look_like_the_overlay(&ctx);
        assert_eq!(ctx.theme(), hao_egui::Theme::Dark);
        assert_eq!(
            ctx.style_of(hao_egui::Theme::Dark).visuals,
            runga::egui_theme().visuals
        );
    }
}
