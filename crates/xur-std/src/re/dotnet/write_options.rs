//! A script-built set of options for writing a module: the plain writer
//! tricks (unsorted tables, decoy and shadow streams, shrunk data
//! directories), token preservation, validation and a standalone PDB. The
//! options are collected in call order and turned into a `WriterOptions` when
//! the module is written.

use std::sync::{Arc, Mutex};

use facet::Facet;
use hao::dotnet::{ShadowHeapKind, WriterOptions};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OptionalArg, lock};

use super::types::{DotnetModule, DotnetWriteOutput};
use crate::error_text;

/// One writer option, as the script added it.
#[derive(Clone)]
enum WriteStep {
    Preserve,
    UnsortedTables,
    DecoyStream,
    ShadowHeap(Option<ShadowHeapKind>),
    ShrinkDataDirectories,
    Validation(bool),
    EmitPdb(String),
}

/// A set of writer options, built up by chaining methods. Cloning the handle
/// shares the same list, so a chain
/// (`write_options().preserve().unsorted_tables()`) adds to one set.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetWriteOptions(Arc<Mutex<Vec<WriteStep>>>);

impl DotnetWriteOptions {
    fn new() -> Self {
        DotnetWriteOptions(Arc::new(Mutex::new(Vec::new())))
    }

    fn push(&self, step: WriteStep) -> DotnetWriteOptions {
        lock(&self.0).push(step);
        self.clone()
    }

    /// Fold the collected options into a `WriterOptions`, in call order.
    pub(super) fn to_writer_options(&self) -> WriterOptions<'_> {
        let mut options = WriterOptions::default();
        for step in lock(&self.0).iter() {
            options = match step {
                WriteStep::Preserve => options.preserve(),
                WriteStep::UnsortedTables => options.with_unsorted_tables(),
                WriteStep::DecoyStream => options.with_decoy_stream(),
                WriteStep::ShadowHeap(None) => options.with_shadow_heap(),
                WriteStep::ShadowHeap(Some(heap)) => options.with_shadow_heap_for(*heap),
                WriteStep::ShrinkDataDirectories => options.with_shrink_data_directories(),
                WriteStep::Validation(enabled) => options.with_validation(*enabled),
                WriteStep::EmitPdb(path) => options.emit_pdb(path.clone()),
            };
        }
        options
    }
}

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    dotnet.ty::<ShadowHeapKind>();

    // A fresh, empty set of writer options.
    dotnet.function("write_options", DotnetWriteOptions::new);

    dotnet
        .ty_named::<DotnetWriteOptions>("WriteOptions")
        // Keep each type/method/field token across the write where the model
        // still allows it (the writer falls back to a rebuild otherwise), and
        // carry through any metadata stream the reader doesn't model.
        .method("preserve", |o: &DotnetWriteOptions| {
            o.push(WriteStep::Preserve)
        })
        // Write the metadata tables unsorted, which a strict parser rejects.
        .method("unsorted_tables", |o: &DotnetWriteOptions| {
            o.push(WriteStep::UnsortedTables)
        })
        // Add a decoy metadata stream a last-wins parser binds instead of the
        // real one.
        .method("decoy_stream", |o: &DotnetWriteOptions| {
            o.push(WriteStep::DecoyStream)
        })
        // Shadow a heap with a duplicate, same-named decoy stream: the CLR
        // binds the real heap (first of its name), a last-wins parser the
        // decoy. With no `heap` the `#Strings` heap is shadowed.
        .named_method(
            "shadow_heap",
            &["heap"],
            |o: &DotnetWriteOptions, heap: OptionalArg<ShadowHeapKind>| {
                o.push(WriteStep::ShadowHeap(heap.0))
            },
        )
        // Shrink the PE data-directory count so the CLR-header directory drops
        // out, forcing a parser to scan for the metadata root.
        .method("shrink_data_directories", |o: &DotnetWriteOptions| {
            o.push(WriteStep::ShrinkDataDirectories)
        })
        // Force the structural metadata validation on or off (it otherwise runs
        // only when a trick is enabled); pass `false` to write deliberately
        // malformed metadata as-is.
        .named_method(
            "validation",
            &["enabled"],
            |o: &DotnetWriteOptions, enabled: bool| o.push(WriteStep::Validation(enabled)),
        )
        // Also emit a standalone Portable PDB at `path`, carrying the debug
        // info the method bodies hold. `write_with_options` returns it.
        .named_method(
            "emit_pdb",
            &["path"],
            |o: &DotnetWriteOptions, path: String| o.push(WriteStep::EmitPdb(path)),
        );

    // Write the module with these options, returning the PE image bytes and,
    // when `emit_pdb` was set and some method carried debug info, the PDB.
    dotnet.ty_existing::<DotnetModule>().named_method(
        "write_with_options",
        &["options"],
        |m: &DotnetModule, options: DotnetWriteOptions| -> Result<DotnetWriteOutput, String> {
            lock(&m.0)
                .write_with_debug(options.to_writer_options())
                .map(DotnetWriteOutput)
                .map_err(error_text)
        },
    );
}
