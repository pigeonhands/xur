pub(crate) mod canvas;
mod egui;

use xur_runtime::Registry;

pub(crate) fn register(registry: &Registry) {
    canvas::register(registry);
    egui::register(registry);
}
