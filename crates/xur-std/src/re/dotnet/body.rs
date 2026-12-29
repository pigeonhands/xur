//! Method bodies for scripts: their instructions (with byte offsets and the
//! tokens they refer to), editing them (`insert`, `insert_after`, `remove`,
//! `replace`, then `method.set_body`), rewriting their encodings
//! (`simplify_macros`, `optimize_macros`), the stack height at each
//! instruction, finding calls to a well-known method, listing the methods a
//! body calls (`callees`), and metadata tokens for entries.

use facet::Facet;
use hao::dotnet::il::{
    CallKind, Const, Instruction, InstructionFormat, InstructionFormatter, Label, MemberToken,
    Operand, SlotAccess, WrittenIlOffsets,
};
use hao::prelude::*;
use xur_runtime::OptionalArg;
use xur_runtime::registry::ModuleBuilder;

use super::AnyWellKnownMethod;
use super::types::{DotnetMethodBody, DotnetToken};
use crate::error_text;

/// One instruction of a body, as `body.at(i)` / `body.list()` give it.
#[derive(Facet, Clone)]
pub struct IlInstruction {
    /// Its position in the body (what `insert` / `remove` take).
    pub index: i64,
    /// Its byte offset in the method (`IL_xxxx`).
    pub offset: i64,
    pub opcode: String,
    /// The operand as text (a member's full name, a branch's `IL_xxxx`, ...).
    pub operand: String,
    /// The metadata token of a member or type operand.
    pub token: Option<i64>,
    /// A branch's target, as a byte offset.
    pub target: Option<i64>,
    /// Whether this is a call (`call`/`callvirt`/`newobj`/`calli`).
    pub is_call: bool,
    /// For a call, how it dispatches.
    pub call_kind: Option<CallKind>,
    /// For a call, the number of stack arguments it consumes (receiver included
    /// for an instance `call`/`callvirt`).
    pub arg_count: Option<i64>,
    /// For a literal instruction (`ldc.*`/`ldstr`/`ldnull`), the value it pushes.
    pub const_value: Option<Const>,
    /// The local it loads, stores or takes the address of, in any encoding
    /// (`ldloc.0`, `stloc.s 5`, `ldloca`, ...).
    pub local: Option<SlotUse>,
    /// The argument it loads, stores or takes the address of, likewise.
    pub arg: Option<SlotUse>,
    /// Whether it only computes from the stack, with no side effect and no way
    /// to throw: constant loads, slot loads, `add`/`xor`/`conv.*`/`ceq`, ...
    /// (not stores, `div`, field reads, calls or branches).
    pub is_pure: bool,
    /// Its size in bytes as the body is written (opcode plus operand).
    pub size: i64,
    /// A branch's targets, as byte offsets: one for a conditional or
    /// unconditional branch, every case for a `switch`, none otherwise.
    pub targets: Vec<i64>,
}

/// How an instruction uses a local or argument slot: `access` (`Load`,
/// `Store`, `Address`) of slot number `slot`.
#[derive(Facet, Clone)]
pub struct SlotUse {
    pub access: SlotAccess,
    pub slot: i64,
}

fn slot_use(access: Option<(SlotAccess, u16)>) -> Option<SlotUse> {
    access.map(|(access, slot)| SlotUse {
        access,
        slot: i64::from(slot),
    })
}

/// One resolved call site of a body, as `body.callees()` gives it: a call
/// instruction together with the method it targets. Projected from hao's
/// `il::Callee`.
#[derive(Facet, Clone)]
pub struct DotnetCallee {
    /// The call instruction's index in the body (what `body.at(i)` takes).
    pub index: i64,
    /// How the call dispatches (`Static`/`Instance`/`Virtual`/`Ctor`).
    pub call_kind: Option<CallKind>,
    /// The target's simple name (just the method name); empty for `calli`.
    pub name: String,
    /// The full name of the type that declares the target, if it resolves.
    pub declaring_type: Option<String>,
    /// A qualified name, `Namespace.Type::Method`; empty for `calli`.
    pub display_name: String,
    /// Stack arguments the call consumes (receiver included for an instance
    /// `call`/`callvirt`); `None` if the signature could not be read.
    pub arg_count: Option<i64>,
    /// Whether the target is a constructor (`.ctor`).
    pub is_ctor: bool,
    /// The qualified name of the well-known BCL method the target is, if any.
    pub well_known: Option<String>,
}

/// Projects a hao `il::Callee` into the reflected [`DotnetCallee`].
fn project_callee(c: hao::dotnet::il::Callee) -> DotnetCallee {
    DotnetCallee {
        index: c.index as i64,
        call_kind: c.call_kind,
        name: c.name,
        declaring_type: c.declaring_type,
        display_name: c.display_name,
        arg_count: c.arg_count.map(|n| n as i64),
        is_ctor: c.is_ctor,
        well_known: c.well_known.map(well_known_name),
    }
}

