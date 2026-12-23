//! `std::re::elf` and the format-neutral `std::re::AnyImage` from scripts.
//! The ELF files read here are built in the script with pewter's writer, or
//! are the C library the test process has loaded.
#![cfg(target_os = "linux")]

mod common;

use common::output;
use pewter::elf::{
    DT_NEEDED, DT_NULL, DT_RPATH, DT_RUNPATH, ElfClass, ElfFile, ElfImageDef, ElfMachine,
};

/// `data` as a xur `bytes` literal.
fn bytes_literal(data: &[u8]) -> String {
    let mut literal = String::from("b\"");
    for byte in data {
        literal.push_str(&format!("\\x{byte:02x}"));
    }
    literal.push('"');
    literal
}

/// A 64-bit shared object whose dynamic section has a `DT_RUNPATH` and a
/// `DT_RPATH` beside its name and one needed library: a proxy with three
/// needed libraries, the second and third of which are given the tags of
/// the two search paths (each is a string table offset, as a needed
/// library's name is).
fn shared_object_with_search_paths() -> Vec<u8> {
    let mut image = ElfImageDef::dynamic_proxy(
        ElfClass::Elf64,
        ElfMachine::X86_64,
        "libproxy.so",
        &["libreal.so", "$ORIGIN/lib", "/opt/lib:/usr/lib"],
    )
    .unwrap();
    let dynamic = ElfFile::parse(&image)
        .unwrap()
        .section_by_name(".dynamic")
        .unwrap()
        .header
        .offset as usize;
    let mut needed = 0;
    for entry in (dynamic..).step_by(16) {
        let tag = u64::from_le_bytes(image[entry..entry + 8].try_into().unwrap());
        if tag == DT_NULL {
            break;
        }
        if tag != DT_NEEDED {
            continue;
        }
        needed += 1;
        let search_path_tag = match needed {
            2 => DT_RUNPATH,
            3 => DT_RPATH,
            _ => continue,
        };
        image[entry..entry + 8].copy_from_slice(&search_path_tag.to_le_bytes());
    }
    image
}

#[test]
fn an_elf_files_search_paths_and_dynamic_tags_are_named() {
    let printed = output(&format!(
        r#"use std::io;
use std::re::elf;
use std::re::elf::DynamicTag;
fn main() -> Result<()> {{
    let file = elf::ElfFile::parse({image})?;
    io::println("{{}} {{}}", file.rpath()?, file.runpath()?);
    io::println("{{}} {{}}", file.needed()?, file.soname()?);
    let entries = file.dynamic_entries()?;
    let names = entries.map(|entry| entry.tag_name().unwrap());
    io::println("{{}}", names.contains("DT_RUNPATH") && names.contains("DT_RPATH") && names.contains("DT_STRTAB"));
    let runpath = entries.find(|entry| entry.tag == DynamicTag::RUNPATH).unwrap();
    let rpath = entries.find(|entry| entry.tag == DynamicTag::RPATH).unwrap();
    io::println("{{}} {{}}", runpath.tag_name(), rpath.tag_name());
    io::println("{{}} {{}} {{}}", DynamicTag::RUNPATH, DynamicTag::GNU_HASH, DynamicTag::FLAGS_1);
    io::println("{{}} {{}}", elf::dynamic_tag_name(DynamicTag::VERNEEDNUM), elf::dynamic_tag_name(0x12345));

    let plain = elf::ElfFile::parse(elf::dynamic_proxy(elf::ElfClass::Elf64, elf::ElfMachine::X86_64, "libplain.so", [])?)?;
    io::println("{{}} {{}}", plain.rpath()?, plain.runpath()?);
    Ok(())
}}"#,
        image = bytes_literal(&shared_object_with_search_paths())
    ));
    assert_eq!(
        printed,
        "Some(\"/opt/lib:/usr/lib\") Some(\"$ORIGIN/lib\")\n\
         [\"libreal.so\"] Some(\"libproxy.so\")\ntrue\n\
         Some(\"DT_RUNPATH\") Some(\"DT_RPATH\")\n\
         RUNPATH GNU_HASH FLAGS_1\nSome(\"DT_VERNEEDNUM\") None\nNone None\n"
    );
}

