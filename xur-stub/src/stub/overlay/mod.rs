pub(crate) mod canvas;
mod egui;
mod keys;

use xur_runtime::Registry;

pub(crate) fn register(registry: &Registry) {
    canvas::register(registry);
    egui::register(registry);
}
