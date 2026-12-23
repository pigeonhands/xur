//! `std::re::AnyImage`: a PE or ELF file read by virtual address, as it
//! would be once a loader mapped it.

use pewter::elf::{ElfFile, SectionFlags, SectionType};
use pewter::image::{
    AnyImage, ElfImage, Export, LoadedImage, PeImage, ProxyConfig, SectionPermissions,
};
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{Context, OneOf, RunResult, RuntimeError, TypeDesc, Value, one_of};

use crate::enum_arg::named_value;

use crate::re::native::{borrow_from, bytes_sig, keep_alive_of, open_bytes, open_path, path_sig};

/// What a section added with `AnyImage.add_section` may be used for, as
/// scripts see it.
#[derive(Clone, Copy, PartialEq, Eq, facet::Facet)]
#[repr(u8)]
#[expect(
    clippy::enum_variant_names,
    reason = "the names pewter gives the three"
)]
pub enum ScriptSectionPermissions {
    /// Read-only data.
    ReadOnly,
    /// Readable, writable data.
    ReadWrite,
    /// Readable, executable code.
    ReadExecute,
}

one_of! {
    /// The permissions `add_section` gives a section: a
    /// `SectionPermissions`, or one of [`SECTION_PERMISSION_NAMES`] as a
    /// string.
    enum SectionPermissionsArg {
        Permissions(ScriptSectionPermissions),
        Name(String),
    }
}

/// The strings `add_section` takes for a section's permissions.
const SECTION_PERMISSION_NAMES: [(&str, SectionPermissions); 9] = [
    ("ro", SectionPermissions::ReadOnly),
    ("rw", SectionPermissions::ReadWrite),
    ("rx", SectionPermissions::ReadExecute),
    ("r", SectionPermissions::ReadOnly),
    ("read", SectionPermissions::ReadOnly),
    ("readonly", SectionPermissions::ReadOnly),
    ("readwrite", SectionPermissions::ReadWrite),
    ("code", SectionPermissions::ReadExecute),
    ("readexecute", SectionPermissions::ReadExecute),
];

/// The permissions `perms` asks for; a name is matched in any case.
fn section_permissions(perms: SectionPermissionsArg) -> Result<SectionPermissions, String> {
    match perms {
        SectionPermissionsArg::Permissions(ScriptSectionPermissions::ReadOnly) => {
            Ok(SectionPermissions::ReadOnly)
        }
        SectionPermissionsArg::Permissions(ScriptSectionPermissions::ReadWrite) => {
            Ok(SectionPermissions::ReadWrite)
        }
        SectionPermissionsArg::Permissions(ScriptSectionPermissions::ReadExecute) => {
            Ok(SectionPermissions::ReadExecute)
        }
        SectionPermissionsArg::Name(name) => named_value(
            "section permissions",
            &name.to_ascii_lowercase(),
            &SECTION_PERMISSION_NAMES,
        )
        .map_err(|error| error.message().to_owned()),
    }
}

