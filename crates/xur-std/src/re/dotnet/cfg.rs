//! A method body's control-flow graph, read-only: `body.cfg()` splits it into
//! basic blocks with their edges and the exception regions over them.
//!
//! ```text
//! let cfg = body.cfg()?;
//! for block in cfg.blocks {
//!     io::println("block {} [{}..{}) -> {} ({})",
//!         block.id, block.start, block.end, block.successors, block.terminator);
//! }
//! ```
//!
//! A block lies in exactly one protected region or handler, and starts at the
//! first instruction, at every branch target, after every instruction that
//! ends a block, and at every `try`/handler boundary. Its `instructions` are
//! the body's own (same indices and offsets), so a block maps back to the
//! body for editing.

use facet::Facet;
use hao::dotnet::il::cfg::{BlockGraph, ExceptionRegion, RegionHandler, Terminator};
use hao::dotnet::il::instruction_offsets;
use xur_runtime::registry::ModuleBuilder;

use super::body::{IlInstruction, info};
use super::types::DotnetMethodBody;
use crate::error_text;

/// A body's control-flow graph, from `MethodBody.cfg`.
#[derive(Facet, Clone)]
pub struct Cfg {
    /// The block execution starts in: always block 0.
    pub entry: i64,
    pub blocks: Vec<CfgBlock>,
    /// Each `try` and its handler, as block ranges, innermost first.
    pub regions: Vec<CfgRegion>,
}

/// A basic block: straight-line instructions, entered only at the top.
#[derive(Facet, Clone)]
pub struct CfgBlock {
    /// Its index in `Cfg.blocks`, which `successors`/`predecessors` name.
    pub id: i64,
    /// The body indices it covers: `start` up to, not including, `end`.
    pub start: i64,
    pub end: i64,
    pub instructions: Vec<IlInstruction>,
    /// How control leaves it, read from its last instruction.
    pub terminator: Terminator,
    /// The blocks control can go to next: its branch targets in order, then
    /// its fall-through. Exception edges into handlers aren't included.
    pub successors: Vec<i64>,
    /// The blocks with an edge into it, by id.
    pub predecessors: Vec<i64>,
}

/// A protected `try` range and its handler, by block id (`end` exclusive).
#[derive(Facet, Clone)]
pub struct CfgRegion {
    pub handler: CfgHandler,
    pub try_start: i64,
    pub try_end: i64,
    pub handler_start: i64,
    pub handler_end: i64,
}

/// What kind of handler a region has.
// Variant payloads are read by scripts through the reflected shape.
#[allow(dead_code)]
#[derive(Facet, Clone)]
#[repr(u8)]
pub enum CfgHandler {
    /// `catch (T)`, with the caught type's full name.
    Catch(String),
    /// A filter, whose code runs from block `filter_start` to `handler_start`.
    Filter {
        filter_start: i64,
    },
    Finally,
    Fault,
}

fn project_region(region: &ExceptionRegion) -> CfgRegion {
    CfgRegion {
        handler: match &region.handler {
            RegionHandler::Catch(ty) => CfgHandler::Catch(ty.full_name()),
            RegionHandler::Filter { filter_start } => CfgHandler::Filter {
                filter_start: filter_start.index() as i64,
            },
            RegionHandler::Finally => CfgHandler::Finally,
            RegionHandler::Fault => CfgHandler::Fault,
        },
        try_start: region.try_blocks.start.index() as i64,
        try_end: region.try_blocks.end.index() as i64,
        handler_start: region.handler_blocks.start.index() as i64,
        handler_end: region.handler_blocks.end.index() as i64,
    }
}

fn project(body: &hao::dotnet::il::MethodBody, graph: &BlockGraph) -> Cfg {
    let offsets = instruction_offsets(&body.instructions);
    let blocks = graph
        .block_ids()
        .map(|id| {
            let block = graph.block(id);
            // A graph fresh from a body always knows each block's range.
            let range = block.original_range().unwrap_or(0..0);
            CfgBlock {
                id: id.index() as i64,
                start: range.start as i64,
                end: range.end as i64,
                instructions: range
                    .clone()
                    .filter_map(|i| info(body, &offsets, i))
                    .collect(),
                terminator: block
                    .instructions
                    .last()
                    .map_or(Terminator::FallThrough, Terminator::of),
                successors: graph.successors(id).map(|s| s.index() as i64).collect(),
                predecessors: graph
                    .predecessors(id)
                    .iter()
                    .map(|p| p.index() as i64)
                    .collect(),
            }
        })
        .collect();
    Cfg {
        entry: graph.entry().index() as i64,
        blocks,
        regions: graph
            .exception_regions()
            .iter()
            .map(project_region)
            .collect(),
    }
}

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    dotnet.ty::<Terminator>();
    dotnet.ty::<CfgHandler>();
    dotnet.ty::<CfgRegion>();
    dotnet.ty::<CfgBlock>();
    dotnet.ty::<Cfg>();
    dotnet
        .ty_existing::<DotnetMethodBody>()
        // The body as basic blocks with their edges and exception regions. An
        // error for an empty body, a branch past its end, or an exception
        // handler whose range is out of bounds.
        .method("cfg", |b: &DotnetMethodBody| -> Result<Cfg, String> {
            let graph = BlockGraph::from_body(&b.0).map_err(error_text)?;
            Ok(project(&b.0, &graph))
        });
}
