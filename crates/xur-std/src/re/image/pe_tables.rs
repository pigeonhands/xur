//! What a PE file's data directories point at, beyond the tables `pe.rs`
//! reads: TLS, debug records, load config, unwind information and COFF
//! symbols; and the PE checksum.

use facet::Facet;
use pewter::PEFile;
use pewter::elf::ElfMachine;
use pewter::pe::coff::ImageFileMachine;
use pewter::pe::file::definition::pe_checksum;
use pewter::pe::sections::SectionTableRow;
use pewter::pe::sections::base_relocation::BaseRelocationType;
use pewter::pe::sections::certificate::{CertificateRevision, CertificateType};
use pewter::pe::sections::debug::{CodeViewPdb70, DebugEntry, DebugType};
use pewter::pe::sections::load_config::LoadConfig;
use pewter::pe::sections::pdata::X64ExceptionHandlerTable;
use pewter::pe::symbols::CoffSymbol;
use xur_runtime::registry::ModuleBuilder;

use crate::error_text;

/// One entry of a PE file's debug directory, holding a copy of the record
/// it points at.
#[derive(Facet, Clone)]
pub struct ScriptDebugEntry {
    pub characteristics: u32,
    pub time_date_stamp: u32,
    pub major_version: u16,
    pub minor_version: u16,
    pub debug_type: DebugType,
    pub size_of_data: u32,
    /// RVA of the debug data when mapped, or 0.
    pub address_of_raw_data: u32,
    /// File offset of the debug data.
    pub pointer_to_raw_data: u32,
    /// The record itself.
    pub data: Vec<u8>,
}

impl From<DebugEntry<'_>> for ScriptDebugEntry {
    fn from(entry: DebugEntry<'_>) -> Self {
        ScriptDebugEntry {
            characteristics: entry.characteristics,
            time_date_stamp: entry.time_date_stamp,
            major_version: entry.major_version,
            minor_version: entry.minor_version,
            debug_type: entry.debug_type,
            size_of_data: entry.size_of_data,
            address_of_raw_data: entry.address_of_raw_data,
            pointer_to_raw_data: entry.pointer_to_raw_data,
            data: entry.data.to_vec(),
        }
    }
}

impl ScriptDebugEntry {
    /// The entry as pewter holds it, borrowing this one's record.
    fn borrowed(&self) -> DebugEntry<'_> {
        DebugEntry {
            characteristics: self.characteristics,
            time_date_stamp: self.time_date_stamp,
            major_version: self.major_version,
            minor_version: self.minor_version,
            debug_type: self.debug_type,
            size_of_data: self.size_of_data,
            address_of_raw_data: self.address_of_raw_data,
            pointer_to_raw_data: self.pointer_to_raw_data,
            data: &self.data,
        }
    }
}

/// Where the checksum field is in a PE file whose optional header follows
/// the COFF header at `e_lfanew`: 64 bytes into the optional header.
fn checksum_offset(file: &PEFile<'_>) -> usize {
    file.dos_header.e_lfanew as usize + 4 + 20 + 64
}