#[test]
fn an_elf_symbols_visibility_is_read_from_its_other_byte() {
    let printed = output(
        r#"use std::io;
use std::native;
use std::re::elf;
use std::re::elf::SymbolVisibility;
fn main() -> Result<()> {
    let file = elf::ElfFile::open(native::find("libc")?.info()?.path)?;
    let symbols = file.symbols()?;
    io::println("{}", symbols.any(|symbol| symbol.visibility() == Some(SymbolVisibility::Default)));
    io::println("{}", symbols.any(|symbol| symbol.visibility().is_none()));
    let exported = symbols.find(|symbol| symbol.is_defined() && symbol.dynamic).unwrap();
    io::println("{}", exported.visibility() == Some(SymbolVisibility::Default) || exported.visibility() == Some(SymbolVisibility::Protected));
    io::println("{} {}", SymbolVisibility::Hidden, SymbolVisibility::Internal);
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "true\nfalse\ntrue\nSymbolVisibility::Hidden SymbolVisibility::Internal\n"
    );
}

#[test]
fn an_elf_files_dynamic_section_names_what_it_needs() {
    let printed = output(
        r#"use std::io;
use std::re::elf;
use std::re::elf::{DynamicTag, ElfClass, ElfMachine};
fn main() -> Result<()> {
    let built = elf::dynamic_proxy(ElfClass::Elf64, ElfMachine::X86_64, "libproxy.so", ["libreal.so", "libpayload.so"])?;
    let file = elf::ElfFile::parse(built)?;
    io::println("{} {}", file.soname()?, file.needed()?);
    let entries = file.dynamic_entries()?;
    io::println("{}", entries.filter(|entry| entry.tag == DynamicTag::NEEDED).len());
    io::println("{}", entries.any(|entry| entry.tag == DynamicTag::SONAME));
    io::println("{}", entries.any(|entry| entry.tag == DynamicTag::STRTAB && file.read(entry.value, 1).is_some()));
    io::println("{}", entries.any(|entry| entry.tag == DynamicTag::NULL));
    io::println("{}", file.fde_ranges().len());
    let dynamic = file.section(".dynamic").unwrap().header;
    io::println("{}", elf::section_flags_names(dynamic.flags));
    io::println("{}", dynamic.flags == elf::SectionFlags::ALLOC | elf::SectionFlags::WRITE);
    io::println("{}", file.program_headers[0].flags == elf::SegmentFlags::READ | elf::SegmentFlags::WRITE);
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "Some(\"libproxy.so\") [\"libreal.so\", \"libpayload.so\"]\n2\ntrue\ntrue\nfalse\n0\n\
         [\"WRITE\", \"ALLOC\"]\ntrue\ntrue\n"
    );
}

#[test]
fn an_elf_files_symbols_frames_and_pointers_are_read() {
    // The C library this process has loaded: a linked ELF with symbols,
    // unwind frames and relocated pointers, found by asking the loader.
    let printed = output(
        r#"use std::io;
use std::native;
use std::re::elf;
use std::re::elf::{SymbolBinding, SymbolType};
fn main() -> Result<()> {
    let file = elf::ElfFile::open(native::find("libc")?.info()?.path)?;
    let symbols = file.symbols()?;
    let function = symbols.find(|symbol| symbol.symbol_type() == Some(SymbolType::Func) && symbol.is_defined()).unwrap();
    io::println("{} {}", function.value != 0, function.binding().is_some());
    io::println("{}", symbols.any(|symbol| symbol.binding() == Some(SymbolBinding::Global) && !symbol.is_defined()));
    io::println("{}", symbols.any(|symbol| symbol.symbol_type() == Some(SymbolType::Object)));

    let ranges = file.fde_ranges();
    let first = ranges[0];
    io::println("{} {}", ranges.len() > 100, first.pc_begin < first.pc_end);
    io::println("{}", ranges[1].pc_begin >= first.pc_begin);

    let relocations = file.relocated_pointers()?;
    let slot = relocations[0];
    io::println("{}", file.read_pointer(slot.0, relocations) == Some(slot.1));
    io::println("{}", file.read_pointer(slot.0, []) != Some(0) || slot.1 != 0);
    io::println("{}", file.read_pointer(0xffffffffffff0000, relocations));
    io::println("{}", file.needed()?.any(|name| name.starts_with("ld-linux")));

    let machine = file.header.machine;
    io::println("{} {}", machine.to_u16() == elf::ElfMachine::from_u16(machine.to_u16()).to_u16(), machine.relative_relocation_type().is_some());
    io::println("{}", machine.absolute_relocation_types().len() > 0);
    io::println("{} {}", file.header.file_type.to_u16(), elf::ElfType::from_u16(2));
    io::println("{} {}", elf::SectionType::Dynamic.to_u32(), elf::SectionType::from_u32(11));
    io::println("{} {}", elf::SegmentType::Load.to_u32(), elf::SegmentType::from_u32(2));
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "true true\ntrue\ntrue\ntrue true\ntrue\ntrue\ntrue\nNone\ntrue\ntrue true\ntrue\n\
         3 ElfType::Exec\n6 SectionType::DynSym\n1 SegmentType::Dynamic\n"
    );
}

#[test]
fn an_elf_image_takes_raw_sections_and_needed_libraries() {
    let printed = output(
        r#"use std::io;
use std::re;
use std::re::elf;
use std::re::elf::{ElfClass, ElfMachine, SectionType};
use std::re::pe;
fn main() -> Result<()> {
    let built = elf::dynamic_proxy(ElfClass::Elf64, ElfMachine::X86_64, "libproxy.so", ["libreal.so"])?;
    let image = re::AnyImage::load(built)?;
    io::println("{}", image.add_raw_section(".mynote", SectionType::Note, 0, b"note")?);
    let loaded = image.add_raw_section(".mydata", SectionType::ProgBits, elf::SectionFlags::ALLOC | elf::SectionFlags::WRITE, b"data\x00")?;
    io::println("{}", loaded != 0);
    image.add_needed("libextra.so")?;
    let written = image.write()?;
    let file = elf::ElfFile::parse(written)?;
    io::println("{}", file.needed()?);
    io::println("{} {}", file.section(".mynote").unwrap().data, file.section(".mynote").unwrap().header.section_type);
    io::println("{}", re::AnyImage::load(written)?.c_str(loaded));

    let proxy = image.forwarding_proxy("libproxy.so", "libproxy_real.so", "libpayload.so", "payload_init", false)?;
    let proxied = elf::ElfFile::parse(proxy)?;
    io::println("{} {}", proxied.soname()?, proxied.needed()?);

    // The two are ELF only.
    let dll = re::AnyImage::load(pe::ImageDef::new_dll(pe::ImageFileMachine::Amd64).write()?)?;
    io::println("{}", dll.add_needed("other.dll"));
    io::println("{}", dll.add_raw_section(".x", SectionType::Note, 0, b"x"));
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "0\ntrue\n[\"libreal.so\", \"libextra.so\"]\nb\"note\" SectionType::Note\nSome(\"data\")\n\
         Some(\"libproxy.so\") [\"libproxy_real.so\", \"libpayload.so\"]\n\
         Err(\"the image is not an ELF file\")\nErr(\"the image is not an ELF file\")\n"
    );
}

#[test]
fn a_pe_image_gives_a_forwarding_proxy_and_its_pointer_slots() {
    let printed = output(
        r#"use std::io;
use std::re;
use std::re::pe;
use std::re::pe::{ImageFileMachine, SectionFlags};
fn main() -> Result<()> {
    let dll = pe::ImageDef::new_dll(ImageFileMachine::Amd64);
    let text = dll.add_section(".text", SectionFlags::CNT_CODE | SectionFlags::MEM_EXECUTE | SectionFlags::MEM_READ, b"\xc3");
    dll.add_section(".data", SectionFlags::CNT_INITIALIZED_DATA | SectionFlags::MEM_READ | SectionFlags::MEM_WRITE, std::bytes::zeroed(20));
    dll.add_exports("real.dll", [("first", text), ("second", text)])?;
    let image = re::AnyImage::load(dll.write()?)?;
    let exports = image.exports()?;
    io::println("{} {}", exports[0].forwarder_in("real_orig"), exports[1].forwarder_in("x"));

    let proxy = re::AnyImage::load(image.forwarding_proxy("real.dll", "real_orig", "payload.dll", "payload_init", false)?)?;
    for export in proxy.exports()? {
        io::println("{} {} {}", export.name, export.ordinal, export.location);
    }
    let imports = pe::PEFile::parse(proxy.write()?)?.imports()?.unwrap();
    io::println("{}", imports.entries.0[0].dll_name);

    let segment = image.data_segments()[0];
    let slots = image.pointer_slots(segment.0, segment.1)?;
    io::println("{} {}", slots.len() == (segment.1 - segment.0) / 8, slots[1] - slots[0]);
    io::println("{}", image.pointer_slots(segment.0, segment.0 + 20)?.len());
    io::println("{}", image.pointer_slots(0, 0x7fffffffffffffff).is_err());
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "Some(\"real_orig.first\") Some(\"x.second\")\n\
         Some(\"first\") Some(1) ExportLocation::Forwarder(\"real_orig.first\")\n\
         Some(\"second\") Some(2) ExportLocation::Forwarder(\"real_orig.second\")\n\
         payload.dll\ntrue 8\n2\ntrue\n"
    );
}