/// One recovered argument of a call site, from `MethodBody.call_arguments`.
/// Projected from hao's `il::CallArg` (owned — the `Compute` run becomes xur
/// `IlInstruction`s; the `Static` literal is the reflected hao [`Const`]).
// Variant payloads are read by scripts through the reflected Facet shape, not by
// Rust, so the compiler's dead-code pass can't see the use.
#[allow(dead_code)]
#[derive(Facet, Clone)]
#[repr(u8)]
pub enum CallArg {
    /// A compile-time constant (a single literal push).
    Static(Const),
    /// A parameter slot (`ldarg.N`); `Arg(0)` is `this` for an instance method.
    Arg(i64),
    /// A local slot (`ldloc.N`).
    Local(i64),
    /// A computed argument: the contiguous run of instructions producing it,
    /// starting at `start` in the body.
    Compute {
        start: i64,
        instructions: Vec<IlInstruction>,
    },
}

/// Projects a hao `il::CallArg`, building owned [`IlInstruction`]s for a
/// computed arg's producing run (its absolute indices are `start..start+len`).
fn project_call_arg(a: hao::dotnet::il::CallArg<'_>, listing: &Listing<'_>) -> CallArg {
    use hao::dotnet::il::CallArg as H;
    match a {
        H::Static(c) => CallArg::Static(c),
        H::Arg(n) => CallArg::Arg(i64::from(n)),
        H::Local(n) => CallArg::Local(i64::from(n)),
        H::Compute {
            start,
            instructions,
        } => CallArg::Compute {
            start: start as i64,
            instructions: (start..start + instructions.len())
                .filter_map(|i| listing.info(i))
                .collect(),
        },
    }
}

/// The metadata token of an entry: its table in the top byte, its row below.
pub fn token(table: u32, rid: u32) -> i64 {
    i64::from((table << 24) | rid)
}

/// The metadata token an operand refers to.
pub fn member_token(token_: &MemberToken) -> i64 {
    match token_ {
        MemberToken::TypeRef(e) => token(0x01, e.rid()),
        MemberToken::TypeDef(e) => token(0x02, e.rid()),
        MemberToken::Field(e) => token(0x04, e.rid()),
        MemberToken::Method(e) => token(0x06, e.rid()),
        MemberToken::MemberRef(e) => token(0x0a, e.rid()),
        MemberToken::TypeSpec(e) => token(0x1b, e.rid()),
        MemberToken::MethodSpec(e) => token(0x2b, e.rid()),
    }
}

/// One body's instructions as scripts read them: each with the byte offset
/// it is written at and its operand as text, in the style of the body's
/// disassembly.
pub(super) struct Listing<'body> {
    body: &'body hao::dotnet::il::MethodBody,
    /// The offset of each instruction, then the size of the code.
    offsets: std::sync::Arc<[u32]>,
    formatter: InstructionFormatter<'body>,
}

impl<'body> Listing<'body> {
    /// A listing of `body`, whose instructions are written at `offsets` (see
    /// [`written_offsets`](super::types::written_offsets)).
    pub(super) fn new(
        body: &'body hao::dotnet::il::MethodBody,
        offsets: std::sync::Arc<[u32]>,
    ) -> Self {
        Self {
            body,
            offsets,
            formatter: body.instruction_formatter(&InstructionFormat::default()),
        }
    }

    /// Instruction `index` as one line: `IL_xxxx: mnemonic operand`.
    fn line(&self, index: usize) -> Option<String> {
        let instruction = self.formatter.instruction(index)?;
        Some(format!(
            "{}: {instruction}",
            self.formatter.label(Label(index))
        ))
    }

    /// Instruction `index` with everything a script asks of it.
    pub(super) fn info(&self, index: usize) -> Option<IlInstruction> {
        let (body, offsets) = (self.body, &*self.offsets);
        let instr = body.instructions.get(index)?;
        Some(IlInstruction {
            index: index as i64,
            offset: i64::from(offsets[index]),
            opcode: instr.opcode.to_string(),
            operand: self.formatter.operand(index).unwrap_or_default(),
            token: match &instr.operand {
                Operand::Token(t) => Some(member_token(t)),
                _ => None,
            },
            target: match &instr.operand {
                Operand::Target(l) => offsets.get(l.0).map(|&o| i64::from(o)),
                _ => None,
            },
            is_call: instr.is_call(),
            call_kind: instr.call_kind(),
            arg_count: instr.arg_count().map(|n| n as i64),
            const_value: instr.const_value(),
            local: slot_use(instr.local_access()),
            arg: slot_use(instr.arg_access()),
            is_pure: instr.opcode.is_pure(),
            size: instr.size() as i64,
            targets: instr
                .branch_targets()
                .iter()
                .filter_map(|label| offsets.get(label.0).map(|&offset| i64::from(offset)))
                .collect(),
        })
    }
}

