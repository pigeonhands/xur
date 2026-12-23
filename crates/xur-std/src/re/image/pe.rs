//! `std::re::pe`: Windows PE files (`.exe`, `.dll`, `.sys`).
//!
//! `pe::PEFile` reads a file as it is, its fields (`coff_header`,
//! `optional_header`, `sections`, ...) read straight through facet;
//! `pe::ImageDef` is an image that can be changed and written back out.

use bitflags::Flags;
use facet::{Facet, Peek};
use pewter::PEFile;
use pewter::pe::coff::ImageFileCharacteristics;
use pewter::pe::file::definition::{PEImageDef, SectionHeap};
use pewter::pe::optional_header::{
    ImageDllCharacteristics, OptVariant, OptionalHeaderWindowsSpecificFields, Pe32, Pe32Plus,
};
use pewter::pe::sections::edata::ExportDef;
use pewter::pe::sections::{SectionFlags, SectionRow};
use xur_runtime::convert::{ConvertCx, to_value};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Record, Registry, RunResult, Value, XurStr};
use xur_span::Symbol;

use crate::error_text;
use crate::re::flags::{flag_variants, register_flags};
use crate::re::native::{bytes_sig, open_bytes, open_path, path_sig};

/// A section's name, without the padding of its 8-byte field.
fn section_name(row: &SectionRow<'_>) -> String {
    let name = &row.row.name;
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    String::from_utf8_lossy(&name[..end]).into_owned()
}

pub(super) fn register(registry: &Registry, pe: &mut ModuleBuilder<'_>) {
    // Generic and opaque, so named here rather than by the shape walk.
    let pe32 = <OptionalHeaderWindowsSpecificFields<Pe32> as Facet>::SHAPE;
    let pe32_plus = <OptionalHeaderWindowsSpecificFields<Pe32Plus> as Facet>::SHAPE;
    registry.converter(pe32, windows_fields::<Pe32>);
    registry.converter(pe32_plus, windows_fields::<Pe32Plus>);
    pe.reflect_type::<OptionalHeaderWindowsSpecificFields<Pe32>>(
        "OptionalHeaderWindowsSpecificFields32",
    )
    .reflect_type::<OptionalHeaderWindowsSpecificFields<Pe32Plus>>(
        "OptionalHeaderWindowsSpecificFields64",
    );

    // pewter's own `PEFile`, holding the bytes it borrows. Its fields are
    // read through facet; only the computed tables are methods.
    pe.ty::<PEFile<'static>>()
        .raw_function_sig("parse", bytes_sig::<PEFile<'static>>("data"), |cx, args| {
            open_bytes(cx, args, PEFile::parse)
        })
        .raw_function_sig("open", path_sig::<PEFile<'static>>(), |cx, args| {
            open_path(cx, args, PEFile::parse)
        })
        .method("section_names", |f: &PEFile<'static>| {
            f.sections.0.0.iter().map(section_name).collect::<Vec<_>>()
        })
        .named_method("section", &["name"], |f: &PEFile<'static>, name: XurStr| {
            f.sections
                .0
                .0
                .iter()
                .find(|row| section_name(row) == *name)
                .cloned()
        })
        // The section whose mapped range holds `rva`.
        .named_method(
            "section_at_rva",
            &["rva"],
            |f: &PEFile<'static>, rva: u32| f.sections.find_rva(rva as usize).cloned(),
        )
        // The file offset of the byte mapped at `rva`; `none` when that byte
        // has no file data.
        .named_method(
            "rva_to_offset",
            &["rva"],
            |f: &PEFile<'static>, rva: u32| f.rva_to_offset(rva),
        )
        // The RVA the byte at file `offset` is mapped to; `none` outside the
        // headers and every section's data.
        .named_method(
            "offset_to_rva",
            &["offset"],
            |f: &PEFile<'static>, offset: usize| f.offset_to_rva(offset),
        )
        .method("exports", |f: &PEFile<'static>| {
            f.read_export_table().map_err(error_text)
        })
        .method("imports", |f: &PEFile<'static>| {
            f.read_import_table().map_err(error_text)
        })
        .method("resources", |f: &PEFile<'static>| {
            f.read_resource_directory().map_err(error_text)
        })
        .method("relocations", |f: &PEFile<'static>| {
            f.read_base_relocation_table().map_err(error_text)
        })
        .method("exceptions", |f: &PEFile<'static>| {
            f.read_exeption_table().map_err(error_text)
        })
        .method("certificates", |f: &PEFile<'static>| {
            f.read_certificate_table().map_err(error_text)
        })
        .method("clr_header", |f: &PEFile<'static>| {
            f.read_clr_runtime_header().map_err(error_text)
        })
        .method("to_image_def", |f: &PEFile<'static>| {
            PEImageDef::from_pe_file(f.clone())
        });

    // An editable image. Its fields are read through facet too; the methods
    // change it or compute things facet cannot.
    pe.ty_named::<PEImageDef>("ImageDef")
        .named_function("new_dll", &["machine"], PEImageDef::new_dll)
        .named_function("parse", &["data"], |data: Vec<u8>| {
            PEImageDef::parse(&data).map_err(error_text)
        })
        .named_function("open", &["path"], |path: XurStr| {
            let data = std::fs::read(&*path).map_err(error_text)?;
            PEImageDef::parse(&data).map_err(error_text)
        })
        .named_method("section", &["name"], |def: &PEImageDef, name: XurStr| {
            def.sections.by_name(&name).cloned()
        })
        .named_method(
            "read_at_rva",
            &["rva", "len"],
            |def: &PEImageDef, rva: u32, len: usize| def.read_at_rva(rva, len).map(<[u8]>::to_vec),
        )
        .method("exports", |def: &PEImageDef| {
            def.read_export_table().map_err(error_text)
        })
        .method("entry_point", |def: &PEImageDef| {
            def.optional_header.standard_fields.address_of_entry_point
        })
        .method("image_base", |def: &PEImageDef| {
            def.optional_header.windows_specific_fields.image_base()
        })
        .named_method_mut(
            "set_entry_point",
            &["rva"],
            |def: &mut PEImageDef, rva: u32| {
                def.optional_header.standard_fields.address_of_entry_point = rva;
            },
        )
        .named_method_mut(
            "write_at_rva",
            &["rva", "data"],
            |def: &mut PEImageDef, rva: u32, data: Vec<u8>| {
                def.write_at_rva(rva, &data).map_err(error_text)
            },
        )
        .named_method_mut(
            "add_section",
            &["name", "flags", "data"],
            |def: &mut PEImageDef, name: String, flags: u32, data: Vec<u8>| {
                let section: &mut SectionHeap =
                    def.new_section(name, SectionFlags::from_bits_retain(flags));
                section.data = data;
                section.virtual_address
            },
        )
        .named_method_mut(
            "add_exports",
            &["dll_name", "exports"],
            |def: &mut PEImageDef, dll_name: String, exports: Vec<(String, u32)>| {
                let exports: Vec<_> = exports
                    .into_iter()
                    .map(|(name, rva)| ExportDef::rva(&name, rva))
                    .collect();
                def.add_export_table(&dll_name, 1, &exports)
                    .map_err(error_text)
            },
        )
        .named_method_mut(
            "add_imports",
            &["dll_name", "symbols"],
            |def: &mut PEImageDef, dll_name: String, symbols: Vec<String>| {
                let symbol_refs: Vec<&str> = symbols.iter().map(String::as_str).collect();
                def.add_import_table(&[(dll_name.as_str(), &symbol_refs)])
                    .map_err(error_text)
            },
        )
        .method_mut("strip_certificate", |def: &mut PEImageDef| {
            def.strip_certificate()
        })
        .method_mut("write", |def: &mut PEImageDef| {
            def.write_file().map_err(error_text)
        });

    super::pe_tables::register(pe);
    super::pe_build::register(pe);
    super::pe_edit::register(pe);
    super::pe_resources::register(pe);

    register_flags!(pe, "section_flags", SectionFlags, u32);
    register_flags!(pe, "file_characteristics", ImageFileCharacteristics, u16);
    register_flags!(pe, "dll_characteristics", ImageDllCharacteristics, u16);

    let variants = flag_variants!(SectionFlags, u32);
    pe.repr_enum("SectionFlags", &variants);
    let variants = flag_variants!(ImageFileCharacteristics, u16);
    pe.repr_enum("FileCharacteristics", &variants);
    let variants = flag_variants!(ImageDllCharacteristics, u16);
    pe.repr_enum("DllCharacteristics", &variants);
}