/// The `AnyImage` behind a receiver value, for a method that reads it.
fn image<R>(value: &Value, f: impl FnOnce(&AnyImage<'static>) -> R) -> RunResult<R> {
    match value {
        Value::Native(object) => object
            .with(f)
            .ok_or_else(|| RuntimeError::new("expected an `AnyImage`")),
        _ => Err(RuntimeError::new("expected an `AnyImage`")),
    }
}

fn format(image: &AnyImage<'_>) -> &'static str {
    match image {
        AnyImage::Pe(_) => "pe",
        AnyImage::Elf(_) => "elf",
    }
}

/// The most pointer slots `pointer_slots` lists: 128 MiB of 64-bit slots.
const MAX_POINTER_SLOTS: u64 = 1 << 24;

/// The ELF image inside `image`, to change it.
fn elf_mut<'image>(
    image: &'image mut AnyImage<'static>,
) -> Result<&'image mut ElfImage<'static>, String> {
    image
        .as_elf_mut()
        .ok_or_else(|| "the image is not an ELF file".to_owned())
}

/// Methods of the types the shape walk registers.
pub(super) fn register_type_methods(re: &mut ModuleBuilder<'_>) {
    re.ty_existing::<Export>()
        // A PE forwarder string for the same symbol in `module`:
        // `module.Name`, or `module.#N` for an export by ordinal only.
        .named_method(
            "forwarder_in",
            &["module"],
            |export: &Export, module: String| export.forwarder_in(&module),
        );
}

pub(super) fn register(re: &mut ModuleBuilder<'_>) {
    re.ty_named::<ScriptSectionPermissions>("SectionPermissions");
    re.ty_borrowing::<AnyImage<'static>>("AnyImage")
        .raw_function_sig(
            "load",
            bytes_sig::<AnyImage<'static>>("data"),
            |cx, args| open_bytes(cx, args, AnyImage::load),
        )
        .raw_function_sig("open", path_sig::<AnyImage<'static>>(), |cx, args| {
            open_path(cx, args, AnyImage::load)
        })
        .method("format", |i: &AnyImage<'static>| format(i).to_owned())
        .method("is_64", |i: &AnyImage<'static>| i.is_64())
        .method("pointer_size", |i: &AnyImage<'static>| i.pointer_size())
        .method("machine", |i: &AnyImage<'static>| i.machine())
        .method("image_base", |i: &AnyImage<'static>| {
            i.as_pe().map(PeImage::image_base)
        })
        .named_method(
            "bytes",
            &["vaddr", "len"],
            |i: &AnyImage<'static>, vaddr: u64, len: usize| i.bytes(vaddr, len).map(<[u8]>::to_vec),
        )
        .named_method("u8", &["vaddr"], |i: &AnyImage<'static>, vaddr: u64| {
            i.u8(vaddr)
        })
        .named_method("u32", &["vaddr"], |i: &AnyImage<'static>, vaddr: u64| {
            i.u32(vaddr)
        })
        .named_method(
            "pointer",
            &["vaddr"],
            |i: &AnyImage<'static>, vaddr: u64| i.pointer(vaddr),
        )
        .named_method(
            "pointer_at",
            &["base", "index"],
            |i: &AnyImage<'static>, base: u64, index: u64| i.pointer_at(base, index),
        )
        .named_method(
            "pointers",
            &["vaddr", "count"],
            |i: &AnyImage<'static>, vaddr: u64, count: u64| i.pointers(vaddr, count),
        )
        .named_method("c_str", &["vaddr"], |i: &AnyImage<'static>, vaddr: u64| {
            i.c_str(vaddr)
        })
        .named_method(
            "is_mapped",
            &["vaddr"],
            |i: &AnyImage<'static>, vaddr: u64| i.is_mapped(vaddr),
        )
        .method("data_segments", |i: &AnyImage<'static>| i.data_segments())
        .method("exports", |i: &AnyImage<'static>| {
            i.exports().map_err(crate::error_text)
        })
        // --- edit -> write flow (format-neutral, mutates in place) ---
        .named_method_mut(
            "add_section",
            &["name", "data", "perms"],
            |i: &mut AnyImage<'static>,
             name: String,
             data: Vec<u8>,
             perms: OneOf<SectionPermissionsArg>| {
                let perms = section_permissions(perms.0)?;
                i.add_section(&name, &data, perms)
                    .map_err(crate::error_text)
            },
        )
        .named_method_mut(
            "write_at_vaddr",
            &["vaddr", "data"],
            |i: &mut AnyImage<'static>, vaddr: u64, data: Vec<u8>| {
                i.write_at_vaddr(vaddr, &data).map_err(crate::error_text)
            },
        )
        .method_mut("write", |i: &mut AnyImage<'static>| {
            i.write_file().map_err(crate::error_text)
        })
        // The virtual addresses of the pointer-sized slots from `start` up
        // to `end`, such as one of `data_segments`.
        .named_method(
            "pointer_slots",
            &["start", "end"],
            |i: &AnyImage<'static>, start: u64, end: u64| -> Result<Vec<u64>, String> {
                let count = end.saturating_sub(start) / i.pointer_size();
                if count > MAX_POINTER_SLOTS {
                    return Err(format!(
                        "{count} pointer slots are more than the {MAX_POINTER_SLOTS} that can be listed"
                    ));
                }
                Ok(i.pointer_slots((start, end)).collect())
            },
        )
        // A proxy library of this image's format: it forwards the image's
        // exports to `forward_to` and makes the loader load `payload`.
        .named_method(
            "forwarding_proxy",
            &[
                "module_name",
                "forward_to",
                "payload",
                "payload_symbol",
                "reexport",
            ],
            |i: &AnyImage<'static>,
             module_name: String,
             forward_to: String,
             payload: String,
             payload_symbol: String,
             reexport: bool| {
                i.forwarding_proxy(&ProxyConfig {
                    module_name: &module_name,
                    forward_to: &forward_to,
                    payload: &payload,
                    payload_symbol: &payload_symbol,
                    reexport,
                })
                .map_err(crate::error_text)
            },
        )
        // ELF only: a section of any type and flags; returns its virtual
        // address (0 for one that is not loaded).
        .named_method_mut(
            "add_raw_section",
            &["name", "section_type", "flags", "data"],
            |i: &mut AnyImage<'static>,
             name: String,
             section_type: SectionType,
             flags: u64,
             data: Vec<u8>|
             -> Result<u64, String> {
                elf_mut(i)?
                    .add_raw_section(
                        &name,
                        section_type,
                        SectionFlags::from_bits_retain(flags),
                        data,
                    )
                    .map_err(crate::error_text)
            },
        )
        // ELF only: one more library for the loader to load with this one.
        .named_method_mut(
            "add_needed",
            &["soname"],
            |i: &mut AnyImage<'static>, soname: String| -> Result<(), String> {
                elf_mut(i)?.add_needed(&soname).map_err(crate::error_text)
            },
        )
        // The owned PE image definition; no borrow of the file's bytes.
        .method("as_pe", |i: &AnyImage<'static>| {
            i.as_pe().map(|pe| pe.file().clone())
        })
        // The ELF inside, sharing this image's bytes.
        .raw_method_sig(
            "as_elf",
            RawSig::new().returns(TypeDesc::of::<Option<ElfFile<'static>>>()),
            |cx, args| {
                let [this, ..] = args else {
                    return Err(RuntimeError::new("`as_elf` takes no arguments"));
                };
                let Some(elf) = image(this, |i| i.as_elf().map(|e| e.elf().clone()))? else {
                    return Ok(none(cx));
                };
                let value = borrow_from(cx, elf, keep_alive_of(this)?)?;
                Ok(some(cx, value))
            },
        );
}

fn none(cx: &dyn Context) -> Value {
    Value::adt(cx.lang().none, Vec::new())
}

fn some(cx: &dyn Context, value: Value) -> Value {
    Value::adt(cx.lang().some, vec![value])
}