/// The operand of instruction `index` of `code` as text, for a frame that
/// has its instructions but not the body they came from.
pub(super) fn operand_text_in_code(code: &[Instruction], index: usize) -> String {
    let body = hao::dotnet::il::MethodBody {
        instructions: code.to_vec(),
        ..Default::default()
    };
    body.format_operand(index, &InstructionFormat::default())
        .unwrap_or_default()
}

/// The most locals a body can declare.
const MAX_LOCALS: usize = 65534;

/// Puts `other`'s code into `body` before instruction `index` and returns how
/// many instructions that added. The inserted code keeps its meaning: its
/// locals are appended to `body`'s and its local operands moved past them,
/// its branches still reach its own instructions, and its exception handlers
/// come along, listed before `body`'s (they are innermost, wherever they
/// land). `body` is left untouched when the two have too many locals
/// together.
fn insert_body(
    body: &mut hao::dotnet::il::MethodBody,
    index: usize,
    other: &hao::dotnet::il::MethodBody,
) -> Result<usize, String> {
    let local_base = body.locals.len();
    if local_base + other.locals.len() > MAX_LOCALS {
        return Err(format!(
            "the two bodies have {} locals together, and a body can declare at most {MAX_LOCALS}",
            local_base + other.locals.len()
        ));
    }
    // Checked above: every index below fits in 16 bits.
    let moved_local = |local: u16| (local_base + usize::from(local)) as u16;
    let moved_label = |label: &mut Label| label.0 += index;

    let mut added = other.clone();
    for instruction in &mut added.instructions {
        // A local access is rebuilt in its shortest form for the moved
        // index: `ldloc.0` names its local in the opcode, not an operand.
        if let Some((access, local)) = instruction.local_access() {
            let local = moved_local(local);
            *instruction = match access {
                SlotAccess::Load => Instruction::ldloc(local),
                SlotAccess::Store => Instruction::stloc(local),
                SlotAccess::Address => Instruction::ldloca(local),
            };
            continue;
        }
        match &mut instruction.operand {
            Operand::Target(target) => moved_label(target),
            Operand::Switch(targets) => targets.iter_mut().for_each(moved_label),
            Operand::None
            | Operand::Int32(_)
            | Operand::Int64(_)
            | Operand::Float32(_)
            | Operand::Float64(_)
            | Operand::Local(_)
            | Operand::Arg(_)
            | Operand::Token(_)
            | Operand::String(_)
            | Operand::RawString(_)
            | Operand::Sig(_) => {}
        }
    }
    for handler in &mut added.exception_handlers {
        moved_label(&mut handler.try_start);
        moved_label(&mut handler.try_end);
        moved_label(&mut handler.handler_start);
        moved_label(&mut handler.handler_end);
        match &mut handler.kind {
            HandlerKind::Filter(filter_start) => moved_label(filter_start),
            HandlerKind::Catch(_) | HandlerKind::Finally | HandlerKind::Fault => {}
        }
    }

    let count = added.instructions.len();
    body.locals.extend(added.locals);
    body.init_locals |= other.init_locals;
    body.insert(index, added.instructions);
    body.exception_handlers
        .splice(0..0, added.exception_handlers);
    Ok(count)
}

/// Whether `instr` calls (or `newobj`s) the well-known method `m`.
fn calls(instr: &Instruction, m: WellKnownMethod) -> bool {
    let (ns, ty) = m.declaring().full_name();
    let full = if ns.is_empty() {
        ty.to_string()
    } else {
        format!("{ns}.{ty}")
    };
    let (name, sig) = match &instr.operand {
        Operand::Token(MemberToken::MemberRef(r)) => {
            let g = r.get();
            let class = g
                .parent
                .as_type()
                .map(|t| t.full_name())
                .unwrap_or_default();
            if class != full {
                return false;
            }
            let params = match &g.signature {
                hao::dotnet::signature::MemberRefSig::Method(s) => Some(s.params.len()),
                _ => None,
            };
            (g.name.to_string(), params)
        }
        Operand::Token(MemberToken::Method(md)) => {
            let g = md.get();
            let class = g
                .declaring_type
                .upgrade()
                .map(|t| t.get().full_name())
                .unwrap_or_default();
            if class != full {
                return false;
            }
            (g.name.to_string(), Some(g.signature.params.len()))
        }
        _ => return false,
    };
    // hao's `param_count()` is `i32`; the local arity is a `usize` length.
    name == m.method_name() && sig.is_none_or(|n| n == m.param_count() as usize)
}

