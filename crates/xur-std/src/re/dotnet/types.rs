//! The opaque values scripts get from `std::re::dotnet`: handles on a
//! module, its entries (types, methods, fields, ...), signatures and IL.
//!
//! A host can make them too, around a module or entry it keeps itself:
//! the handles share state (hao's entries are `Arc`s, and a module is behind
//! an `Arc<Mutex<..>>`), so what a script changes through one is what the
//! host sees, and the other way round.

use std::sync::{Arc, Mutex};

use facet::Facet;
use hao::prelude::*;
use xur_runtime::lock;

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetModule(pub(crate) Arc<Mutex<hao::Module>>);

impl std::fmt::Display for DotnetModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Module({})", lock(&self.0).name())
    }
}

/// An IL emitter a script is filling in. The first field is the emitter
/// itself (`None` once finished); the second is what the wrapper keeps to
/// check a script's labels and locals before handing them to it.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetEmitter(
    pub(crate) Arc<Mutex<Option<hao::dotnet::il::Emitter>>>,
    pub(crate) Arc<EmitterNotes>,
);

/// What a [`DotnetEmitter`] tracks beside the emitter.
pub struct EmitterNotes {
    /// Tells this emitter's labels from another's.
    pub(crate) id: u64,
    /// Per label handed out, whether it has been marked.
    pub(crate) marked: Mutex<Vec<bool>>,
    /// How many locals have been declared.
    pub(crate) locals: Mutex<usize>,
}

impl DotnetEmitter {
    /// A new, empty emitter.
    pub fn new() -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        DotnetEmitter(
            Arc::new(Mutex::new(Some(hao::dotnet::il::Emitter::new()))),
            Arc::new(EmitterNotes {
                id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                marked: Mutex::new(Vec::new()),
                locals: Mutex::new(0),
            }),
        )
    }
}

impl Default for DotnetEmitter {
    fn default() -> Self {
        Self::new()
    }
}

/// A position in an emitter's code, from `Emitter.label`: branched to with
/// `branch`, and placed with `mark`.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetLabel {
    /// The emitter that handed the label out.
    pub(crate) emitter: u64,
    /// Its place in that emitter's labels.
    pub(crate) index: usize,
    pub(crate) label: hao::dotnet::il::EmitLabel,
}

impl std::fmt::Display for DotnetLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EmitLabel({})", self.index)
    }
}

impl std::fmt::Display for DotnetEmitter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Emitter")
    }
}

/// The result of writing a module with a standalone Portable PDB
/// (`module.write_pdb`): the PE image bytes and, when any method carried debug
/// info, the `.pdb` bytes. Opaque because hao's `WriteOutput` is plain data
/// hung off two accessor methods (`pe`/`pdb`), not a reflected shape.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetWriteOutput(pub(crate) hao::dotnet::WriteOutput);

impl std::fmt::Display for DotnetWriteOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pe = self.0.pe.len();
        match &self.0.pdb {
            Some(pdb) => write!(f, "WriteOutput({pe} byte PE, {} byte PDB)", pdb.len()),
            None => write!(f, "WriteOutput({pe} byte PE, no PDB)"),
        }
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetToken(pub(crate) MemberToken);

impl std::fmt::Display for DotnetToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.display_name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetTypeSig(pub(crate) TypeSig);

/// Two type signatures are equal when they name the same type, as hao's
/// signature comparer decides it: a reference and the definition it resolves
/// to are one type.
impl PartialEq for DotnetTypeSig {
    fn eq(&self, other: &Self) -> bool {
        hao::dotnet::signature::SigComparer::new().eq_type(&self.0, &other.0)
    }
}

impl std::fmt::Display for DotnetTypeSig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetMethodSig(pub(crate) MethodSig);

/// Two method signatures are equal when their calling conventions, return
/// types and parameter types are, compared as [`DotnetTypeSig`]s are.
impl PartialEq for DotnetMethodSig {
    fn eq(&self, other: &Self) -> bool {
        hao::dotnet::signature::SigComparer::new().eq_method_sig(&self.0, &other.0)
    }
}

impl std::fmt::Display for DotnetMethodSig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "(")?;
        for (i, p) in self.0.params.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{}", DotnetTypeSig(p.clone()))?;
        }
        write!(f, ") -> {}", DotnetTypeSig(self.0.ret.clone()))
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetTypeDef(pub(crate) Entry<TypeDef>);

impl std::fmt::Display for DotnetTypeDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TypeDef({})", self.0.get().full_name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetMethodEntry(pub(crate) Entry<Method>);

/// A reference to another module/native library (`ModuleRef`), e.g. the scope
/// of a P/Invoke import.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetModuleRef(pub(crate) Entry<ModuleRef>);

impl std::fmt::Display for DotnetModuleRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ModuleRef({})", self.0.get().name)
    }
}

