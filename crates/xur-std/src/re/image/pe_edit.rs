//! Changing a PE image after it is laid out: a section's data by the
//! section's name on `pe::ImageDef`, and the optional header's checksum,
//! which is located, verified and written in a file's bytes.

use pewter::PEFile;
use pewter::pe::checksum::{ChecksumCheck, checksum_offset, update_checksum, verify_checksum};
use pewter::pe::file::definition::{PEImageDef, pe_checksum};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{XurBytes, XurStr, lock};

use crate::error_text;

/// Methods of `pe::ImageDef` and `pe::PEFile`, and the functions of
/// `std::re::pe`, for section data and the checksum.
pub(super) fn register(pe: &mut ModuleBuilder<'_>) {
    // A file's stored checksum beside the one its bytes add up to.
    pe.ty::<ChecksumCheck>()
        // Whether the two are equal. A stored checksum of zero means the
        // image was never given one, and is not valid either.
        .method("is_valid", |check: &ChecksumCheck| check.is_valid());

    pe.ty_existing::<PEImageDef>()
        // Appends `data` to the section and returns the RVA of the
        // appended bytes. Every section keeps its RVA, so a section grows
        // only up to the one after it.
        .named_method_mut(
            "append_section_data",
            &["section_name", "data"],
            |def: &mut PEImageDef, section_name: XurStr, data: Vec<u8>| {
                def.append_section_data(&section_name, &data)
                    .map_err(error_text)
            },
        )
        // Pads the section's data with zeros to a multiple of `alignment`
        // (a power of two) and returns the RVA the next append would get.
        .named_method_mut(
            "align_section_data",
            &["section_name", "alignment"],
            |def: &mut PEImageDef, section_name: XurStr, alignment: usize| {
                def.align_section_data(&section_name, alignment)
                    .map_err(error_text)
            },
        )
        // Makes `data` the whole contents of the section; a shorter
        // replacement shrinks it.
        .named_method_mut(
            "replace_section_data",
            &["section_name", "data"],
            |def: &mut PEImageDef, section_name: XurStr, data: Vec<u8>| {
                def.replace_section_data(&section_name, &data)
                    .map_err(error_text)
            },
        )
        // The file offset the checksum field has in the written image.
        .method("checksum_offset", |def: &PEImageDef| def.checksum_offset());

    pe.ty_existing::<PEFile<'static>>()
        // The file offset of the optional header's checksum field; `none`
        // when the file has no optional header or one too short for it.
        .method("checksum_offset", |f: &PEFile<'static>| f.checksum_offset())
        // The checksum the file's bytes give, for comparing with the
        // header's `check_sum`. A file with no checksum field has every
        // byte summed.
        .method("checksum", |f: &PEFile<'static>| -> u32 {
            let bytes = f.file_bytes();
            pe_checksum(bytes, f.checksum_offset().unwrap_or(bytes.len()))
        })
        // The stored checksum and the computed one together.
        .method("verify_checksum", |f: &PEFile<'static>| {
            verify_checksum(f.file_bytes()).map_err(error_text)
        });

    // The PE checksum of `data`, skipping the 4-byte checksum field at
    // `checksum_offset`.
    pe.named_function(
        "checksum",
        &["data", "checksum_offset"],
        |data: Vec<u8>, checksum_offset: usize| pe_checksum(&data, checksum_offset),
    )
    // The file offset of the checksum field in the image `data`.
    .named_function("checksum_offset", &["data"], |data: Vec<u8>| {
        checksum_offset(&data).map_err(error_text)
    })
    // The stored checksum of the image `data` and the one its bytes give.
    .named_function("verify_checksum", &["data"], |data: Vec<u8>| {
        verify_checksum(&data).map_err(error_text)
    })
    // Writes the correct checksum into the image `data`, in place, and
    // returns it.
    .named_function("update_checksum", &["data"], |data: XurBytes| {
        update_checksum(&mut lock(&data.0)).map_err(error_text)
    });
}