/// One call site with its recovered arguments, from
/// `MethodBody.calls_with_arguments`.
#[derive(Facet, Clone)]
pub struct CallSite {
    /// The call instruction's index in the body.
    pub index: i64,
    /// The call instruction.
    pub call: IlInstruction,
    /// Its arguments in call order (receiver first for an instance call), or
    /// `none` when the stack before it can't be balanced.
    pub arguments: Option<Vec<CallArg>>,
}

/// A hao `OpCode`'s flow control, as scripts match it.
#[derive(Facet, Clone, Copy)]
#[repr(u8)]
pub enum OpcodeFlow {
    /// Falls through to the next instruction.
    Next,
    /// An unconditional branch.
    Branch,
    /// A conditional branch.
    ConditionalBranch,
    /// Returns from the method.
    Return,
    /// Throws.
    Throw,
    /// Calls a method.
    Call,
    /// A debugger break.
    Break,
    /// A prefix or `nop`, affecting the next instruction or nothing.
    Meta,
}

impl From<hao::dotnet::il::FlowControl> for OpcodeFlow {
    fn from(flow: hao::dotnet::il::FlowControl) -> Self {
        use hao::dotnet::il::FlowControl as F;
        match flow {
            F::Next => Self::Next,
            F::Branch => Self::Branch,
            F::CondBranch => Self::ConditionalBranch,
            F::Return => Self::Return,
            F::Throw => Self::Throw,
            F::Call => Self::Call,
            F::Break => Self::Break,
            F::Meta => Self::Meta,
        }
    }
}

