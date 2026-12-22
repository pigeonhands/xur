//! `std::re::dotnet::obf` from scripts.

mod common;

#[test]
fn a_progress_callback_may_use_the_module_and_the_obfuscator() {
    let printed = common::run_within(
        20,
        r#"use std::io;
use std::re::dotnet;
use std::re::dotnet::obf;
fn main() -> Result<()> {
    let app = dotnet::new("App", dotnet::ModuleKind::Dll);
    app.add_type(dotnet::static_class(app, "App", "Program"));
    let obfuscator = obf::with_seed(7);
    obfuscator.on_progress(|event| {
        io::println("event {} {}", app.all_types().len() >= 0, obfuscator.symbols_map().len() == 0);
    });
    obfuscator.obfuscate(app)?;
    io::println("{}", app.all_types().len() > 0);
    Ok(())
}"#,
    )
    .unwrap();
    assert!(printed.starts_with("event true true\n"), "{printed}");
    assert!(printed.ends_with("\ntrue\n"), "{printed}");
}