impl std::fmt::Display for DotnetMethodEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Method({})", self.0.get().name)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetMethodBody(
    pub(crate) hao::dotnet::il::MethodBody,
    /// The byte offset of each instruction, worked out on first use and
    /// forgotten by [`edit`](Self::edit).
    std::sync::OnceLock<std::sync::Arc<[u32]>>,
);

impl DotnetMethodBody {
    pub(crate) fn new(body: hao::dotnet::il::MethodBody) -> Self {
        Self(body, std::sync::OnceLock::new())
    }

    /// The byte offset of each instruction as the body is written, and the
    /// size of the code last. Kept between calls, so asking for instruction
    /// after instruction doesn't lay the body out each time.
    ///
    /// Writing widens a short branch whose target is out of its reach, and
    /// these offsets count that. A body with a branch to no instruction can't
    /// be written; its offsets are those of the instructions as they stand.
    pub(crate) fn offsets(&self) -> std::sync::Arc<[u32]> {
        std::sync::Arc::clone(self.1.get_or_init(|| written_offsets(&self.0).into()))
    }

    /// The body's instructions as scripts read them.
    pub(super) fn listing(&self) -> super::body::Listing<'_> {
        super::body::Listing::new(&self.0, self.offsets())
    }

    /// The index of the instruction that starts at byte `offset`.
    pub(crate) fn instruction_at_offset(&self, offset: u32) -> Option<usize> {
        let offsets = self.offsets();
        offsets[..self.0.instructions.len()]
            .binary_search(&offset)
            .ok()
    }

    /// The body, to change: every change goes through here, since it moves
    /// the instructions the kept offsets describe.
    pub(crate) fn edit(&mut self) -> &mut hao::dotnet::il::MethodBody {
        self.1 = std::sync::OnceLock::new();
        &mut self.0
    }
}

/// The byte offset each instruction of `body` is written at, then the size
/// of the code. A body with a branch to no instruction can't be written;
/// its offsets are those of the instructions as they stand.
pub(crate) fn written_offsets(body: &hao::dotnet::il::MethodBody) -> Vec<u32> {
    match body.written_il_offsets() {
        Ok(written) => {
            let mut offsets = written.instruction_offsets;
            offsets.push(written.code_size);
            offsets
        }
        Err(_) => hao::dotnet::il::instruction_offsets(&body.instructions),
    }
}

impl std::fmt::Display for DotnetMethodBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MethodBody({} instructions)", self.0.instructions.len())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetTypeRef(pub(crate) hao::dotnet::entries::TypeDefOrRef);

impl std::fmt::Display for DotnetTypeRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TypeRef({})", self.0.full_name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetField(pub(crate) Entry<Field>);

impl std::fmt::Display for DotnetField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Field({})", self.0.get().name)
    }
}

/// A reference to another assembly (`AssemblyRef`).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetAssemblyRef(pub(crate) Entry<AssemblyRef>);

impl std::fmt::Display for DotnetAssemblyRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AssemblyRef({})", self.0.get().name)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetProperty(pub(crate) Entry<Property>);

impl std::fmt::Display for DotnetProperty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Property({})", self.0.get().name)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetEvent(pub(crate) Entry<Event>);

impl std::fmt::Display for DotnetEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Event({})", self.0.get().name)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetParam(pub(crate) Entry<Param>);

impl std::fmt::Display for DotnetParam {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Param({})", self.0.get().name)
    }
}

/// A generic parameter of a type or method (`T`).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetGenericParam(pub(crate) Entry<GenericParam>);

/// A resource of the assembly (`ManifestResource`): embedded bytes or a
/// pointer into another file.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct DotnetResource(pub(crate) Entry<ManifestResource>);

impl std::fmt::Display for DotnetResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Resource({})", self.0.get().name)
    }
}

impl std::fmt::Display for DotnetGenericParam {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GenericParam({})", self.0.get().name)
    }
}

impl DotnetModule {
    /// A script handle on a module the host keeps too.
    pub fn from_shared(module: Arc<Mutex<hao::Module>>) -> Self {
        Self(module)
    }

    /// The module this handle shares.
    pub fn shared(&self) -> Arc<Mutex<hao::Module>> {
        Arc::clone(&self.0)
    }
}

impl DotnetTypeDef {
    /// A script handle on a type the host has.
    pub fn from_entry(entry: Entry<TypeDef>) -> Self {
        Self(entry)
    }

    pub fn entry(&self) -> &Entry<TypeDef> {
        &self.0
    }
}

impl DotnetMethodEntry {
    /// A script handle on a method the host has.
    pub fn from_entry(entry: Entry<Method>) -> Self {
        Self(entry)
    }

    pub fn entry(&self) -> &Entry<Method> {
        &self.0
    }
}
