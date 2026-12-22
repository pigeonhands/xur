//! `std::re` images from scripts.

mod common;

use common::output;

#[test]
fn a_new_sections_permissions_are_an_enum_value_or_its_name() {
    let printed = output(
        r#"use std::io;
use std::re;
use std::re::SectionPermissions;
use std::re::pe;
use std::re::pe::{ImageFileMachine, SectionFlags};
fn main() -> Result<()> {
    let dll = pe::ImageDef::new_dll(ImageFileMachine::Amd64);
    dll.add_section(".text", SectionFlags::CNT_CODE | SectionFlags::MEM_EXECUTE | SectionFlags::MEM_READ, b"\xc3");
    let image = re::AnyImage::load(dll.write()?)?;
    let by_value = [
        image.add_section("a", b"a\x00", SectionPermissions::ReadOnly)?,
        image.add_section("b", b"b\x00", SectionPermissions::ReadWrite)?,
        image.add_section("c", b"c\x00", SectionPermissions::ReadExecute)?,
    ];
    let by_name = [
        image.add_section("d", b"d\x00", "ro")?,
        image.add_section("e", b"e\x00", "rw")?,
        image.add_section("f", b"f\x00", "rx")?,
    ];
    let loaded = re::AnyImage::load(image.write()?)?;
    for vaddr in by_value { io::println("{}", loaded.c_str(vaddr).unwrap()); }
    for vaddr in by_name { io::println("{}", loaded.c_str(vaddr).unwrap()); }
    io::println("{}", image.add_section("g", b"g", "wx"));
    Ok(())
}"#,
    );
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(lines[..6], ["a", "b", "c", "d", "e", "f"], "{printed}");
    assert!(
        lines[6].starts_with("Err(")
            && lines[6].contains("wx")
            && lines[6].contains("\\\"ro\\\"")
            && lines[6].contains("\\\"rw\\\"")
            && lines[6].contains("\\\"rx\\\""),
        "{printed}"
    );
}
