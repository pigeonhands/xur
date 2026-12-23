//! `std::re::pe` from scripts: the tables behind a PE file's data
//! directories, and building an image from its headers up. The PE files
//! read here are built in the test with pewter's writer.

mod common;

use common::output;
use pewter::PEFile;
use pewter::pe::coff::ImageFileMachine;
use pewter::pe::file::definition::PEImageDef;
use pewter::pe::optional_header::data_directories::{ImageDataDirectory, SectionName};
use pewter::pe::sections::SectionFlags;
use pewter::pe::sections::edata::ExportDef;

/// `data` as a xur `bytes` literal.
fn bytes_literal(data: &[u8]) -> String {
    let mut literal = String::from("b\"");
    for byte in data {
        literal.push_str(&format!("\\x{byte:02x}"));
    }
    literal.push('"');
    literal
}

/// Writes `value` little-endian at `offset` of `blob`.
fn put(blob: &mut [u8], offset: usize, value: &[u8]) {
    blob[offset..offset + value.len()].copy_from_slice(value);
}

const DEBUG_AT: u32 = 0x00;
const CODEVIEW_AT: u32 = 0x20;
const TLS_AT: u32 = 0x50;
const LOAD_CONFIG_AT: u32 = 0x80;
const GUARD_TABLE_AT: u32 = 0x180;
const UNWIND_ROOT_AT: u32 = 0x190;
const UNWIND_CHAINED_AT: u32 = 0x1a0;

