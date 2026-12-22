//! Method bodies for scripts: their instructions (with byte offsets and the
//! tokens they refer to), editing them (`insert`, `insert_after`, `remove`,
//! `replace`, then `method.set_body`), rewriting their encodings
//! (`simplify_macros`, `optimize_macros`), the stack height at each
//! instruction, finding calls to a well-known method, and metadata tokens for
//! entries.

use facet::Facet;
use hao::dotnet::il::{
    CallKind, Const, Instruction, MemberToken, Operand, SlotAccess, instruction_offsets,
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
    /// For a call, how it dispatches: `static`/`instance`/`virtual`/`ctor`.
    pub call_kind: Option<String>,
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
fn project_call_arg(
    a: hao::dotnet::il::CallArg<'_>,
    body: &hao::dotnet::il::MethodBody,
    offsets: &[u32],
) -> CallArg {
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
                .filter_map(|i| info(body, offsets, i))
                .collect(),
        },
    }
}

/// The dispatch kind of a call instruction as a lowercase word.
pub(crate) fn call_kind_name(k: CallKind) -> &'static str {
    match k {
        CallKind::Static => "static",
        CallKind::Instance => "instance",
        CallKind::Virtual => "virtual",
        CallKind::Ctor => "ctor",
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

/// A member operand's name: `Ns.Type::Member`.
fn member_name(token_: &MemberToken) -> String {
    match token_ {
        MemberToken::Method(m) => {
            let g = m.get();
            let ty = g
                .declaring_type
                .upgrade()
                .map(|t| t.get().full_name())
                .unwrap_or_default();
            format!("{ty}::{}", g.name)
        }
        MemberToken::Field(f) => {
            let g = f.get();
            let ty = g
                .declaring_type
                .upgrade()
                .map(|t| t.get().full_name())
                .unwrap_or_default();
            format!("{ty}::{}", g.name)
        }
        MemberToken::MemberRef(mr) => {
            let g = mr.get();
            let class = g
                .parent
                .as_type()
                .map(|t| t.full_name())
                .unwrap_or_default();
            format!("{class}::{}", g.name)
        }
        MemberToken::TypeDef(t) => t.get().full_name(),
        MemberToken::TypeRef(t) => t.get().full_name(),
        MemberToken::TypeSpec(_) => "<typespec>".into(),
        MemberToken::MethodSpec(s) => s.get().method.name().to_string(),
    }
}

fn label(offsets: &[u32], index: usize) -> String {
    format!("IL_{:04x}", offsets.get(index).copied().unwrap_or(0))
}

/// The operand of `instr` as text, branch targets as byte offsets.
pub(super) fn operand_text(op: &Operand, offsets: &[u32]) -> String {
    match op {
        Operand::None => String::new(),
        Operand::Int32(v) => v.to_string(),
        Operand::Int64(v) => v.to_string(),
        Operand::Float32(v) => v.to_string(),
        Operand::Float64(v) => v.to_string(),
        Operand::Target(l) => label(offsets, l.0),
        Operand::Switch(targets) => {
            let labels: Vec<String> = targets.iter().map(|l| label(offsets, l.0)).collect();
            format!("({})", labels.join(", "))
        }
        Operand::Local(idx) => format!("V_{idx}"),
        Operand::Arg(idx) => format!("A_{idx}"),
        Operand::String(s) => format!("\"{s}\""),
        // A user string that isn't valid UTF-16, shown with the bad units replaced.
        Operand::RawString(units) => format!("\"{}\"", String::from_utf16_lossy(units)),
        Operand::Sig(_) => "<sig>".into(),
        Operand::Token(t) => member_name(t),
    }
}

pub(super) fn info(
    body: &hao::dotnet::il::MethodBody,
    offsets: &[u32],
    index: usize,
) -> Option<IlInstruction> {
    let instr = body.instructions.get(index)?;
    Some(IlInstruction {
        index: index as i64,
        offset: i64::from(offsets[index]),
        opcode: instr.opcode.to_string(),
        operand: operand_text(&instr.operand, offsets),
        token: match &instr.operand {
            Operand::Token(t) => Some(member_token(t)),
            _ => None,
        },
        target: match &instr.operand {
            Operand::Target(l) => offsets.get(l.0).map(|&o| i64::from(o)),
            _ => None,
        },
        is_call: instr.is_call(),
        call_kind: instr.call_kind().map(|k| call_kind_name(k).to_owned()),
        arg_count: instr.arg_count().map(|n| n as i64),
        const_value: instr.const_value(),
        local: slot_use(instr.local_access()),
        arg: slot_use(instr.arg_access()),
        is_pure: instr.opcode.is_pure(),
    })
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

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    // The opcode with an ILAsm mnemonic (`"ldc.i4.s"`, `"callvirt"`), or
    // `None` for a name no opcode has. Mnemonics are lower case, and the
    // prefixes keep their trailing dot (`"volatile."`).
    dotnet.named_function(
        "opcode",
        &["mnemonic"],
        |mnemonic: xur_runtime::XurStr| -> Option<OpCode> { OpCode::from_name(&mnemonic) },
    );
    // Reflected return types for the IL-analysis queries, so scripts can match
    // their variants (like `AssemblyLoadResult`, mod.rs).
    dotnet.ty::<Const>();
    dotnet.ty::<CallArg>();
    dotnet.ty_named::<IlInstruction>("Instruction");
    dotnet.ty::<SlotAccess>();
    dotnet.ty::<SlotUse>();
    dotnet
        .ty_named::<DotnetMethodBody>("MethodBody")
        .method("size", |b: &DotnetMethodBody| b.0.instructions.len() as i64)
        // `IL_xxxx: opcode operand`, one line per instruction.
        // The whole body as one listing: `.maxstack`, the `.locals`, each
        // instruction as `IL_xxxx: mnemonic operand`, and a `.try` line per
        // exception handler.
        .method("disassemble", |b: &DotnetMethodBody| b.0.disassemble())
        .method("instructions", |b: &DotnetMethodBody| -> Vec<String> {
            let offsets = instruction_offsets(&b.0.instructions);
            (0..b.0.instructions.len())
                .filter_map(|i| info(&b.0, &offsets, i))
                .map(|i| {
                    let label = format!("IL_{:04x}", i.offset);
                    if i.operand.is_empty() {
                        format!("{label}: {}", i.opcode)
                    } else {
                        format!("{label}: {} {}", i.opcode, i.operand)
                    }
                })
                .collect()
        })
        .named_method(
            "at",
            &["index"],
            |b: &DotnetMethodBody, index: i64| -> Option<IlInstruction> {
                let offsets = instruction_offsets(&b.0.instructions);
                usize::try_from(index)
                    .ok()
                    .and_then(|i| info(&b.0, &offsets, i))
            },
        )
        .method("list", |b: &DotnetMethodBody| -> Vec<IlInstruction> {
            let offsets = instruction_offsets(&b.0.instructions);
            (0..b.0.instructions.len())
                .filter_map(|i| info(&b.0, &offsets, i))
                .collect()
        })
        .method("offsets", |b: &DotnetMethodBody| -> Vec<i64> {
            instruction_offsets(&b.0.instructions)
                .into_iter()
                .map(i64::from)
                .collect()
        })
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
        // The arguments of the call at `index`, recovered by walking the stack
        // back over straight-line code: one `CallArg` per argument, in call
        // order (receiver first for instance calls). `None` if `index` is not a
        // call or the prefix can't be balanced.
        .named_method(
            "call_arguments",
            &["index"],
            |b: &DotnetMethodBody, index: i64| -> Option<Vec<CallArg>> {
                let offsets = instruction_offsets(&b.0.instructions);
                let args = b.0.call_arguments(usize::try_from(index).ok()?)?;
                Some(
                    args.into_iter()
                        .map(|a| project_call_arg(a, &b.0, &offsets))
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
                insert_body(&mut b.0, index, &other.0)?;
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
                insert_body(&mut b.0, index + 1, &other.0)?;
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
                    b.0.remove(index);
                }
                Ok(())
            },
        )
        // `count` instructions from `index` become `other`'s.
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
                let added = insert_body(&mut b.0, at, &other.0)?;
                for _ in 0..count {
                    b.0.remove(at + added);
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
                b.0.recompute_max_stack(returns_value).map_err(error_text)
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
            b.0.simplify_macros();
        })
        // Rewrites every instruction in its smallest encoding, branches included.
        .method_mut("optimize_macros", |b: &mut DotnetMethodBody| {
            b.0.optimize_macros();
        })
        // Uses the short form of every branch whose target is close enough,
        // and the long form of every other.
        .method_mut("optimize_branches", |b: &mut DotnetMethodBody| {
            b.0.optimize_branches();
        });
}

/// `System.Console::WriteLine`: a well-known method's full name.
pub(super) fn well_known_method_name(m: AnyWellKnownMethod) -> String {
    let m: WellKnownMethod = m.0;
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
