//! Building a PE image from its headers up: `pe::ImageDef::new` with an
//! `OptionalHeader`, the header setters, data directories, export tables
//! with forwarders, and writing with or without the header fix-up.

use pewter::image::Export;
use pewter::pe::coff::{ImageFileCharacteristics, ImageFileMachine};
use pewter::pe::file::definition::PEImageDef;
use pewter::pe::optional_header::data_directories::{ImageDataDirectory, SectionName};
use pewter::pe::optional_header::{ImageDllCharacteristics, ImageSubsystem, OptionalHeader};
use pewter::pe::sections::edata::{ExportDef, forward_all_exports};
use xur_runtime::registry::ModuleBuilder;

use crate::error_text;

/// Registers a `set_<field>` method for each named field of the optional
/// header's Windows-specific part.
macro_rules! header_setters {
    ($builder:expr, $($setter:ident: $ty:ty),* $(,)?) => {
        $(
            $builder.named_method_mut(
                stringify!($setter),
                &["value"],
                |def: &mut PEImageDef, value: $ty| {
                    def.optional_header.windows_specific_fields.$setter(value);
                },
            );
        )*
    };
}

/// Methods of `pe::ImageDef` and the functions of `std::re::pe` for building.
pub(super) fn register(pe: &mut ModuleBuilder<'_>) {
    let mut def = pe.ty_existing::<PEImageDef>();
    def
        // A new image with no sections; `characteristics` are the COFF
        // header's bits.
        .named_function(
            "new",
            &["machine", "characteristics", "optional_header"],
            |machine: ImageFileMachine, characteristics: u16, optional_header: OptionalHeader| {
                PEImageDef::new(
                    machine,
                    ImageFileCharacteristics::from_bits_retain(characteristics),
                    optional_header,
                )
            },
        )
        .method("file_alignment", |def: &PEImageDef| def.file_alignment())
        .method("section_alignment", |def: &PEImageDef| {
            def.section_alignment()
        })
        // The RVA `add_section` would give the next section.
        .method("next_section_rva", |def: &PEImageDef| {
            def.next_section_rva()
        })
        // The data mapped from `rva` to the end of its section.
        .named_method("data_at_rva", &["rva"], |def: &PEImageDef, rva: u32| {
            def.data_at_rva(rva).map(<[u8]>::to_vec)
        })
        .named_method("section_at_rva", &["rva"], |def: &PEImageDef, rva: u32| {
            def.sections.find_rva(rva as usize).cloned()
        })
        .method("has_overlapping_sections", |def: &PEImageDef| {
            def.sections.has_overlapping_sections()
        })
        .method("tls", |def: &PEImageDef| {
            def.read_tls_directory().map_err(error_text)
        })
        .named_method(
            "data_directory",
            &["name"],
            |def: &PEImageDef, name: SectionName| def.optional_header.try_get_data_directory(name),
        )
        .named_method_mut(
            "set_data_directory",
            &["name", "virtual_address", "size"],
            |def: &mut PEImageDef, name: SectionName, virtual_address: u32, size: u32| {
                def.optional_header.data_directories.set_directory(
                    name,
                    ImageDataDirectory {
                        virtual_address,
                        size,
                    },
                );
            },
        )
        .named_method_mut(
            "set_subsystem",
            &["value"],
            |def: &mut PEImageDef, value: ImageSubsystem| {
                def.optional_header
                    .windows_specific_fields
                    .set_subsystem(value);
            },
        )
        .named_method_mut(
            "set_dll_characteristics",
            &["bits"],
            |def: &mut PEImageDef, bits: u16| {
                def.optional_header
                    .windows_specific_fields
                    .set_dll_characteristics(ImageDllCharacteristics::from_bits_retain(bits));
            },
        )
        // An export table whose entries are RVAs in this image or forwarders
        // to other DLLs; entry `i` has the ordinal `ordinal_base + i`.
        .named_method_mut(
            "add_export_table",
            &["dll_name", "ordinal_base", "exports"],
            |def: &mut PEImageDef, dll_name: String, ordinal_base: u32, exports: Vec<ExportDef>| {
                def.add_export_table(&dll_name, ordinal_base, &exports)
                    .map_err(error_text)
            },
        )
        // Recompute the header sizes, section offsets and directory count,
        // as `write` does first.
        .method_mut("fix_headers", |def: &mut PEImageDef| {
            def.fix_headers().map_err(error_text)
        })
        // The file as the headers stand, with nothing recomputed.
        .method("write_no_fix", |def: &PEImageDef| {
            def.write_no_fix().map_err(error_text)
        });
    header_setters!(
        def,
        set_image_base: u64,
        set_section_alignment: u32,
        set_file_alignment: u32,
        set_major_operating_system_version: u16,
        set_minor_operating_system_version: u16,
        set_major_image_version: u16,
        set_minor_image_version: u16,
        set_major_subsystem_version: u16,
        set_minor_subsystem_version: u16,
        set_win32_version_value: u32,
        set_size_of_image: u32,
        set_size_of_headers: u32,
        set_check_sum: u32,
        set_size_of_stack_reserve: u64,
        set_size_of_stack_commit: u64,
        set_size_of_heap_reserve: u64,
        set_size_of_heap_commit: u64,
        set_loader_flags: u32,
        set_number_of_rva_and_sizes: u32,
    );

    // Export definitions that forward every one of `exports` to the same
    // symbol in `module`, with the ordinal base to give `add_export_table`.
    pe.named_function(
        "forward_all_exports",
        &["exports", "module"],
        |exports: Vec<Export>, module: String| forward_all_exports(&exports, &module),
    );
}

/// Functions and methods of the types the shape walk registers.
pub(super) fn register_type_methods(pe: &mut ModuleBuilder<'_>) {
    pe.ty_existing::<OptionalHeader>()
        // A PE32 or PE32+ header with the usual linker defaults and all 16
        // data directories.
        .named_function(
            "new_pe32",
            &["subsystem", "image_base"],
            OptionalHeader::new_pe32,
        )
        .named_function(
            "new_pe32_plus",
            &["subsystem", "image_base"],
            OptionalHeader::new_pe32_plus,
        )
        // The header's size in the file, with its data directories.
        .method("size", |header: &OptionalHeader| header.size())
        // The data directory `name`, if the header counts that many.
        .named_method(
            "try_get_data_directory",
            &["name"],
            |header: &OptionalHeader, name: SectionName| header.try_get_data_directory(name),
        );
    pe.ty_existing::<ExportDef>()
        .named_function("rva", &["name", "rva"], |name: String, rva: u32| {
            ExportDef::rva(name, rva)
        })
        .named_function(
            "forwarder",
            &["name", "forwarder"],
            |name: String, forwarder: String| ExportDef::forwarder(name, forwarder),
        );
}