/// An x64 DLL with a debug directory naming a PDB, a TLS directory, a load
/// config with a two-entry Control Flow Guard table, two `.pdata` entries
/// (the second chained to the first), an export and a forwarder, and a COFF
/// symbol table with a short and a long name.
fn fixture() -> Vec<u8> {
    let mut def = PEImageDef::new_dll(ImageFileMachine::Amd64);
    let base = def.optional_header.windows_specific_fields.image_base();
    let code = SectionFlags::CNT_CODE | SectionFlags::MEM_EXECUTE | SectionFlags::MEM_READ;
    let data = SectionFlags::CNT_INITIALIZED_DATA | SectionFlags::MEM_READ;
    let text = def.next_section_rva();
    def.new_section(".text", code).data = vec![0xc3; 0x20];
    let rdata = def.next_section_rva();

    let mut blob = vec![0u8; 0x1c0];
    let codeview: Vec<u8> = [
        b"RSDS".as_slice(),
        &[
            0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ],
        &7u32.to_le_bytes(),
        b"fixture.pdb\0",
    ]
    .concat();
    // IMAGE_DEBUG_DIRECTORY: type CodeView, then the record's size and RVA;
    // its file offset is filled in once the layout is known.
    put(&mut blob, DEBUG_AT as usize + 12, &2u32.to_le_bytes());
    put(
        &mut blob,
        DEBUG_AT as usize + 16,
        &(codeview.len() as u32).to_le_bytes(),
    );
    put(
        &mut blob,
        DEBUG_AT as usize + 20,
        &(rdata + CODEVIEW_AT).to_le_bytes(),
    );
    put(&mut blob, CODEVIEW_AT as usize, &codeview);
    // IMAGE_TLS_DIRECTORY64: raw data start and end, index, callbacks, zero
    // fill, characteristics.
    for (slot, value) in [0x1000u64, 0x1010, 0x2000, 0].into_iter().enumerate() {
        put(
            &mut blob,
            TLS_AT as usize + slot * 8,
            &(base + value).to_le_bytes(),
        );
    }
    put(&mut blob, TLS_AT as usize + 32, &0x40u32.to_le_bytes());
    // IMAGE_LOAD_CONFIG_DIRECTORY64: size, cookie, guard table, count, flags.
    let config = LOAD_CONFIG_AT as usize;
    put(&mut blob, config, &0x100u32.to_le_bytes());
    put(&mut blob, config + 88, &(base + 0x3000).to_le_bytes());
    put(
        &mut blob,
        config + 128,
        &(base + u64::from(rdata + GUARD_TABLE_AT)).to_le_bytes(),
    );
    put(&mut blob, config + 136, &2u64.to_le_bytes());
    put(&mut blob, config + 144, &0x100u32.to_le_bytes());
    put(&mut blob, GUARD_TABLE_AT as usize, &text.to_le_bytes());
    put(
        &mut blob,
        GUARD_TABLE_AT as usize + 4,
        &(text + 0x10).to_le_bytes(),
    );
    // UNWIND_INFO: version 1, a 4-byte prolog, one code, frame register 5.
    put(
        &mut blob,
        UNWIND_ROOT_AT as usize,
        &[0x01, 4, 1, 0x05, 0x04, 0x72, 0, 0],
    );
    // UNWIND_INFO chained to the first function's RUNTIME_FUNCTION.
    let first = [text, text + 0x10, rdata + UNWIND_ROOT_AT];
    let second = [text + 0x10, text + 0x20, rdata + UNWIND_CHAINED_AT];
    let runtime_function =
        |entry: [u32; 3]| -> Vec<u8> { entry.iter().flat_map(|part| part.to_le_bytes()).collect() };
    put(&mut blob, UNWIND_CHAINED_AT as usize, &[0x21, 0, 0, 0]);
    put(
        &mut blob,
        UNWIND_CHAINED_AT as usize + 4,
        &runtime_function(first),
    );
    def.new_section(".rdata", data).data = blob;
    let pdata = def.next_section_rva();
    def.new_section(".pdata", data).data =
        [runtime_function(first), runtime_function(second)].concat();

    let directories = &mut def.optional_header.data_directories;
    for (name, virtual_address, size) in [
        (SectionName::Debug, rdata + DEBUG_AT, 28),
        (SectionName::TlsTable, rdata + TLS_AT, 40),
        (SectionName::LoadConfigTable, rdata + LOAD_CONFIG_AT, 0x100),
        (SectionName::ExceptionTable, pdata, 24),
    ] {
        directories.set_directory(
            name,
            ImageDataDirectory {
                virtual_address,
                size,
            },
        );
    }
    def.add_export_table(
        "fixture.dll",
        5,
        &[
            ExportDef::rva("first", text),
            ExportDef::forwarder("second", "other.second"),
        ],
    )
    .unwrap();

    // The debug record's file offset, known once the image is laid out.
    let laid_out = def.write_file().unwrap();
    let offset = PEFile::parse(&laid_out)
        .unwrap()
        .rva_to_offset(rdata + CODEVIEW_AT)
        .unwrap();
    def.write_at_rva(rdata + DEBUG_AT + 24, &(offset as u32).to_le_bytes())
        .unwrap();
    let mut image = def.write_file().unwrap();

    // The COFF symbol table and its string table go after the sections.
    let symbols_at = image.len() as u32;
    let symbol = |name: [u8; 8], value: u32, section: i16, symbol_type: u16, class: u8| {
        let mut record = name.to_vec();
        record.extend(value.to_le_bytes());
        record.extend(section.to_le_bytes());
        record.extend(symbol_type.to_le_bytes());
        record.extend([class, 0]);
        record
    };
    image.extend(symbol(*b"entry\0\0\0", 0x10, 1, 0x20, 2));
    image.extend(symbol([0, 0, 0, 0, 4, 0, 0, 0], 8, 2, 0, 3));
    let long_name = b"a_rather_long_symbol_name\0";
    image.extend((4 + long_name.len() as u32).to_le_bytes());
    image.extend(long_name);
    let coff_header = u32::from_le_bytes(image[0x3c..0x40].try_into().unwrap()) as usize + 4;
    put(&mut image, coff_header + 8, &symbols_at.to_le_bytes());
    put(&mut image, coff_header + 12, &2u32.to_le_bytes());
    image
}

/// Runs `body` as the statements of a `main` that has the fixture parsed
/// as `file` and its bytes as `image`.
fn with_fixture(body: &str) -> String {
    output(&format!(
        "use std::io;\nuse std::re;\nuse std::re::pe;\n\
         fn main() -> Result<()> {{\n    let image = {};\n    let file = pe::PEFile::parse(image)?;\n\
         {body}\n    Ok(())\n}}",
        bytes_literal(&fixture())
    ))
}

