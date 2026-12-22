//! `std::gui` handles from scripts, drawn into a headless egui frame.

mod common;

use xur_runtime::XurFn;
use xur_std::gui::EguiUi;

/// `std` plus `test_gui::frame(draw)`, which runs one headless frame and
/// calls `draw` with the `Ui` of its central panel.
fn registry() -> xur_runtime::Registry {
    let registry = xur_std::registry();
    registry.module("test_gui").named_function(
        "frame",
        &["draw"],
        |draw: XurFn<fn(EguiUi)>| -> Result<(), String> {
            let mut outcome = Ok(());
            let context = egui::Context::default();
            let mut output = context.run_ui(egui::RawInput::default(), |ui| {
                outcome = EguiUi::scope(ui, |handle| draw.call(handle))
                    .map_err(|error| error.message().to_owned());
            });
            output.textures_delta.clear();
            outcome
        },
    );
    registry
}

#[test]
fn widgets_draw_inside_the_body() {
    let printed = common::run_with(
        registry(),
        r#"use std::io;
fn main() {
    let clicked = [];
    test_gui::frame(|ui| {
        ui.label("hello");
        clicked.push(ui.button("press"));
        let total = ui.horizontal(|row| { row.label("a"); 41 + 1 });
        io::println("{}", total);
    }).unwrap();
    io::println("{}", clicked);
}"#,
    )
    .unwrap();
    assert_eq!(printed, "42\n[false]\n");
}

#[test]
fn a_ui_kept_past_its_body_is_an_error() {
    let error = common::run_with(
        registry(),
        r#"fn main() {
    let kept = [];
    test_gui::frame(|ui| kept.push(ui)).unwrap();
    kept[0].label("late");
}"#,
    )
    .unwrap_err();
    assert!(error.contains("after the body"), "{error}");
}

#[test]
fn drawing_on_the_outer_ui_inside_a_container_is_an_error() {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = common::run_with(
            registry(),
            r#"use std::io;
fn main() {
    test_gui::frame(|ui| {
        ui.horizontal(|row| {
            row.label("fine");
            ui.label("aliased");
        });
        io::println("drawn");
    }).unwrap();
}"#,
        );
        let _ = sender.send(result);
    });
    // The body's error is logged by the container, which carries on.
    let printed = receiver
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the program deadlocked")
        .unwrap();
    assert_eq!(printed, "drawn\n");
}

#[test]
fn a_colour_component_outside_a_byte_is_an_error() {
    let printed = common::run_with(
        registry(),
        r#"use std::io;
fn main() {
    io::println("{}", test_gui::frame(|ui| ui.colored_label(255, 0, 128, "fine")));
    io::println("{}", test_gui::frame(|ui| ui.colored_label(256, 0, 0, "wrapped to black")));
    io::println("{}", test_gui::frame(|ui| ui.colored_label(0, -1, 0, "wrapped to green")));
}"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "Ok(())\nErr(\"colored_label: red is 256, and a colour component is 0 to 255\")\nErr(\"colored_label: green is -1, and a colour component is 0 to 255\")\n"
    );
}