/// The Windows-specific fields of the optional header, which facet sees as
/// opaque because their size depends on PE32 or PE32+.
fn windows_fields<A>(cx: &dyn ConvertCx, peek: Peek<'_, 'static>) -> RunResult<Value>
where
    A: OptVariant + 'static,
    A::Addr: Into<u64>,
    OptionalHeaderWindowsSpecificFields<A>: Facet<'static>,
{
    let f: &OptionalHeaderWindowsSpecificFields<A> =
        peek.get().map_err(xur_runtime::convert::reflect_error)?;
    let addr = |a: A::Addr| -> RunResult<Value> { to_value(cx, &a.into()) };
    let fields = [
        ("image_base", addr(f.image_base)?),
        ("section_alignment", Value::Int(f.section_alignment.into())),
        ("file_alignment", Value::Int(f.file_alignment.into())),
        (
            "major_operating_system_version",
            Value::Int(f.major_operating_system_version.into()),
        ),
        (
            "minor_operating_system_version",
            Value::Int(f.minor_operating_system_version.into()),
        ),
        (
            "major_image_version",
            Value::Int(f.major_image_version.into()),
        ),
        (
            "minor_image_version",
            Value::Int(f.minor_image_version.into()),
        ),
        (
            "major_subsystem_version",
            Value::Int(f.major_subsystem_version.into()),
        ),
        (
            "minor_subsystem_version",
            Value::Int(f.minor_subsystem_version.into()),
        ),
        (
            "win32_version_value",
            Value::Int(f.win32_version_value.into()),
        ),
        ("size_of_image", Value::Int(f.size_of_image.into())),
        ("size_of_headers", Value::Int(f.size_of_headers.into())),
        ("check_sum", Value::Int(f.check_sum.into())),
        ("subsystem", to_value(cx, &f.subsystem)?),
        (
            "dll_characteristics",
            Value::Int(f.dll_characteristics.bits().into()),
        ),
        ("size_of_stack_reserve", addr(f.size_of_stack_reserve)?),
        ("size_of_stack_commit", addr(f.size_of_stack_commit)?),
        ("size_of_heap_reserve", addr(f.size_of_heap_reserve)?),
        ("size_of_heap_commit", addr(f.size_of_heap_commit)?),
        ("loader_flags", Value::Int(f.loader_flags.into())),
        (
            "number_of_rva_and_sizes",
            Value::Int(f.number_of_rva_and_sizes.into()),
        ),
    ];
    let record = Record {
        ty: cx.registry().type_of_shape(peek.shape()),
        variant: None,
        fields: fields
            .into_iter()
            .map(|(name, value)| (Symbol::intern(name), value))
            .collect(),
    };
    Ok(Value::Record(record.into()))
}