/// How many values an `OpCode` pops and pushes, from
/// `dotnet::opcode_stack_behaviour`. A count is `none` when it varies with the
/// operand (a `call`'s, say).
#[derive(Facet, Clone, Copy)]
pub struct OpcodeStack {
    pub pop: Option<i64>,
    pub push: Option<i64>,
}

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    // The opcode with an ILAsm mnemonic (`"ldc.i4.s"`, `"callvirt"`), or
    // `None` for a name no opcode has. Mnemonics are lower case, and the
    // prefixes keep their trailing dot (`"volatile."`).
    dotnet.named_function(
        "opcode",
        &["mnemonic"],
        |mnemonic: xur_runtime::XurStr| -> Option<OpCode> { OpCode::from_name(&mnemonic) },
    );
    register_opcode_functions(dotnet);
    // Reflected return types for the IL-analysis queries, so scripts can match
    // their variants (like `AssemblyLoadResult`, mod.rs).
    dotnet.ty::<Const>();
    dotnet.ty::<CallArg>();
    dotnet.ty::<DotnetCallee>();
    // How a call dispatches. Registered here, ahead of the shape walk, so
    // it is `dotnet::CallKind`.
    dotnet.ty::<CallKind>();
    dotnet.ty::<CallSite>();
    dotnet.ty::<OpcodeFlow>();
    dotnet.ty::<OpcodeStack>();
    dotnet.ty_named::<IlInstruction>("Instruction");
    dotnet.ty::<SlotAccess>();
    dotnet.ty::<SlotUse>();
    dotnet
        .ty_named::<DotnetMethodBody>("MethodBody")
        .method("size", |b: &DotnetMethodBody| b.0.instructions.len() as i64)
        // The whole body as one listing: `.maxstack`, the `.locals`, each
        // instruction as `IL_xxxx: mnemonic operand`, and a `.try` line per
        // exception handler.
        .method("disassemble", |b: &DotnetMethodBody| b.0.disassemble())
        // `IL_xxxx: mnemonic operand`, one line per instruction as the body
        // holds it, in the listing's text.
        .method("instructions", |b: &DotnetMethodBody| -> Vec<String> {
            let listing = b.listing();
            (0..b.0.instructions.len())
                .filter_map(|index| listing.line(index))
                .collect()
        })
        .named_method(
            "at",
            &["index"],
            |b: &DotnetMethodBody, index: i64| -> Option<IlInstruction> {
                usize::try_from(index)
                    .ok()
                    .and_then(|i| b.listing().info(i))
            },
        )
        .method("list", |b: &DotnetMethodBody| -> Vec<IlInstruction> {
            let listing = b.listing();
            (0..b.0.instructions.len())
                .filter_map(|i| listing.info(i))
                .collect()
        })
        // The stack depth the body's header declares, as read from an
        // image; writing a module works it out again from the instructions.
        .method("max_stack", |b: &DotnetMethodBody| -> u16 { b.0.max_stack })
        // Whether the runtime zeroes the locals before the body runs.
        .method("init_locals", |b: &DotnetMethodBody| -> bool {
            b.0.init_locals
        })
        .named_method_mut(
            "set_init_locals",
            &["init_locals"],
            |b: &mut DotnetMethodBody, init_locals: bool| {
                b.0.init_locals = init_locals;
            },
        )
        // The types of the body's locals, by local index.
        .method(
            "locals",
            |b: &DotnetMethodBody| -> Vec<super::DotnetTypeSig> {
                b.0.locals
                    .iter()
                    .cloned()
                    .map(super::DotnetTypeSig)
                    .collect()
            },
        )
        .method("offsets", |b: &DotnetMethodBody| -> Vec<i64> {
            b.offsets().iter().copied().map(i64::from).collect()
        })
        // Where each instruction lands in the written code, with the size
        // of that code. An error when a branch targets no instruction.
        .method(
            "written_il_offsets",
            |b: &DotnetMethodBody| -> Result<WrittenIlOffsets, String> {
                b.0.written_il_offsets().map_err(error_text)
            },
        )
        // Instruction `index` as text: its mnemonic, then its operand if it
        // has one, with branch targets written as `format` says. `none`
        // when the body has no such instruction.
        .named_method(
            "format_instruction",
            &["index", "format"],
            |b: &DotnetMethodBody, index: usize, format: InstructionFormat| {
                b.0.format_instruction(index, &format)
            },
        )
        // The operand of instruction `index` as text, without the mnemonic;
        // empty for an instruction that takes none.
        .named_method(
            "format_operand",
            &["index", "format"],
            |b: &DotnetMethodBody, index: usize, format: InstructionFormat| {
                b.0.format_operand(index, &format)
            },
        )
        // The body's Portable PDB debug info (source document, sequence points,
        // local scopes), or `None` if the body carries none — present after a
        // `dotnet::parse_with_pdb` / `module.attach_pdb`, or on a body the
        // emitter gave debug info to.
        .method("debug", |b: &DotnetMethodBody| -> Option<MethodDebug> {
            b.0.debug.clone()
        })
        // Where it calls a well-known method: instruction indices.
        .named_method(
            "find_calls",
            &["method"],
            |b: &DotnetMethodBody, m: AnyWellKnownMethod| -> Vec<i64> {
                let m: WellKnownMethod = m.0;
                b.0.instructions
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| calls(i, m))
                    .map(|(i, _)| i as i64)
                    .collect()
            },
        )
        // Indices of every call site (`call`/`callvirt`/`newobj`/`calli`).
        .method("calls", |b: &DotnetMethodBody| -> Vec<i64> {
            b.0.calls().map(|(i, _)| i as i64).collect()
        })
        // Every call site resolved to its target: the body's call graph, in
        // body order (see `DotnetCallee`).
        .method("callees", |b: &DotnetMethodBody| -> Vec<DotnetCallee> {
            b.0.callees().into_iter().map(project_callee).collect()
        })
        // The arguments of the call at `index`, recovered by walking the stack
        // back over straight-line code: one `CallArg` per argument, in call
        // order (receiver first for instance calls). `None` if `index` is not a
        // call or the prefix can't be balanced.
        .named_method(
            "call_arguments",
            &["index"],
            |b: &DotnetMethodBody, index: i64| -> Option<Vec<CallArg>> {
                let listing = b.listing();
                let args = b.0.call_arguments(usize::try_from(index).ok()?)?;
                Some(
                    args.into_iter()
                        .map(|a| project_call_arg(a, &listing))
                        .collect(),
                )
            },
        )
        // Every `ldstr` string in the body.
        .method("string_literals", |b: &DotnetMethodBody| -> Vec<String> {
            b.0.string_literals().map(str::to_owned).collect()
        })
        // Every type/field/method token the body's operands reference.
        .method(
            "referenced_members",
            |b: &DotnetMethodBody| -> Vec<DotnetToken> {
                b.0.referenced_members().cloned().map(DotnetToken).collect()
            },
        )
        // Puts `other`'s instructions (an emitter's `finish()`) before `index`;
        // branches into the body keep their targets.
        .named_method_mut(
            "insert",
            &["index", "body"],
            |b: &mut DotnetMethodBody, index: i64, other: DotnetMethodBody| -> Result<(), String> {
                let index = usize::try_from(index)
                    .ok()
                    .filter(|&i| i <= b.0.instructions.len())
                    .ok_or_else(|| format!("no instruction {index} to insert before"))?;
                insert_body(b.edit(), index, &other.0)?;
                Ok(())
            },
        )
        // Puts `other`'s instructions right after `index`; branches to the
        // instruction that followed still reach it, so a jump past `index`
        // skips the inserted code.
        .named_method_mut(
            "insert_after",
            &["index", "body"],
            |b: &mut DotnetMethodBody, index: i64, other: DotnetMethodBody| -> Result<(), String> {
                let index = usize::try_from(index)
                    .ok()
                    .filter(|&i| i < b.0.instructions.len())
                    .ok_or_else(|| format!("no instruction {index} to insert after"))?;
                insert_body(b.edit(), index + 1, &other.0)?;
                Ok(())
            },
        )
        // Removes `count` (1) instructions from `index`; branches to them go to the next.
        .named_method_mut(
            "remove",
            &["index", "count"],
            |b: &mut DotnetMethodBody, index: i64, count: OptionalArg<i64>| -> Result<(), String> {
                let count = count.0.unwrap_or(1).max(0) as usize;
                let index = usize::try_from(index)
                    .ok()
                    .filter(|&i| i + count <= b.0.instructions.len())
                    .ok_or_else(|| format!("no {count} instruction(s) at {index}"))?;
                for _ in 0..count {
                    b.edit().remove(index);
                }
                Ok(())
            },
        )
        // `count` instructions from `index` become `other`'s. A branch to the
        // first of them reaches the first new instruction; one to any other
        // of them, or to any of them when `other` is empty, reaches what
        // follows the new code.
        .named_method_mut(
            "replace",
            &["index", "count", "body"],
            |b: &mut DotnetMethodBody,
             index: i64,
             count: i64,
             other: DotnetMethodBody|
             -> Result<(), String> {
                let count = count.max(0) as usize;
                let at = usize::try_from(index)
                    .ok()
                    .filter(|&i| i + count <= b.0.instructions.len())
                    .ok_or_else(|| format!("no {count} instruction(s) at {index}"))?;
                if count == 0 {
                    insert_body(b.edit(), at, &other.0)?;
                    return Ok(());
                }
                // The new code goes in after the first replaced instruction,
                // which is then removed: labels on it stay where they are,
                // and so name the instruction that takes its place.
                let added = insert_body(b.edit(), at + 1, &other.0)?;
                b.edit().remove(at);
                for _ in 1..count {
                    b.edit().remove(at + added);
                }
                Ok(())
            },
        )
        // Recomputes and stores `max_stack` after editing — pass whether the
        // method returns a value so a trailing value is accounted for.
        .named_method_mut(
            "recompute_max_stack",
            &["returns_value"],
            |b: &mut DotnetMethodBody, returns_value: bool| -> Result<(), String> {
                b.edit()
                    .recompute_max_stack(returns_value)
                    .map_err(error_text)
            },
        )
        // The evaluation-stack height before each instruction (`None` where
        // no path reaches it). Pass whether the method returns a value. An
        // error names the instruction where the stack underflows or two paths
        // meet at different heights, as a verifier would reject.
        .named_method(
            "stack_heights",
            &["returns_value"],
            |b: &DotnetMethodBody, returns_value: bool| -> Result<Vec<Option<i64>>, String> {
                let heights = b.0.stack_heights(returns_value).map_err(error_text)?;
                Ok(heights.into_iter().map(|h| h.map(i64::from)).collect())
            },
        )
        // Rewrites every instruction in its general form (`ldarg.1` -> `ldarg 1`,
        // `br.s` -> `br`), so a pattern matches one spelling.
        .method_mut("simplify_macros", |b: &mut DotnetMethodBody| {
            b.edit().simplify_macros();
        })
        // Rewrites every instruction in its smallest encoding, branches included.
        .method_mut("optimize_macros", |b: &mut DotnetMethodBody| {
            b.edit().optimize_macros();
        })
        // Uses the short form of every branch whose target is close enough,
        // and the long form of every other.
        .method_mut("optimize_branches", |b: &mut DotnetMethodBody| {
            b.edit().optimize_branches();
        })
        // The body's exception handlers, each with its kind (`catch` with the
        // caught type's full name, `filter`, `finally`, `fault`) and the
        // instruction indices bounding its `try` and handler ranges.
        .method(
            "exception_handlers",
            |b: &DotnetMethodBody| -> Vec<ExceptionHandlerInfo> {
                b.0.exception_handlers
                    .iter()
                    .map(exception_handler_info)
                    .collect()
            },
        )
        // Every call site (`call`/`callvirt`/`newobj`/`calli`) with its
        // arguments recovered, in one pass: the call's index, the call
        // instruction, and its arguments (`none` when the stack can't be
        // balanced), as `call_arguments` recovers them one at a time.
        .method(
            "calls_with_arguments",
            |b: &DotnetMethodBody| -> Vec<CallSite> {
                let listing = b.listing();
                b.0.calls_with_arguments()
                    .into_iter()
                    .filter_map(|(index, _, arguments)| {
                        Some(CallSite {
                            index: index as i64,
                            call: listing.info(index)?,
                            arguments: arguments.map(|arguments| {
                                arguments
                                    .into_iter()
                                    .map(|arg| project_call_arg(arg, &listing))
                                    .collect()
                            }),
                        })
                    })
                    .collect()
            },
        )
        // The values the instruction at `index` pops and pushes; pass whether
        // the method returns a value, for a `ret`. An error when `index` is
        // out of range.
        .named_method(
            "stack_delta",
            &["index", "returns_value"],
            |b: &DotnetMethodBody, index: i64, returns_value: bool| -> Result<(i64, i64), String> {
                let instruction = usize::try_from(index)
                    .ok()
                    .and_then(|i| b.0.instructions.get(i))
                    .ok_or_else(|| format!("no instruction {index}"))?;
                let (pop, push) = instruction.stack_delta(returns_value);
                Ok((i64::from(pop), i64::from(push)))
            },
        )
        // Points the call at `index` at `method` instead, keeping its
        // `call`/`callvirt`/`newobj` opcode. An error when `index` is not a
        // call.
        .named_method_mut(
            "retarget_call",
            &["index", "method"],
            |b: &mut DotnetMethodBody, index: i64, method: DotnetToken| -> Result<(), String> {
                let instruction = usize::try_from(index)
                    .ok()
                    .and_then(|i| b.0.instructions.get(i))
                    .filter(|instruction| instruction.is_call())
                    .ok_or_else(|| format!("instruction {index} is not a call"))?;
                let _ = instruction;
                b.edit().instructions[index as usize].retarget_call(method.0);
                Ok(())
            },
        );
}

