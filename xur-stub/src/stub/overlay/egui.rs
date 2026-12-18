use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use facet::Facet;
use runga::egui;
use xur_runtime::convert::into_value;
use xur_runtime::registry::RawSig;
use xur_runtime::{Registry, RuntimeError, Value, XurStr};

use xur_runtime::TypeDesc;
use xur_std::gui::EguiCtx;

#[derive(Facet)]
#[repr(C)]
#[allow(dead_code)]
enum EguiError {
    InvalidScale,
    NotInitialized,
}

struct Bridge {
    mu: Mutex<BridgeState>,
    cv: Condvar,
    ready: AtomicBool,
    frames: AtomicU64,
}

struct BridgeState {
    ctx: Option<egui::Context>,
    done: bool,
    shutdown: bool,
}

impl Bridge {
    fn new() -> Self {
        Self {
            mu: Mutex::new(BridgeState {
                ctx: None,
                done: false,
                shutdown: false,
            }),
            cv: Condvar::new(),
            ready: AtomicBool::new(false),
            frames: AtomicU64::new(0),
        }
    }
}

static BRIDGE: OnceLock<Arc<Bridge>> = OnceLock::new();

fn get_or_init_bridge() -> Arc<Bridge> {
    Arc::clone(BRIDGE.get_or_init(|| Arc::new(Bridge::new())))
}

fn init_early() {
    tracing::info!("overlay::egui: init_early called");
    let bridge = get_or_init_bridge();
    let render_bridge = Arc::clone(&bridge);

    let overlay = match runga::init() {
        Ok(overlay) => overlay,
        Err(e) => {
            tracing::error!("overlay::egui: runga::init failed: {e}");
            return;
        }
    };
    let ui = overlay.set_ui(runga::EguiUi::new());
    ui.on_frame(move |ctx| {
        let n = render_bridge.frames.fetch_add(1, Ordering::Relaxed);
        if n == 0 {
            tracing::info!("overlay: first frame from render thread");
        }
        if n < 3 {
            tracing::debug!(
                "overlay: frame {n}, ready={}",
                render_bridge.ready.load(Ordering::Relaxed)
            );
        }

        if !render_bridge.ready.load(Ordering::Relaxed) {
            return;
        }

        {
            let mut state = render_bridge.mu.lock().unwrap();
            state.ctx = Some(ctx.clone());
            state.done = false;
            render_bridge.cv.notify_one();
        }
        {
            let mut state = render_bridge.mu.lock().unwrap();
            while !state.done {
                state = render_bridge.cv.wait(state).unwrap();
            }
        }
    });

    tracing::info!("overlay::egui: init complete");
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::overlay::egui", |m| {
        m.reflect_type(EguiError::SHAPE.type_identifier, EguiError::SHAPE);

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

        m.function("frame_count", || -> i64 {
            BRIDGE.get().map_or(0, |b| b.frames.load(Ordering::Relaxed)) as i64
        });

        let mut ty = m.ty_existing::<EguiCtx>();
        ty.named_method("key", &["name"], |ctx: &EguiCtx, name: XurStr| -> bool {
            ctx.ctx()
                .input(|i| match name.to_ascii_lowercase().as_str() {
                    "f1" => i.key_down(egui::Key::F1),
                    "f2" => i.key_down(egui::Key::F2),
                    "f3" => i.key_down(egui::Key::F3),
                    "f4" => i.key_down(egui::Key::F4),
                    "f5" => i.key_down(egui::Key::F5),
                    "escape" | "esc" => i.key_down(egui::Key::Escape),
                    "space" => i.key_down(egui::Key::Space),
                    "tab" => i.key_down(egui::Key::Tab),
                    "return" | "enter" => i.key_down(egui::Key::Enter),
                    _ => false,
                })
        });
    });
}

fn register_run(m: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    let run = RawSig::new().param(
        "draw",
        TypeDesc::func([TypeDesc::of::<xur_std::gui::EguiCtx>()], TypeDesc::UNIT),
    );
    m.raw_function_sig("run", run, move |cx, args| {
        let [draw] = args else {
            return Err(RuntimeError::new("`run` takes a draw function"));
        };
        if !matches!(draw, Value::Closure(_) | Value::Fn(_)) {
            return Err(RuntimeError::new("`draw` must be a function or closure"));
        }

        let draw = draw.clone();
        let bridge = BRIDGE
            .get()
            .ok_or_else(|| RuntimeError::new("egui not initialised (call egui::init() in ctor)"))?;

        tracing::info!("overlay::egui: run() called, marking ready");
        bridge.ready.store(true, Ordering::Relaxed);

        let mut frame_n = 0u64;
        loop {
            let ctx = {
                let mut state = bridge.mu.lock().unwrap();
                while state.ctx.is_none() && !state.shutdown {
                    state = bridge.cv.wait(state).unwrap();
                }
                if state.shutdown {
                    tracing::info!("overlay::egui: shutdown received");
                    return Ok(Value::Unit);
                }
                state.ctx.take().unwrap()
            };

            if frame_n == 0 {
                tracing::info!("overlay::egui: first draw dispatch to script");
            }
            frame_n += 1;

            // The overlay::draw shapes first: under the egui windows.
            if let Err(e) = super::canvas::run_draw(cx, &ctx) {
                let msg = crate::stub::script_error(&*cx, &e);
                tracing::error!("overlay draw error: {msg}");
                egui::Window::new("xur error").show(&ctx, |ui| {
                    ui.colored_label(egui::Color32::RED, format!("overlay draw error: {msg}"));
                });
            }
            let ctx_val = into_value(cx, EguiCtx::from_ctx(&ctx)).expect("EguiCtx registered");
            if let Err(e) = cx.call(&draw, &[ctx_val]) {
                let msg = crate::stub::script_error(&*cx, &e);
                tracing::error!("draw error: {msg}");
                egui::Window::new("xur error").show(&ctx, |ui| {
                    ui.colored_label(egui::Color32::RED, format!("draw error: {msg}"));
                });
            }

            {
                let mut state = bridge.mu.lock().unwrap();
                state.done = true;
                bridge.cv.notify_one();
            }
        }
    });
}
