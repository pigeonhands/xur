use facet::Facet;
use xur_runtime::Registry;

use crate::stub::il2cpp::started;

#[derive(Facet)]
#[repr(C)]
// A script reads the variants and what they carry, through reflection.
#[allow(dead_code)]
enum TimeError {
    SetScale(String),
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::stub::il2cpp::unity::time", |m| {
        use hao_il2cpp_unity::time;
        started::note_used();
        // Each looks `Time` up, which the runtime can't take before it has
        // started: until then these read as they do when the lookup fails.
        let has_started = || started::runtime().is_ok();

        m.reflect_type::<TimeError>(TimeError::SHAPE.type_identifier);

        m.function("scale", move || -> f64 {
            if !has_started() {
                return 1.0;
            }
            time::scale().unwrap_or(1.0) as f64
        });

        m.named_function(
            "set_scale",
            &["scale"],
            |scale: f64| -> Result<(), TimeError> {
                started::runtime().map_err(TimeError::SetScale)?;
                time::set_scale(scale as f32).map_err(|e| TimeError::SetScale(e.to_string()))
            },
        );

        m.function("delta", move || -> f64 {
            if !has_started() {
                return 0.0;
            }
            time::delta().unwrap_or(0.0) as f64
        });

        m.function("frame_count", move || -> i64 {
            if !has_started() {
                return 0;
            }
            time::frame_count().unwrap_or(0) as i64
        });
    });
}