/// An exception handler of a body, from `MethodBody.exception_handlers`.
#[derive(Facet, Clone)]
pub struct ExceptionHandlerInfo {
    /// The kind of handler, with its caught type or filter start.
    pub kind: super::cfg::CfgHandler,
    /// The instruction index the `try` block starts at.
    pub try_start: i64,
    /// The instruction index after the `try` block.
    pub try_end: i64,
    /// The instruction index the handler starts at.
    pub handler_start: i64,
    /// The instruction index after the handler.
    pub handler_end: i64,
}

fn exception_handler_info(handler: &HandlerExceptionHandler) -> ExceptionHandlerInfo {
    use hao::dotnet::il::HandlerKind;
    ExceptionHandlerInfo {
        kind: match &handler.kind {
            HandlerKind::Catch(ty) => super::cfg::CfgHandler::Catch(ty.full_name()),
            HandlerKind::Filter(start) => super::cfg::CfgHandler::Filter {
                filter_start: start.0 as i64,
            },
            HandlerKind::Finally => super::cfg::CfgHandler::Finally,
            HandlerKind::Fault => super::cfg::CfgHandler::Fault,
        },
        try_start: handler.try_start.0 as i64,
        try_end: handler.try_end.0 as i64,
        handler_start: handler.handler_start.0 as i64,
        handler_end: handler.handler_end.0 as i64,
    }
}