#[test]
fn a_pe_files_debug_directory_names_its_pdb() {
    let printed = with_fixture(
        r#"    let entries = file.debug_entries()?;
    let entry = entries[0];
    io::println("{} {} {}", entries.len(), entry.debug_type, entry.debug_type.to_u32());
    io::println("{} {}", entry.size_of_data == entry.data.len(), entry.is_portable_pdb());
    io::println("{}", file.rva_to_offset(entry.address_of_raw_data).unwrap() == entry.pointer_to_raw_data);
    let named = entry.codeview().unwrap();
    io::println("{} {} {}", named.path, named.age, named.guid_string());
    let found = file.codeview()?.unwrap();
    io::println("{} {}", found.path, found.guid == named.guid);
    io::println("{}", pe::DebugType::from_u32(16));
    let bare = pe::PEFile::parse(pe::ImageDef::new_dll(pe::ImageFileMachine::Amd64).write()?)?;
    io::println("{} {}", bare.debug_entries()?.len(), bare.codeview()?);"#,
    );
    assert_eq!(
        printed,
        "1 DebugType::CodeView 2\ntrue false\ntrue\n\
         fixture.pdb 7 00112233-4455-6677-8899-AABBCCDDEEFF\nfixture.pdb true\n\
         DebugType::Repro\n0 None\n"
    );
}

#[test]
fn a_pe_files_tls_and_load_config_are_read() {
    let printed = with_fixture(
        r#"    let base = file.to_image_def().image_base();
    let tls = file.tls()?.unwrap();
    io::println("{} {}", tls.start_address_of_raw_data - base, tls.end_address_of_raw_data - base);
    io::println("{} {} {}", tls.address_of_index - base, tls.address_of_callbacks - base, tls.size_of_zero_fill);
    let again = file.to_image_def().tls()?.unwrap();
    io::println("{}", again.address_of_index == tls.address_of_index);
    let config = file.load_config()?.unwrap();
    io::println("{} {} {}", config.size, config.security_cookie - base, config.guard_cf_function_count);
    io::println("{} {}", config.guard_flags, config.guard_cf_stride());
    let text = file.section(".text").unwrap().row.virtual_address;
    let guarded = file.guard_cf_functions()?;
    io::println("{} {}", guarded.len(), guarded[0] == text && guarded[1] == text + 16);
    io::println("{}", file.se_handlers()?);
    let bare = pe::PEFile::parse(pe::ImageDef::new_dll(pe::ImageFileMachine::Amd64).write()?)?;
    io::println("{} {} {}", bare.tls()?, bare.load_config()?, bare.guard_cf_functions()?);"#,
    );
    assert_eq!(
        printed,
        "4096 4112\n8192 0 64\ntrue\n256 12288 2\n256 4\n2 true\n[]\nNone None []\n"
    );
}

#[test]
fn a_pe_files_unwind_information_gives_its_functions() {
    let printed = with_fixture(
        r#"    let text = file.section(".text").unwrap().row.virtual_address;
    let functions = file.x64_functions()?;
    io::println("{}", functions.len());
    for pair in functions {
        io::println("{} {}", pair.0.begin_address - text, pair.1.begin_address - text);
    }
    let fragment = functions[1].1;
    let root = file.unwind_root(fragment);
    io::println("{} {}", root.begin_address - text, root.end_address - text);
    let info = file.unwind_info(root.unwind_infomation)?.unwrap();
    io::println("{} {} {} {}", info.version, info.prolog_size, info.frame_register, info.codes);
    io::println("{} {}", info.exception_handler, info.chained.is_none());
    let chained = file.unwind_info(fragment.unwind_infomation)?.unwrap();
    io::println("{} {}", chained.flags, chained.chained.unwrap().begin_address == root.begin_address);
    io::println("{}", file.unwind_info(0x7fff0000)?);
    match file.exceptions()?.unwrap() {
        pe::ExceptionHandlerDataDirectory::X64(table) => io::println("{}", table.0.len()),
        _ => io::println("not x64"),
    }"#,
    );
    assert_eq!(
        printed,
        "2\n0 0\n0 16\n0 16\n1 4 5 [29188]\nNone true\n4 true\nNone\n2\n"
    );
}

#[test]
fn a_pe_files_coff_symbols_and_forwarders_are_read() {
    let printed = with_fixture(
        r#"    let symbols = file.coff_symbols()?;
    for symbol in symbols {
        io::println("{} {} {} {}", symbol.name, symbol.value, symbol.section_number, symbol.is_function());
    }
    let text = file.section(".text").unwrap().row;
    io::println("{}", file.coff_symbol_rva(symbols[0]).unwrap() - text.virtual_address);
    io::println("{}", file.section_name(text));
    let tail = file.data_at_rva(text.virtual_address + 30).unwrap();
    io::println("{} {}", tail.slice(0, 3)?, tail.len() == text.size_of_raw_data - 30);
    io::println("{}", file.data_at_rva(0x7fff0000));

    let exports = re::AnyImage::load(image)?.exports()?;
    for export in exports {
        match export.location {
            re::ExportLocation::Address(_) => io::println("{} {} at an address", export.name, export.ordinal),
            re::ExportLocation::Forwarder(target) => io::println("{} {} -> {}", export.name, export.ordinal, target),
        }
    }"#,
    );
    assert_eq!(
        printed,
        "entry 16 1 true\na_rather_long_symbol_name 8 2 false\n16\n.text\n\
         b\"\\xc3\\xc3\\x00\" true\nNone\n\
         Some(\"first\") Some(5) at an address\n\
         Some(\"second\") Some(6) -> other.second\n"
    );
}

