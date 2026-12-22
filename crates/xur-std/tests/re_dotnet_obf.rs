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

#[test]
fn the_write_time_tricks_change_the_written_image() {
    let printed = common::output(
        r##"use std::io;
use std::bytes;
use std::re::dotnet;
use std::re::dotnet::obf;
fn count(image: bytes, needle: bytes) -> i64 {
    let found = 0;
    let rest = image;
    loop {
        match rest.find(needle) {
            Some(at) => { found += 1; rest = rest.slice(at + 1, rest.len()).unwrap(); }
            None => break,
        }
    }
    found
}
fn directories(image: bytes) -> u32 {
    let header = image.read_u32_le(60) + 24;
    let wide = image.read_u16_le(header) == 0x20b;
    image.read_u32_le(header + if wide { 108 } else { 92 })
}
fn build() -> dotnet::Module {
    let app = dotnet::new("App", dotnet::ModuleKind::Dll);
    app.add_type(dotnet::static_class(app, "App", "Program"));
    app
}
fn main() -> Result<()> {
    let plain = obf::with_seed(7).write(build())?;
    let shadowed = obf::with_seed(7).with_shadow_heap().write(build())?;
    let shrunk = obf::with_seed(7).with_shrink_data_directories().write(build())?;
    io::println("{} {}", count(plain, b"#Strings"), count(shadowed, b"#Strings"));
    io::println("{} {}", directories(plain), directories(shrunk));
    Ok(())
}"##,
    );
    // A second `#Strings` heap, and data directories that stop short of the
    // CLR header's (index 14).
    assert_eq!(printed, "1 2\n16 14\n");
}
