//! Lifecycle pump and frame callbacks.

use xur_runtime::TypeDesc;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{RuntimeError, Value};

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.function("hook_scene_tree", || {
        #[cfg(target_arch = "x86_64")]
        super::frame_pump::request();
    });

    m.named_function(
        "intercept_process",
        &["assembly", "type_name", "method"],
        |assembly: String, type_name: String, method: String| {
            #[cfg(all(unix, target_arch = "x86_64"))]
            {
                super::frame_pump::note_the_first_frame();
                let lib = super::detect_lib_name();
                hao_godot::lifecycle::intercept_process(&assembly, &type_name, &method, &lib);
            }
            #[cfg(not(all(unix, target_arch = "x86_64")))]
            {
                let _ = (&assembly, &type_name, &method);
            }
        },
    );

    let on_process = RawSig::new().param("callback", TypeDesc::func([], TypeDesc::UNIT));
    m.raw_function_sig("on_process", on_process, |cx, args| {
        let [callback] = args else {
            return Err(RuntimeError::new("`on_process` takes a callback"));
        };
        let callback = callback.clone();
        let handle: Box<xur_vm::SharedHandle> = cx
            .shared_handle()
            .and_then(|h| h.downcast().ok())
            .ok_or_else(|| RuntimeError::new("on_process requires VM support"))?;
        let handle = *handle;

        hao_godot::lifecycle::on_process(move || {
            if let Err(e) = handle.call_closure(&callback, &[]) {
                crate::log_error(format_args!(
                    "godot on_process callback error: {}",
                    e.message()
                ));
            }
        });
        Ok(Value::Unit)
    });

    m.function("shutdown", hao_godot::lifecycle::shutdown);
    m.function("is_shutting_down", || {
        hao_godot::lifecycle::is_shutting_down()
    });
}
