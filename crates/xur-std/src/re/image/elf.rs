//! `std::re::elf`: ELF files (Linux executables and `.so` libraries).
//!
//! `elf::ElfFile` reads a file; its fields (`header`, `sections`,
//! `program_headers`) are read straight through facet, and its methods are
//! the things pewter computes.

use bitflags::Flags;
use pewter::elf::{
    DynamicEntry, DynamicTag, ElfClass, ElfFile, ElfImageDef, ElfMachine, ElfType,
    RelocatedPointers, SectionFlags, SectionType, SegmentFlags, SegmentType, Symbol, SymbolBinding,
    SymbolType, SymbolVisibility,
};
use xur_runtime::convert::to_value;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{RunResult, RuntimeError, TypeDesc, Value, XurStr};

use crate::error_text;
use crate::re::flags::{flag_variants, register_flags};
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
        // The entries of the dynamic section, up to its end marker.
        .method("dynamic_entries", |f: &ElfFile<'static>| {
            f.dynamic_entries().map_err(error_text)
        })
        // The libraries the file asks the loader for (`DT_NEEDED`).
        .method(
            "needed",
            |f: &ElfFile<'static>| -> Result<Vec<String>, String> {
                f.needed_libraries()
                    .map(|names| names.into_iter().map(str::to_owned).collect())
                    .map_err(error_text)
            },
        )
        // The name the file gives itself (`DT_SONAME`).
        .method(
            "soname",
            |f: &ElfFile<'static>| -> Result<Option<String>, String> {
                f.soname()
                    .map(|name| name.map(str::to_owned))
                    .map_err(error_text)
            },
        )
        // The library search paths the file carries: `DT_RPATH`, searched
        // before the environment's, and `DT_RUNPATH`, searched after it.
        .method(
            "rpath",
            |f: &ElfFile<'static>| -> Result<Option<String>, String> {
                f.rpath()
                    .map(|path| path.map(str::to_owned))
                    .map_err(error_text)
            },
        )
        .method(
            "runpath",
            |f: &ElfFile<'static>| -> Result<Option<String>, String> {
                f.runpath()
                    .map(|path| path.map(str::to_owned))
                    .map_err(error_text)
            },
        )
        // The code range of every frame description in `.eh_frame`, sorted
        // by start: where the functions are, with no symbols needed.
        .method("fde_ranges", |f: &ElfFile<'static>| f.read_fde_ranges())
        // The pointer at `vaddr` as the loader would leave it: the target
        // `relocations` (from `relocated_pointers`) gives that slot, else
        // the word in the file.
        .named_method(
            "read_pointer",
            &["vaddr", "relocations"],
            |f: &ElfFile<'static>, vaddr: u64, relocations: Vec<(u64, u64)>| {
                f.read_pointer(vaddr, &RelocatedPointers(relocations))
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

    let variants = flag_variants!(SectionFlags, u64);
    elf.repr_enum("SectionFlags", &variants);
    let variants = flag_variants!(SegmentFlags, u32);
    elf.repr_enum("SegmentFlags", &variants);
    // The tags of dynamic entries, each named as its `DT_*` constant is
    // without the prefix.
    elf.repr_enum("DynamicTag", &dynamic_tags());
    // The `DT_*` name of a dynamic entry's tag; `none` for a tag without
    // one.
    elf.named_function("dynamic_tag_name", &["tag"], |tag: u64| {
        DynamicTag::from_u64(tag).name()
    });
}

/// The dynamic tags pewter names, as `(name, value)`: the name is the
/// `DT_*` constant's without its prefix.
fn dynamic_tags() -> Vec<(&'static str, i64)> {
    DynamicTag::KNOWN
        .iter()
        .filter_map(|tag| {
            let name = tag.name()?;
            let value = i64::try_from(tag.to_u64()).ok()?;
            Some((name.strip_prefix("DT_").unwrap_or(name), value))
        })
        .collect()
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

/// The symbol a method was called on, without its name: the fields its
/// methods read.
fn symbol_of(args: &[Value]) -> RunResult<Symbol<'static>> {
    let [Value::Record(record)] = args else {
        return Err(RuntimeError::new("expected a `Symbol` and no arguments"));
    };
    let field = |name: &str| -> RunResult<u64> {
        record
            .fields
            .iter()
            .find(|(field, _)| field.as_str() == name)
            .and_then(|(_, value)| match value {
                Value::Int(number) => number.to_u64(),
                _ => None,
            })
            .ok_or_else(|| RuntimeError::new(format!("the `Symbol` has no integer `{name}`")))
    };
    Ok(Symbol {
        name: "",
        name_offset: 0,
        value: field("value")?,
        size: field("size")?,
        info: field("info")? as u8,
        other: field("other")? as u8,
        section_index: field("section_index")? as u16,
        dynamic: false,
    })
}

/// Methods of the types the shape walk registers.
pub(super) fn register_type_methods(elf: &mut ModuleBuilder<'_>) {
    // A symbol reaches a script as a record of its fields (it borrows its
    // name from the file), so its methods take the record.
    elf.ty_existing::<Symbol<'static>>()
        // What the symbol names (a function, an object, ...) and how it is
        // bound; `None` for a value the format does not define.
        .raw_method_sig(
            "symbol_type",
            RawSig::new().returns(TypeDesc::of::<Option<SymbolType>>()),
            |cx, args| to_value(cx, &symbol_of(args)?.symbol_type()),
        )
        .raw_method_sig(
            "binding",
            RawSig::new().returns(TypeDesc::of::<Option<SymbolBinding>>()),
            |cx, args| to_value(cx, &symbol_of(args)?.binding()),
        )
        // Where the symbol can be seen and bound from; `None` never, as
        // every value of the two bits is defined.
        .raw_method_sig(
            "visibility",
            RawSig::new().returns(TypeDesc::of::<Option<SymbolVisibility>>()),
            |cx, args| to_value(cx, &symbol_of(args)?.visibility()),
        )
        // Defined in this file, rather than imported.
        .raw_method_sig(
            "is_defined",
            RawSig::new().returns(TypeDesc::of::<bool>()),
            |_, args| Ok(Value::Bool(symbol_of(args)?.is_defined())),
        );
    elf.ty_existing::<DynamicEntry>()
        // The `DT_*` name of the entry's tag; `none` for a tag without one.
        .method("tag_name", |entry: &DynamicEntry| entry.tag_name());
    elf.ty_existing::<ElfMachine>()
        .named_function("from_u16", &["value"], ElfMachine::from_u16)
        .method("to_u16", |machine: &ElfMachine| machine.to_u16())
        // The relocation type that adds the load address to a pointer, and
        // the types that store a symbol's address.
        .method("relative_relocation_type", |machine: &ElfMachine| {
            machine.relative_relocation_type()
        })
        .method(
            "absolute_relocation_types",
            |machine: &ElfMachine| -> Vec<u32> { machine.absolute_relocation_types().to_vec() },
        );
    elf.ty_existing::<ElfType>()
        .named_function("from_u16", &["value"], ElfType::from_u16)
        .method("to_u16", |file_type: &ElfType| file_type.to_u16());
    elf.ty_existing::<SectionType>()
        .named_function("from_u32", &["value"], SectionType::from_u32)
        .method("to_u32", |section_type: &SectionType| section_type.to_u32());
    elf.ty_existing::<SegmentType>()
        .named_function("from_u32", &["value"], SegmentType::from_u32)
        .method("to_u32", |segment_type: &SegmentType| segment_type.to_u32());
}