pub(super) use hao::dotnet::il::ExceptionHandler as HandlerExceptionHandler;

/// The opcode-level queries, free functions over the reflected `OpCode` enum
/// (a reflected value has no owned Rust value to hang a method on).
/// Methods of the reflected `il::WrittenIlOffsets`, which the shape walk
/// registers. Scripts name an instruction by its index, and the position
/// one past the last instruction by the instruction count.
pub(super) fn register_written_offsets(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<WrittenIlOffsets>()
        // The offset instruction `index` is written at, or the code size
        // for the index one past the last instruction; `none` further out.
        .named_method(
            "offset_of",
            &["index"],
            |offsets: &WrittenIlOffsets, index: usize| offsets.offset_of(Label(index)),
        )
        // The index of the instruction that starts exactly at `offset`.
        .named_method(
            "instruction_at",
            &["offset"],
            |offsets: &WrittenIlOffsets, offset: u32| offsets.instruction_at(offset),
        )
        // As `instruction_at`, and the instruction count for the code size:
        // the inverse of `offset_of`.
        .named_method(
            "label_at",
            &["offset"],
            |offsets: &WrittenIlOffsets, offset: u32| -> Option<usize> {
                offsets.label_at(offset).map(|label| label.0)
            },
        );
}

fn register_opcode_functions(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        // The opcode's ILAsm mnemonic (`"ldc.i4.s"`).
        .named_function("opcode_name", &["opcode"], |opcode: OpCode| -> String {
            opcode.name().to_string()
        })
        // Its numeric value: the one or two bytes it is encoded as.
        .named_function("opcode_value", &["opcode"], |opcode: OpCode| -> i64 {
            i64::from(opcode.value())
        })
        // How control leaves it: next, a branch, a conditional branch, a
        // return, a throw, a call, a break, or meta (a prefix or `nop`).
        .named_function(
            "opcode_flow_control",
            &["opcode"],
            |opcode: OpCode| -> OpcodeFlow { opcode.flow_control().into() },
        )
        // The kind of operand it takes, as the reflected `dotnet::OperandType`
        // (`None`, `Branch`, `Method`, `Type`, `String`, ...).
        .named_function(
            "opcode_operand_type",
            &["opcode"],
            |opcode: OpCode| -> hao::dotnet::il::OperandType { opcode.operand_type() },
        )
        // How many values it pops and pushes, each `none` when it depends on
        // the operand (a `call`'s).
        .named_function(
            "opcode_stack_behaviour",
            &["opcode"],
            |opcode: OpCode| -> OpcodeStack {
                let behaviour = opcode.stack_behaviour();
                OpcodeStack {
                    pop: behaviour.pop.map(i64::from),
                    push: behaviour.push.map(i64::from),
                }
            },
        )
        // The opcode with this numeric value (see `opcode_value`), or `none`.
        .named_function(
            "opcode_from_value",
            &["value"],
            |value: u16| -> Option<OpCode> { OpCode::from_repr(value) },
        );
    dotnet.ty::<hao::dotnet::il::OperandType>();
}