/// Methods of `pe::PEFile` and the functions of `std::re::pe` for the
/// tables read here.
pub(super) fn register(pe: &mut ModuleBuilder<'_>) {
    pe.ty_named::<ScriptDebugEntry>("DebugEntry")
        // Whether the entry names a portable PDB, by its version stamp.
        .method("is_portable_pdb", |entry: &ScriptDebugEntry| {
            entry.borrowed().is_portable_pdb()
        })
        // The `RSDS` record of a CodeView entry.
        .method("codeview", |entry: &ScriptDebugEntry| {
            entry.borrowed().codeview()
        });

    pe.ty_existing::<PEFile<'static>>()
        .method("tls", |f: &PEFile<'static>| {
            f.read_tls_directory().map_err(error_text)
        })
        .method(
            "debug_entries",
            |f: &PEFile<'static>| -> Result<Vec<ScriptDebugEntry>, String> {
                f.read_debug_directory()
                    .map(|entries| entries.into_iter().map(ScriptDebugEntry::from).collect())
                    .map_err(error_text)
            },
        )
        .method("codeview", |f: &PEFile<'static>| {
            f.read_codeview().map_err(error_text)
        })
        .method("load_config", |f: &PEFile<'static>| {
            f.read_load_config().map_err(error_text)
        })
        // The function starts in the Control Flow Guard table, as RVAs.
        .method("guard_cf_functions", |f: &PEFile<'static>| {
            f.read_guard_cf_functions().map_err(error_text)
        })
        // The SafeSEH handlers of an x86 image, as RVAs.
        .method("se_handlers", |f: &PEFile<'static>| {
            f.read_se_handlers().map_err(error_text)
        })
        .named_method("unwind_info", &["rva"], |f: &PEFile<'static>, rva: u32| {
            f.read_unwind_info(rva).map_err(error_text)
        })
        // The function a `.pdata` entry belongs to: the entry itself, or
        // the root of its chain.
        .named_method(
            "unwind_root",
            &["entry"],
            |f: &PEFile<'static>, entry: X64ExceptionHandlerTable| f.unwind_root(&entry),
        )
        // The x64 `.pdata` entries as (function, fragment) pairs.
        .method("x64_functions", |f: &PEFile<'static>| {
            f.read_x64_functions().map_err(error_text)
        })
        .method(
            "coff_symbols",
            |f: &PEFile<'static>| -> Result<Vec<CoffSymbol>, String> {
                f.read_coff_symbols()
                    .map(|table| table.symbols)
                    .map_err(error_text)
            },
        )
        .named_method(
            "coff_symbol_rva",
            &["symbol"],
            |f: &PEFile<'static>, symbol: CoffSymbol| f.coff_symbol_rva(&symbol),
        )
        // A section's full name: a `/N` name is looked up in the COFF
        // string table.
        .named_method(
            "section_name",
            &["row"],
            |f: &PEFile<'static>, row: SectionTableRow| f.section_name(&row),
        )
        // The file data mapped from `rva` to the end of its section.
        .named_method("data_at_rva", &["rva"], |f: &PEFile<'static>, rva: u32| {
            f.sections.find_rva_data(rva as usize).map(<[u8]>::to_vec)
        })
        // The checksum the file's bytes give, for comparing with the
        // header's `check_sum`.
        .method("checksum", |f: &PEFile<'static>| -> u32 {
            pe_checksum(f.file_bytes(), checksum_offset(f))
        });

    // The PE checksum of `data`, skipping the 4-byte checksum field at
    // `checksum_offset`.
    pe.named_function(
        "checksum",
        &["data", "checksum_offset"],
        |data: Vec<u8>, checksum_offset: usize| pe_checksum(&data, checksum_offset),
    );
}

/// Methods of the types the shape walk registers.
pub(super) fn register_type_methods(pe: &mut ModuleBuilder<'_>) {
    pe.ty_existing::<CodeViewPdb70>()
        // The GUID as debuggers print it.
        .method("guid_string", |record: &CodeViewPdb70| record.guid_string());
    pe.ty_existing::<CoffSymbol>()
        .method("is_function", |symbol: &CoffSymbol| symbol.is_function());
    pe.ty_existing::<LoadConfig>()
        // The bytes of one entry of the Control Flow Guard function table.
        .method("guard_cf_stride", |config: &LoadConfig| {
            config.guard_cf_stride()
        });
    pe.ty_existing::<DebugType>()
        .named_function("from_u32", &["value"], DebugType::from_u32)
        .method("to_u32", |debug_type: &DebugType| debug_type.to_u32());
    pe.ty_existing::<BaseRelocationType>()
        .named_function("from_u8", &["value"], |value: u8| {
            BaseRelocationType::from_u8(value).map_err(error_text)
        })
        .method("to_u8", |relocation_type: &BaseRelocationType| {
            relocation_type.to_u8()
        });
    pe.ty_existing::<CertificateType>()
        .named_function("from_u16", &["value"], CertificateType::from_u16)
        .method("to_u16", |certificate_type: &CertificateType| {
            certificate_type.to_u16()
        });
    pe.ty_existing::<CertificateRevision>()
        .named_function("from_u16", &["value"], CertificateRevision::from_u16)
        .method("to_u16", |revision: &CertificateRevision| revision.to_u16());
    pe.ty_existing::<ImageFileMachine>()
        .named_function("from_u16", &["value"], ImageFileMachine::from_u16)
        // The PE machine for an ELF machine, if there is one.
        .named_function("from_elf", &["machine"], |machine: ElfMachine| {
            ImageFileMachine::from_elf(machine)
        })
        .method("to_u16", |machine: &ImageFileMachine| machine.to_u16())
        // Whether images for the machine use the PE32+ format.
        .method("is_64_bit", |machine: &ImageFileMachine| {
            machine.is_64_bit()
        });
}