#[test]
fn an_image_is_built_from_its_headers_up() {
    let printed = output(
        r#"use std::io;
use std::re;
use std::re::pe;
use std::re::pe::{ImageFileMachine, ImageSubsystem, SectionFlags, SectionName, FileCharacteristics};
fn main() -> Result<()> {
    let header = pe::OptionalHeader::new_pe32_plus(ImageSubsystem::WindowsCui, 0x140000000);
    io::println("{} {}", header.size(), header.try_get_data_directory(SectionName::Debug).unwrap().size);
    io::println("{}", pe::OptionalHeader::new_pe32(ImageSubsystem::Native, 0x400000).size());
    let exe = pe::ImageDef::new(ImageFileMachine::Amd64, FileCharacteristics::EXECUTABLE_IMAGE | FileCharacteristics::LARGE_ADDRESS_AWARE, header);
    io::println("{} {} {}", exe.image_base() == 0x140000000, exe.file_alignment(), exe.section_alignment());
    exe.set_file_alignment(0x400);
    exe.set_section_alignment(0x4000);
    exe.set_image_base(0x150000000);
    exe.set_subsystem(ImageSubsystem::WindowsGui);
    exe.set_dll_characteristics(pe::DllCharacteristics::NX_COMPAT | pe::DllCharacteristics::DYNAMIC_BASE);
    exe.set_size_of_stack_reserve(0x200000);
    exe.set_major_subsystem_version(6);
    exe.set_check_sum(1);
    let text = exe.next_section_rva();
    let code = SectionFlags::CNT_CODE | SectionFlags::MEM_EXECUTE | SectionFlags::MEM_READ;
    io::println("{} {}", text, exe.add_section(".text", code, b"\xc3\x90\x90") == text);
    exe.set_entry_point(text);
    io::println("{} {}", exe.data_at_rva(text + 1), exe.section_at_rva(text + 1).unwrap().name);
    io::println("{} {}", exe.section_at_rva(0x7fff0000).is_none(), exe.has_overlapping_sections());
    exe.set_data_directory(SectionName::Debug, text, 3);
    io::println("{}", exe.data_directory(SectionName::Debug).unwrap().virtual_address == text);
    exe.set_data_directory(SectionName::Debug, 0, 0);
    exe.add_export_table("made.dll", 3, [
        pe::ExportDef::rva("start", text),
        pe::ExportDef::forwarder("other", "kernel32.Sleep"),
    ])?;
    let image = exe.write()?;

    let file = pe::PEFile::parse(image)?;
    let fields = match file.optional_header.unwrap().windows_specific_fields {
        pe::OptionalHeaderWindowsSpecific::PE32Plus(fields) => fields,
        _ => return Err("not PE32+"),
    };
    io::println("{} {} {}", fields.file_alignment, fields.section_alignment, fields.image_base == 0x150000000);
    io::println("{} {} {}", fields.subsystem, fields.size_of_stack_reserve, fields.major_subsystem_version);
    io::println("{}", pe::dll_characteristics_names(fields.dll_characteristics));
    io::println("{} {}", fields.check_sum != 1, fields.check_sum == file.checksum());
    io::println("{}", pe::checksum(image, file.dos_header.e_lfanew + 88) == fields.check_sum);
    let exports = re::AnyImage::load(image)?.exports()?;
    io::println("{} {} {}", exports.len(), exports[0].ordinal, exports[1].location);

    // The headers as they stand, then fixed by hand.
    let dll = pe::ImageDef::new_dll(ImageFileMachine::I386);
    dll.add_section(".text", code, b"\xc3");
    let unfixed = dll.write_no_fix()?;
    dll.fix_headers()?;
    let fixed = dll.write_no_fix()?;
    io::println("{} {}", unfixed == fixed, fixed == dll.write()?);

    let forwarded = pe::forward_all_exports(exports, "real");
    io::println("{} {}", forwarded.0, forwarded.1[1].target);
    let proxy = pe::ImageDef::new_dll(ImageFileMachine::Amd64);
    proxy.add_export_table("made.dll", forwarded.0, forwarded.1)?;
    io::println("{}", re::AnyImage::load(proxy.write()?)?.exports()?[0].location);

    io::println("{} {}", ImageFileMachine::Amd64.is_64_bit(), ImageFileMachine::I386.is_64_bit());
    io::println("{} {}", ImageFileMachine::Amd64.to_u16(), ImageFileMachine::from_u16(0x14c));
    io::println("{} {}", ImageFileMachine::from_elf(re::elf::ElfMachine::AArch64), ImageFileMachine::from_elf(re::elf::ElfMachine::RiscV));
    io::println("{} {} {}", pe::BaseRelocationType::from_u8(10)?, pe::BaseRelocationType::from_u8(10)?.to_u8(), pe::BaseRelocationType::from_u8(200).is_err());
    io::println("{} {}", pe::CertificateType::from_u16(2), pe::CertificateType::from_u16(2).to_u16());
    io::println("{} {}", pe::CertificateRevision::from_u16(0x200), pe::CertificateRevision::from_u16(0x200).to_u16());
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "240 0\n224\ntrue 512 8192\n16384 true\nSome(b\"\\x90\\x90\") .text\ntrue false\ntrue\n\
         1024 16384 true\nImageSubsystem::WindowsGui 2097152 6\n[\"DYNAMIC_BASE\", \"NX_COMPAT\"]\n\
         true true\ntrue\n2 Some(3) ExportLocation::Forwarder(\"kernel32.Sleep\")\n\
         false true\n3 ExportTarget::Forwarder(\"real.other\")\n\
         ExportLocation::Forwarder(\"real.start\")\n\
         true false\n34404 ImageFileMachine::I386\n\
         Some(ImageFileMachine::Arm64) None\n\
         BaseRelocationType::Dir64 10 true\n\
         CertificateType::PkcsSignedData 2\nCertificateRevision::Revision2_0 512\n"
    );
}

#[test]
fn a_flags_parameter_takes_one_flag_as_it_takes_several() {
    let printed = output(
        r#"use std::io;
use std::re::pe;
use std::re::pe::{FileCharacteristics, ImageFileMachine, ImageSubsystem, SectionFlags};
fn main() -> Result<()> {
    let dll = pe::ImageDef::new_dll(ImageFileMachine::Amd64);
    dll.add_section(".one", SectionFlags::MEM_READ, b"\x01");
    dll.add_section(".two", SectionFlags::MEM_READ | SectionFlags::MEM_WRITE, b"\x02");
    dll.set_dll_characteristics(pe::DllCharacteristics::NX_COMPAT);
    io::println("{}", pe::section_flags_names(dll.section(".one").unwrap().characteristics));
    io::println("{}", pe::section_flags_names(SectionFlags::MEM_EXECUTE));
    let header = pe::OptionalHeader::new_pe32_plus(ImageSubsystem::WindowsCui, 0x140000000);
    let exe = pe::ImageDef::new(ImageFileMachine::Amd64, FileCharacteristics::EXECUTABLE_IMAGE, header);
    io::println("{}", pe::file_characteristics_names(exe.coff_header.characteristics));
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "[\"MEM_READ\"]\n[\"MEM_EXECUTE\"]\n[\"EXECUTABLE_IMAGE\"]\n"
    );
}

#[test]
fn a_sections_data_is_edited_by_the_sections_name() {
    let printed = output(
        r#"use std::io;
use std::re::pe;
use std::re::pe::{ImageFileMachine, SectionFlags};
fn main() -> Result<()> {
    let dll = pe::ImageDef::new_dll(ImageFileMachine::Amd64);
    let data = SectionFlags::CNT_INITIALIZED_DATA | SectionFlags::MEM_READ;
    let first = dll.add_section(".data", data, b"abc");
    let second = dll.add_section(".rdata", data, b"constant");
    io::println("{}", dll.align_section_data(".data", 8)? - first);
    io::println("{}", dll.append_section_data(".data", b"appended")? - first);
    dll.replace_section_data(".rdata", b"new")?;

    // A section cannot grow into the next one, and nothing changes then.
    io::println("{}", dll.append_section_data(".data", std::bytes::zeroed(dll.section_alignment())).is_err());
    io::println("{}", dll.replace_section_data(".data", std::bytes::zeroed(dll.section_alignment() + 1)).is_err());
    io::println("{}", dll.align_section_data(".data", 3).is_err());
    io::println("{}", dll.append_section_data(".nope", b"x").is_err());
    io::println("{}", dll.section(".data").unwrap().data.len());

    let file = pe::PEFile::parse(dll.write()?)?;
    io::println("{}", file.data_at_rva(first).unwrap().slice(0, 16)?);
    io::println("{} {}", file.section(".rdata").unwrap().row.virtual_address == second, file.section(".rdata").unwrap().row.virtual_size);
    io::println("{}", file.data_at_rva(second).unwrap().slice(0, 3)?);
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "8\n8\ntrue\ntrue\ntrue\ntrue\n16\n\
         b\"abc\\x00\\x00\\x00\\x00\\x00appended\"\ntrue 3\nb\"new\"\n"
    );
}

#[test]
fn an_images_checksum_is_located_verified_and_updated() {
    let printed = output(
        r#"use std::io;
use std::re::pe;
use std::re::pe::{ImageFileMachine, SectionFlags};
fn main() -> Result<()> {
    let dll = pe::ImageDef::new_dll(ImageFileMachine::Amd64);
    dll.add_section(".data", SectionFlags::CNT_INITIALIZED_DATA | SectionFlags::MEM_READ, b"an odd number of bytes!");
    let image = dll.write()?;

    let unset = pe::PEFile::parse(image)?;
    let offset = pe::checksum_offset(image)?;
    io::println("{} {}", offset == dll.checksum_offset(), unset.checksum_offset() == Some(offset));
    let before = pe::verify_checksum(image)?;
    io::println("{} {} {}", before.stored, before.computed == unset.checksum(), before.is_valid());

    // The bytes are changed in place.
    let written = pe::update_checksum(image)?;
    io::println("{} {}", written == before.computed, image[offset] == written & 0xff);
    let after = pe::verify_checksum(image)?;
    io::println("{} {}", after.is_valid(), after.stored == written);
    let file = pe::PEFile::parse(image)?;
    let check = file.verify_checksum()?;
    io::println("{} {}", check.is_valid(), check.computed == pe::checksum(image, offset));

    io::println("{} {}", pe::checksum_offset(b"MZ").is_err(), pe::update_checksum(b"not an image").is_err());
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "true true\n0 true false\ntrue true\ntrue true\ntrue true\ntrue true\n"
    );
}

const TLS_CALLBACKS_AT: u32 = 0x40;
const RESOURCE_PAYLOAD_AT: u32 = 0xc0;
const RESOURCE_VERSION_AT: u32 = 0xd0;

/// One `IMAGE_RESOURCE_DIRECTORY` header: no flags, a time stamp, version
/// 4.0, and the counts of its named and numbered entries.
fn resource_directory_header(named: u16, numbered: u16) -> Vec<u8> {
    let mut header = vec![0u8; 4];
    header.extend(0x1234u32.to_le_bytes());
    header.extend(4u16.to_le_bytes());
    header.extend(0u16.to_le_bytes());
    header.extend(named.to_le_bytes());
    header.extend(numbered.to_le_bytes());
    header
}

/// The bytes of a resource directory at `resource_rva`: the standard
/// `RCDATA` type holding a resource named `PAYLOAD` in language 1033, and
/// the standard `VERSION` type holding resource 1 in the neutral language.
fn resource_section(resource_rva: u32) -> Vec<u8> {
    const SUBDIRECTORY: u32 = 0x8000_0000;
    let entry = |key: u32, target: u32| [key.to_le_bytes(), target.to_le_bytes()].concat();
    let mut blob = vec![0u8; 0xe0];
    // Root: types 10 (RCDATA) and 16 (VERSION).
    put(&mut blob, 0x00, &resource_directory_header(0, 2));
    put(&mut blob, 0x10, &entry(10, SUBDIRECTORY | 0x20));
    put(&mut blob, 0x18, &entry(16, SUBDIRECTORY | 0x38));
    // RCDATA: one resource, named by the string at 0xa0.
    put(&mut blob, 0x20, &resource_directory_header(1, 0));
    put(
        &mut blob,
        0x30,
        &entry(SUBDIRECTORY | 0xa0, SUBDIRECTORY | 0x50),
    );
    // VERSION: resource 1.
    put(&mut blob, 0x38, &resource_directory_header(0, 1));
    put(&mut blob, 0x48, &entry(1, SUBDIRECTORY | 0x68));
    // The languages of the two, leading to their data entries.
    put(&mut blob, 0x50, &resource_directory_header(0, 1));
    put(&mut blob, 0x60, &entry(1033, 0x80));
    put(&mut blob, 0x68, &resource_directory_header(0, 1));
    put(&mut blob, 0x78, &entry(0, 0x90));
    // IMAGE_RESOURCE_DATA_ENTRY: RVA, size, code page, reserved.
    let payload = b"hello resources";
    let data_entry = |at: u32, size: usize, code_page: u32| {
        [
            (resource_rva + at).to_le_bytes(),
            (size as u32).to_le_bytes(),
            code_page.to_le_bytes(),
        ]
        .concat()
    };
    put(
        &mut blob,
        0x80,
        &data_entry(RESOURCE_PAYLOAD_AT, payload.len(), 1252),
    );
    put(&mut blob, 0x90, &data_entry(RESOURCE_VERSION_AT, 4, 0));
    // The name: a length in UTF-16 units, then the units.
    let name: Vec<u16> = "PAYLOAD".encode_utf16().collect();
    put(&mut blob, 0xa0, &(name.len() as u16).to_le_bytes());
    for (index, unit) in name.iter().enumerate() {
        put(&mut blob, 0xa2 + index * 2, &unit.to_le_bytes());
    }
    put(&mut blob, RESOURCE_PAYLOAD_AT as usize, payload);
    put(&mut blob, RESOURCE_VERSION_AT as usize, &[1, 2, 3, 4]);
    blob
}

/// An x64 DLL with a TLS directory whose callback array names two
/// functions, and a resource directory (see [`resource_section`]).
fn tls_and_resource_fixture() -> Vec<u8> {
    let mut def = PEImageDef::new_dll(ImageFileMachine::Amd64);
    let base = def.optional_header.windows_specific_fields.image_base();
    let code = SectionFlags::CNT_CODE | SectionFlags::MEM_EXECUTE | SectionFlags::MEM_READ;
    let data = SectionFlags::CNT_INITIALIZED_DATA | SectionFlags::MEM_READ;
    let text = def.next_section_rva();
    def.new_section(".text", code).data = vec![0xc3; 0x20];
    let rdata = def.next_section_rva();

    // IMAGE_TLS_DIRECTORY64, whose fourth field is the callback array's
    // address; then the array, ended by a null pointer.
    let mut blob = vec![0u8; 0x60];
    put(
        &mut blob,
        24,
        &(base + u64::from(rdata + TLS_CALLBACKS_AT)).to_le_bytes(),
    );
    for (slot, callback) in [text, text + 0x10].into_iter().enumerate() {
        put(
            &mut blob,
            TLS_CALLBACKS_AT as usize + slot * 8,
            &(base + u64::from(callback)).to_le_bytes(),
        );
    }
    def.new_section(".rdata", data).data = blob;
    let rsrc = def.next_section_rva();
    let resources = resource_section(rsrc);
    let resources_size = resources.len() as u32;
    def.new_section(".rsrc", data).data = resources;

    let directories = &mut def.optional_header.data_directories;
    for (name, virtual_address, size) in [
        (SectionName::TlsTable, rdata, 40),
        (SectionName::ResourceTable, rsrc, resources_size),
    ] {
        directories.set_directory(
            name,
            ImageDataDirectory {
                virtual_address,
                size,
            },
        );
    }
    def.write_file().unwrap()
}

/// Runs `body` as [`with_fixture`] does, over [`tls_and_resource_fixture`].
fn with_tls_and_resources(body: &str) -> String {
    output(&format!(
        "use std::io;\nuse std::re;\nuse std::re::pe;\n\
         fn main() -> Result<()> {{\n    let image = {};\n    let file = pe::PEFile::parse(image)?;\n\
         {body}\n    Ok(())\n}}",
        bytes_literal(&tls_and_resource_fixture())
    ))
}

#[test]
fn a_pe_files_tls_callbacks_are_read_from_their_array() {
    let printed = with_tls_and_resources(
        r#"    let base = file.to_image_def().image_base();
    let text = file.section(".text").unwrap().row.virtual_address;
    let rvas = file.tls_callback_rvas()?;
    io::println("{} {}", rvas.len(), rvas[0] == text && rvas[1] == text + 16);
    let vas = file.tls_callback_vas()?;
    io::println("{}", vas[0] == base + rvas[0] && vas[1] == base + rvas[1]);

    // The same walk over memory the script reads itself.
    let tls = file.tls()?.unwrap();
    let asked = std::cell::Cell::new(0);
    let walked = tls.callbacks(true, |virtual_address: u64| -> Option<u64> {
        asked.set(asked.get() + 1);
        let data = file.data_at_rva((virtual_address - base) as u32)?;
        Some(data.read_u64_le(0))
    });
    io::println("{} {}", walked == vas, asked.get());
    io::println("{}", tls.callbacks(true, |virtual_address: u64| -> Option<u64> { None }));

    let bare = pe::PEFile::parse(pe::ImageDef::new_dll(pe::ImageFileMachine::Amd64).write()?)?;
    io::println("{} {}", bare.tls_callback_vas()?, bare.tls_callback_rvas()?);"#,
    );
    assert_eq!(printed, "2 true\ntrue\ntrue 3\n[]\n[] []\n");
}

#[test]
fn a_pe_files_resources_are_read_as_a_tree() {
    let printed = with_tls_and_resources(
        r#"    let tree = file.resource_tree()?.unwrap();
    io::println("{} {} {}", tree.time_date_stamp, tree.major_version, tree.entries.len());
    for leaf in tree.leaves() {
        let kind = leaf.resource_type().unwrap();
        io::println("{} {} {} {} {}", pe::resource_type_name(kind.as_id().unwrap()), leaf.name().unwrap().to_text(), leaf.language().unwrap().to_text(), leaf.data.size, leaf.data.code_page);
        io::println("  {}", file.resource_data(leaf.data));
    }

    // Down the tree by hand: type, then name, then language.
    let rcdata = tree.find_id(pe::ResourceType::RCDATA).unwrap().as_directory().unwrap();
    let named = rcdata.entries[0];
    io::println("{} {} {}", named.id, named.id.as_name(), named.id.as_id());
    let payload = rcdata.find_name("PAYLOAD").unwrap().as_directory().unwrap();
    let english = payload.find(pe::ResourceId::Id(1033)).unwrap();
    io::println("{} {}", english.as_directory().is_none(), english.as_data().unwrap().size);
    io::println("{} {}", tree.find_id(pe::ResourceType::ICON), rcdata.find_name("payload"));
    io::println("{} {}", pe::ResourceType::VERSION, pe::resource_type_name(pe::ResourceType::MANIFEST));
    io::println("{}", pe::resource_type_name(4000));

    // The directory read on its own, and the tree of its bytes.
    let directory = file.resources()?.unwrap();
    let rsrc = file.section(".rsrc").unwrap().row.virtual_address;
    io::println("{} {}", directory.virtual_address() == rsrc, directory.bytes().len());
    let again = pe::read_resource_tree(directory.bytes())?;
    io::println("{}", again.leaves().len() == directory.tree()?.leaves().len());
    io::println("{}", directory.data(again.leaves()[1].data));
    io::println("{}", pe::read_resource_tree(b"\x00\x00").is_err());

    let bare = pe::PEFile::parse(pe::ImageDef::new_dll(pe::ImageFileMachine::Amd64).write()?)?;
    io::println("{}", bare.resource_tree()?);"#,
    );
    assert_eq!(
        printed,
        "4660 4 2\n\
         Some(\"RT_RCDATA\") PAYLOAD 1033 15 1252\n  Some(b\"hello resources\")\n\
         Some(\"RT_VERSION\") 1 0 4 0\n  Some(b\"\\x01\\x02\\x03\\x04\")\n\
         ResourceId::Name(\"PAYLOAD\") Some(\"PAYLOAD\") None\n\
         true 15\nNone None\nVERSION Some(\"RT_MANIFEST\")\nNone\n\
         true 224\ntrue\nSome(b\"\\x01\\x02\\x03\\x04\")\ntrue\nNone\n"
    );
}

#[test]
fn a_pe_files_coff_string_table_gives_its_strings_by_offset() {
    let printed = with_fixture(
        r#"    let strings = file.coff_string_table();
    io::println("{}", strings.entries());
    io::println("{} {} {}", strings.get(4), strings.get(6), strings.get(4000));
    let bare = pe::PEFile::parse(pe::ImageDef::new_dll(pe::ImageFileMachine::Amd64).write()?)?;
    io::println("{}", bare.coff_string_table().entries());"#,
    );
    assert_eq!(
        printed,
        "[(4, \"a_rather_long_symbol_name\")]\n\
         Some(\"a_rather_long_symbol_name\") Some(\"rather_long_symbol_name\") None\n[]\n"
    );
}