/// `System.Console::WriteLine`: a well-known method's full name.
pub(super) fn well_known_method_name(m: AnyWellKnownMethod) -> String {
    well_known_name(m.0)
}

/// The qualified name of a well-known BCL method, `Namespace.Type::Method`.
pub(super) fn well_known_name(m: WellKnownMethod) -> String {
    let (ns, ty) = m.declaring().full_name();
    if ns.is_empty() {
        format!("{ty}::{}", m.method_name())
    } else {
        format!("{ns}.{ty}::{}", m.method_name())
    }
}

#[cfg(test)]
mod tests {
    use hao::dotnet::il::{Emitter, HandlerKind, Label, OpCode, Operand, SlotAccess};
    use hao::dotnet::signature::TypeSig;

    use super::insert_body;

    #[test]
    fn an_inserted_body_brings_its_exception_handlers_and_locals() {
        let mut host = Emitter::build(|e| {
            let flag = e.declare_local(TypeSig::INT32);
            e.try_finally(
                |e| {
                    e.ldloc(flag).pop();
                },
                |e| {
                    e.op(OpCode::Nop);
                },
            );
            e.ret();
        });
        let host_handler = host.exception_handlers[0].clone();
        let snippet = Emitter::build(|e| {
            let total = e.declare_local(TypeSig::INT64);
            e.try_finally(
                |e| {
                    e.ldloc(total).pop();
                },
                |e| {
                    e.op(OpCode::Nop);
                },
            );
        });
        let snippet_handler = snippet.exception_handlers[0].clone();
        let snippet_len = snippet.instructions.len();

        // Inside the host's `try`, before its `pop`.
        assert_eq!(insert_body(&mut host, 1, &snippet), Ok(snippet_len));

        assert_eq!(host.locals, [TypeSig::INT32, TypeSig::INT64]);
        assert_eq!(
            host.instructions[1].local_access(),
            Some((SlotAccess::Load, 1))
        );
        // The snippet's handler is listed first (innermost), moved by 1.
        let [inner, outer] = host.exception_handlers.as_slice() else {
            panic!("{:?}", host.exception_handlers);
        };
        assert_eq!(inner.kind, HandlerKind::Finally);
        assert_eq!(inner.try_start, Label(snippet_handler.try_start.0 + 1));
        assert_eq!(inner.handler_end, Label(snippet_handler.handler_end.0 + 1));
        // The host's handler still covers its own code, around the snippet.
        assert_eq!(outer.try_start, host_handler.try_start);
        assert_eq!(outer.try_end, Label(host_handler.try_end.0 + snippet_len));
        // The snippet's `leave` lands on the host's `pop`, which followed it.
        let leave = &host.instructions[3];
        assert_eq!(leave.opcode, OpCode::Leave);
        assert_eq!(leave.operand, Operand::Target(Label(1 + snippet_len)));
    }

    #[test]
    fn too_many_locals_together_is_an_error_that_changes_nothing() {
        let many = |count: usize| {
            Emitter::build(|e| {
                for _ in 0..count {
                    e.declare_local(TypeSig::INT32);
                }
                e.ldloc(0).pop().ret();
            })
        };
        let mut host = many(40_000);
        let before = host.clone();
        assert!(insert_body(&mut host, 0, &many(40_000)).is_err());
        assert_eq!(host, before);
    }
}
