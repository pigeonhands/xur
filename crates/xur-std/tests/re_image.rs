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

#[test]
fn a_pe_file_maps_rvas_to_file_offsets_and_back() {
    let printed = output(
        r#"use std::io;
use std::re::elf;
use std::re::pe;
use std::re::pe::{ImageFileMachine, SectionFlags};
fn main() -> Result<()> {
    let dll = pe::ImageDef::new_dll(ImageFileMachine::Amd64);
    dll.add_section(".text", SectionFlags::CNT_CODE | SectionFlags::MEM_EXECUTE | SectionFlags::MEM_READ, b"\xc3\x90");
    let image = dll.write()?;
    let file = pe::PEFile::parse(image)?;
    let text = file.section(".text").unwrap().row;
    let offset = file.rva_to_offset(text.virtual_address + 1).unwrap();
    io::println("{} {}", offset == text.pointer_to_raw_data + 1, image[offset]);
    io::println("{}", file.offset_to_rva(offset).unwrap() == text.virtual_address + 1);
    io::println("{} {}", file.rva_to_offset(0x7fff0000), file.offset_to_rva(image.len()));
    io::println("{}", file.section_at_rva(text.virtual_address + 1).unwrap().row.virtual_address == text.virtual_address);
    io::println("{}", file.section_at_rva(0x7fff0000).is_none());
    io::println("{} {}", elf::is_elf(image), elf::is_elf(b"\x7fELF\x02\x01\x01"));
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "true 144\ntrue\nNone None\ntrue\ntrue\nfalse true\n"
    );
}
