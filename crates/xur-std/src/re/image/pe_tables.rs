//! What a PE file's data directories point at, beyond the tables `pe.rs`
//! reads: TLS, debug records, load config, unwind information and COFF
//! symbols.

use std::cell::RefCell;

use pewter::PEFile;
use pewter::elf::ElfMachine;
use pewter::pe::coff::ImageFileMachine;
use pewter::pe::sections::SectionTableRow;
use pewter::pe::sections::base_relocation::BaseRelocationType;
use pewter::pe::sections::certificate::{CertificateRevision, CertificateType};
use pewter::pe::sections::debug::{CodeViewPdb70, DebugEntry, DebugType, OwnedDebugEntry};
use pewter::pe::sections::load_config::LoadConfig;
use pewter::pe::sections::pdata::X64ExceptionHandlerTable;
use pewter::pe::sections::tls::TlsDirectory;
use pewter::pe::symbols::{CoffSymbol, OwnedCoffStringTable};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, RunResult, XurFn};

use crate::error_text;

/// The `read_pointer_at` callback of `TlsDirectory.callbacks`: the pointer
/// stored at a virtual address, or `none` where nothing is mapped.
type ReadPointer = XurFn<fn(u64) -> Option<u64>>;

/// `TlsDirectory.callbacks`: walks the callback array through the script's
/// `read_pointer_at`, whose error (if any) ends the walk and is raised.
fn tls_callbacks(
    directory: &TlsDirectory,
    is_pe32_plus: bool,
    read_pointer_at: &ReadPointer,
) -> RunResult<Vec<u64>> {
    let error = RefCell::new(None);
    let callbacks = directory.callbacks(is_pe32_plus, |virtual_address| {
        if error.borrow().is_some() {
            return None;
        }
        match read_pointer_at.call(virtual_address) {
            Ok(pointer) => pointer,
            Err(raised) => {
                *error.borrow_mut() = Some(raised);
                None
            }
        }
    });
    match error.into_inner() {
        Some(raised) => Err(raised),
        None => Ok(callbacks.0),
    }
}

/// Methods of `pe::PEFile` and the functions of `std::re::pe` for the
/// tables read here.
pub(super) fn register(pe: &mut ModuleBuilder<'_>) {
    // One entry of the debug directory, holding a copy of the record it
    // points at.
    pe.ty_named::<OwnedDebugEntry>("DebugEntry")
        // Whether the entry names a portable PDB, by its version stamp.
        .method("is_portable_pdb", |entry: &OwnedDebugEntry| {
            entry.is_portable_pdb()
        })
        // The `RSDS` record of a CodeView entry.
        .method("codeview", |entry: &OwnedDebugEntry| entry.codeview());
    // The string table after the COFF symbols, holding a copy of its bytes
    // (the whole table, starting with its 4-byte size).
    pe.ty_named::<OwnedCoffStringTable>("CoffStringTable")
        // The string at `offset`; `none` past the end or before the strings.
        .named_method(
            "get",
            &["offset"],
            |table: &OwnedCoffStringTable, offset: u32| table.get(offset).map(str::to_owned),
        )
        // Every string with the offset that names it, in table order.
        .method(
            "entries",
            |table: &OwnedCoffStringTable| -> Vec<(u32, String)> {
                table
                    .entries()
                    .into_iter()
                    .map(|(offset, string)| (offset, string.to_owned()))
                    .collect()
            },
        );

    pe.ty_existing::<PEFile<'static>>()
        .method("tls", |f: &PEFile<'static>| {
            f.read_tls_directory().map_err(error_text)
        })
        // The TLS callbacks as the virtual addresses the callback array
        // stores, and as RVAs; empty without a TLS directory or an array.
        .method("tls_callback_vas", |f: &PEFile<'static>| {
            f.read_tls_callback_vas().map_err(error_text)
        })
        .method("tls_callback_rvas", |f: &PEFile<'static>| {
            f.read_tls_callback_rvas().map_err(error_text)
        })
        .method(
            "debug_entries",
            |f: &PEFile<'static>| -> Result<Vec<OwnedDebugEntry>, String> {
                f.read_debug_directory()
                    .map(|entries| entries.iter().map(DebugEntry::to_owned_entry).collect())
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
        // The string table after the COFF symbols; empty without one.
        .method("coff_string_table", |f: &PEFile<'static>| {
            f.read_coff_string_table().to_owned_table()
        })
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
        });
}

/// Methods of the types the shape walk registers.
pub(super) fn register_type_methods(pe: &mut ModuleBuilder<'_>) {
    pe.ty_existing::<TlsDirectory>()
        // The TLS callbacks: the virtual addresses in the null-terminated
        // array at `address_of_callbacks`, read through `read_pointer_at`
        // (the pointer stored at a virtual address, 8 bytes wide for a PE32+
        // image and 4 otherwise, or `none` where nothing is mapped). By
        // value, so `read_pointer_at` may use the directory.
        .named_function(
            "callbacks",
            &["self", "is_pe32_plus", "read_pointer_at"],
            |directory: TlsDirectory,
             is_pe32_plus: bool,
             read_pointer_at: ReadPointer|
             -> Raise<Vec<u64>> {
                Raise(tls_callbacks(&directory, is_pe32_plus, &read_pointer_at))
            },
        );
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
