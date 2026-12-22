//! `std::re::elf`: ELF files (Linux executables and `.so` libraries).
//!
//! `elf::ElfFile` reads a file; its fields (`header`, `sections`,
//! `program_headers`) are read straight through facet, and its methods are
//! the things pewter computes.

use pewter::elf::{
    ElfClass, ElfFile, ElfImageDef, ElfMachine, SectionFlags, SectionType, SegmentFlags,
};
use xur_runtime::XurStr;
use xur_runtime::registry::ModuleBuilder;

use crate::error_text;
use crate::re::flags::register_flags;
use crate::re::native::{bytes_sig, open_bytes, open_path, path_sig};

pub(super) fn register(elf: &mut ModuleBuilder<'_>) {
    elf.ty::<ElfFile<'static>>()
        .raw_function_sig(
            "parse",
            bytes_sig::<ElfFile<'static>>("data"),
            |cx, args| open_bytes(cx, args, ElfFile::parse),
        )
        .raw_function_sig("open", path_sig::<ElfFile<'static>>(), |cx, args| {
            open_path(cx, args, ElfFile::parse)
        })
        .method("is_64", |f: &ElfFile<'static>| f.is_64())
        .method("section_names", |f: &ElfFile<'static>| {
            f.sections
                .iter()
                .map(|s| s.name.to_owned())
                .collect::<Vec<_>>()
        })
        .named_method(
            "section",
            &["name"],
            |f: &ElfFile<'static>, name: XurStr| f.section_by_name(&name).cloned(),
        )
        .method("symbols", |f: &ElfFile<'static>| {
            f.symbols().map_err(error_text)
        })
        .named_method(
            "find_symbol",
            &["name"],
            |f: &ElfFile<'static>, name: XurStr| f.find_symbol(&name).map_err(error_text),
        )
        .method("relocations", |f: &ElfFile<'static>| {
            f.relocations().map_err(error_text)
        })
        .named_method(
            "vaddr_to_offset",
            &["vaddr"],
            |f: &ElfFile<'static>, vaddr: u64| f.vaddr_to_offset(vaddr),
        )
        .named_method(
            "offset_to_vaddr",
            &["offset"],
            |f: &ElfFile<'static>, offset: usize| f.offset_to_vaddr(offset),
        )
        .named_method(
            "read",
            &["vaddr", "len"],
            |f: &ElfFile<'static>, vaddr: u64, len: usize| {
                f.data_at_vaddr(vaddr)
                    .and_then(|data| data.get(..len))
                    .map(<[u8]>::to_vec)
            },
        )
        // Relocation-resolved pointers as (location, target) virtual-address pairs.
        .method(
            "relocated_pointers",
            |f: &ElfFile<'static>| -> Result<Vec<(u64, u64)>, String> {
                f.relocated_pointers().map(|rp| rp.0).map_err(error_text)
            },
        );

    register_image_def(elf);

    register_flags!(elf, "section_flags", SectionFlags, u64);
    register_flags!(elf, "segment_flags", SegmentFlags, u32);
}

/// `elf::ImageDef`: build a shared object from scratch, and `elf::dynamic_proxy`
/// for a forwarding `.so`. Mirrors `pe::ImageDef`.
fn register_image_def(elf: &mut ModuleBuilder<'_>) {
    elf.ty_named::<ElfImageDef>("ImageDef")
        .named_function(
            "new_shared",
            &["class", "machine"],
            |class: ElfClass, machine: ElfMachine| ElfImageDef::new_shared(class, machine),
        )
        .named_method(
            "section_index",
            &["name"],
            |def: &ElfImageDef, name: XurStr| def.section_index(&name),
        )
        .named_method_mut(
            "add_section",
            &["name", "section_type", "flags", "data"],
            |def: &mut ElfImageDef,
             name: String,
             section_type: SectionType,
             flags: u64,
             data: Vec<u8>|
             -> usize {
                def.add_section(
                    &name,
                    section_type,
                    SectionFlags::from_bits_retain(flags),
                    data,
                )
            },
        )
        .method_mut("write", |def: &mut ElfImageDef| {
            def.write_file().map_err(error_text)
        });

    // Whether `data` starts as an ELF file does.
    elf.named_function("is_elf", &["data"], |data: Vec<u8>| ElfFile::is_elf(&data));
    elf.named_function(
        "dynamic_proxy",
        &["class", "machine", "soname", "needed"],
        |class: ElfClass, machine: ElfMachine, soname: String, needed: Vec<String>| {
            let needed: Vec<&str> = needed.iter().map(String::as_str).collect();
            ElfImageDef::dynamic_proxy(class, machine, &soname, &needed).map_err(error_text)
        },
    );
}
