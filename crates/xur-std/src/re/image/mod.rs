//! `std::re` image parsing, backed by [pewter](https://docs.rs/pewter): the
//! `AnyImage` loaded view at `std::re`, the `pe` and `elf` submodules, and
//! every type inside them, registered by walking pewter's facet shapes.

mod any;
mod elf;
mod pe;
mod pe_build;
mod pe_edit;
mod pe_resources;
mod pe_tables;

use facet::{Facet, Shape};
use pewter::PEFile;
use pewter::elf::ElfFile;
use pewter::image::{AnyImage, ElfImage, PeImage};
use xur_runtime::Registry;
use xur_runtime::registry::ModuleBuilder;

use crate::reflect::walk;

pub(super) fn register(registry: &Registry, re: &mut ModuleBuilder<'_>) {
    any::register(re);
    pe::register(registry, &mut re.submodule("pe"));
    elf::register(&mut re.submodule("elf"));
    // The file types borrow their bytes, so they are registered above with
    // their Rust type (holding the bytes), not by the shape walk.
    let skip = [
        <PEFile<'static> as Facet>::SHAPE,
        <ElfFile<'static> as Facet>::SHAPE,
        <AnyImage<'static> as Facet>::SHAPE,
        <ElfImage<'static> as Facet>::SHAPE,
        <PeImage as Facet>::SHAPE,
    ];
    walk::register(registry, re, &roots(), submodule_of, &skip);
    // The walk has registered the types these add methods to.
    pe_tables::register_type_methods(&mut re.submodule("pe"));
    pe_resources::register_type_methods(&mut re.submodule("pe"));
    pe_build::register_type_methods(&mut re.submodule("pe"));
    elf::register_type_methods(&mut re.submodule("elf"));
    any::register_type_methods(re);
}

/// pewter's shapes to start the walk from: its roots, and types that only
/// its functions return.
fn roots() -> Vec<&'static Shape> {
    let mut roots = pewter::reflect::roots().to_vec();
    roots.extend([
        <pewter::image::Export as Facet>::SHAPE,
        <pewter::elf::Symbol<'static> as Facet>::SHAPE,
        <pewter::elf::Relocation as Facet>::SHAPE,
        <pewter::elf::DynamicEntry as Facet>::SHAPE,
        <pewter::elf::FdeRange as Facet>::SHAPE,
        <pewter::elf::SymbolType as Facet>::SHAPE,
        <pewter::elf::SymbolBinding as Facet>::SHAPE,
        <pewter::elf::SymbolVisibility as Facet>::SHAPE,
        <pewter::pe::sections::edata::ExportTableDataDirectory as Facet>::SHAPE,
        <pewter::pe::sections::idata::ImportTableDataDirectory as Facet>::SHAPE,
        <pewter::pe::sections::certificate::CertificateDataDirectory as Facet>::SHAPE,
        <pewter::pe::sections::cor20::ImageCor20Header as Facet>::SHAPE,
        <pewter::pe::sections::pdata::ExceptionHandlerDataDirectory as Facet>::SHAPE,
        <pewter::pe::sections::base_relocation::BaseRelocationDataDitectory as Facet>::SHAPE,
        <pewter::pe::sections::tls::TlsDirectory as Facet>::SHAPE,
        <pewter::pe::sections::rsrc::ResourceDataDirectory as Facet>::SHAPE,
        <pewter::pe::sections::rsrc::ResourceDirectory as Facet>::SHAPE,
        <pewter::pe::sections::rsrc::ResourceLeaf as Facet>::SHAPE,
        <pewter::pe::sections::debug::CodeViewPdb70 as Facet>::SHAPE,
        <pewter::pe::sections::debug::DebugType as Facet>::SHAPE,
        <pewter::pe::sections::load_config::LoadConfig as Facet>::SHAPE,
        <pewter::pe::sections::unwind::UnwindInfo as Facet>::SHAPE,
        <pewter::pe::symbols::CoffSymbol as Facet>::SHAPE,
        <pewter::pe::sections::edata::ExportDef as Facet>::SHAPE,
        <pewter::pe::optional_header::ImageSubsystem as Facet>::SHAPE,
        <pewter::pe::optional_header::data_directories::SectionName as Facet>::SHAPE,
    ]);
    roots
}

/// Which submodule of `std::re` a pewter type goes in (`""` for `std::re`
/// itself), or `None` if it isn't pewter's.
fn submodule_of(shape: &Shape) -> Option<&'static str> {
    let path = shape.module_path?;
    let mut segments = path.split("::");
    if segments.next() != Some("pewter") {
        return None;
    }
    Some(match segments.next() {
        Some("pe") => "pe",
        Some("elf") => "elf",
        _ => "",
    })
}
