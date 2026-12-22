//! `std::re::asm::x86`: x86/x64 disassembly and assembly, backed by
//! [iced-x86](https://docs.rs/iced-x86).
//!
//! ```text
//! let insns = std::re::asm::x86::decode(64, bytes, 0x1000);
//! for insn in insns { io::println("{}", insn); }
//! let bytes = std::re::asm::x86::encode(64, insns, 0x1000).unwrap();
//! ```

use std::collections::HashMap;
use std::sync::LazyLock;

use iced_x86::{
    Code, Decoder, DecoderOptions, Encoder, Formatter as IcedFormatter, GasFormatter, Instruction,
    IntelFormatter, MasmFormatter, MemoryOperand, NasmFormatter, Register as IcedRegister,
};
use xur_resolve::NativeTypeId;
use xur_runtime::convert::into_value;
use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{
    Context, OneOf, OptionalArg, Raise, Registry, RunResult, RuntimeError, TypeDesc, Value,
    XurBytes, lock, one_of,
};

use crate::enum_arg::named_value;
use crate::error_text;

static CODE_MAP: LazyLock<HashMap<String, Code>> =
    LazyLock::new(|| Code::values().map(|c| (format!("{c:?}"), c)).collect());

static REG_MAP: LazyLock<HashMap<String, IcedRegister>> = LazyLock::new(|| {
    IcedRegister::values()
        .map(|r| {
            let name = format!("{r:?}");
            (name.to_uppercase(), r)
        })
        .collect()
});

/// The wrapped instruction — `Clone` + `Facet` so it can live as a native
/// value. `Display` delegates to iced-x86's MASM formatter so it shows
/// as readable assembly when printed.
#[derive(Clone, facet::Facet)]
#[facet(opaque)]
struct Insn(Instruction);

impl std::fmt::Display for Insn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut output = String::new();
        MasmFormatter::new().format(&self.0, &mut output);
        f.write_str(&output)
    }
}

pub(super) fn register(_registry: &Registry, asm: &mut ModuleBuilder<'_>) {
    let mut x86 = asm.submodule("x86");
    let (code, register) = register_enums(&mut x86);
    x86.ty::<Syntax>();

    x86.named_function(
        "decode",
        &["bitness", "data", "ip"],
        |bitness: i64, data: XurBytes, ip: OptionalArg<i64>| -> Raise<Vec<Insn>> {
            Raise(decode_insns(bitness, &data, ip.0))
        },
    )
    .named_function(
        "encode",
        &["bitness", "insns", "ip"],
        |bitness: i64, insns: Vec<Insn>, ip: OptionalArg<i64>| -> Raise<Result<Vec<u8>, String>> {
            Raise(encode_insns(bitness, &insns, ip.0))
        },
    )
    .named_function(
        "format",
        &["insn", "syntax"],
        |insn: Insn, syntax: OptionalArg<OneOf<SyntaxArg>>| -> Raise<String> {
            // An unknown syntax name is a mistake in the script: it raises.
            Raise(format_with(syntax, &insn.0))
        },
    )
    .raw_function_sig(
        "insn",
        RawSig::new()
            .param(
                "code",
                TypeDesc::union([TypeDesc::Native(code), TypeDesc::STR]),
            )
            .rest(
                "ops",
                TypeDesc::union([
                    TypeDesc::Native(register),
                    TypeDesc::STR,
                    TypeDesc::of::<i64>(),
                    TypeDesc::of::<MemOp>(),
                ]),
            )
            .returns(TypeDesc::of::<Result<Insn, String>>()),
        create_insn,
    )
    .raw_function_sig(
        "mem",
        RawSig::new()
            .param("base", TypeDesc::STR)
            .rest(
                "args",
                TypeDesc::union([TypeDesc::STR, TypeDesc::of::<i64>()]),
            )
            .returns(TypeDesc::of::<MemOp>()),
        create_mem,
    );

    x86.ty_named::<MemOp>("MemOp");
    register_insn(&mut x86);
}

/// Registers `Code` and `Register`, giving their ids.
fn register_enums(x86: &mut ModuleBuilder<'_>) -> (NativeTypeId, NativeTypeId) {
    let codes: Vec<(&str, i64)> = CODE_MAP
        .iter()
        .map(|(name, code)| (name.as_str(), *code as i64))
        .collect();
    let code = x86.repr_enum_type("Code", &codes);

    let regs: Vec<(&str, i64)> = REG_MAP
        .iter()
        .map(|(name, reg)| (name.as_str(), *reg as i64))
        .collect();
    let register = x86.repr_enum_type("Register", &regs);
    (code, register)
}

// ── decode ──────────────────────────────────────────────────────────

/// `x86::decode(bitness, bytes, ip?)` → list of `Instruction`.
///
/// `bitness` is 16, 32 or 64. `ip` defaults to 0.
fn decode_insns(bitness: i64, data: &XurBytes, ip: Option<i64>) -> RunResult<Vec<Insn>> {
    let bitness = validate_bitness(bitness)?;
    let ip = match ip {
        Some(ip) => u64::try_from(ip)
            .map_err(|_| RuntimeError::new(format!("{ip} is not a valid address")))?,
        None => 0,
    };
    let bytes = lock(&data.0);
    let decoder = Decoder::with_ip(bitness, &bytes, ip, DecoderOptions::NONE);
    Ok(decoder.into_iter().map(Insn).collect())
}

// ── encode ──────────────────────────────────────────────────────────

/// `x86::encode(bitness, instructions, ip?)` → `Result<bytes, str>`.
///
/// Re-encodes the instructions at the given `ip` (default 0).
fn encode_insns(
    bitness: i64,
    insns: &[Insn],
    ip: Option<i64>,
) -> RunResult<Result<Vec<u8>, String>> {
    let bitness = validate_bitness(bitness)?;
    let mut rip = match ip {
        Some(ip) => u64::try_from(ip)
            .map_err(|_| RuntimeError::new(format!("{ip} is not a valid address")))?,
        None => 0,
    };
    let mut encoder = Encoder::new(bitness);
    for insn in insns {
        match encoder.encode(&insn.0, rip) {
            Ok(len) => rip += len as u64,
            Err(e) => return Ok(Err(error_text(e))),
        }
    }
    Ok(Ok(encoder.take_buffer()))
}

// ── format ──────────────────────────────────────────────────────────

/// The assembler dialect an instruction is formatted in.
#[derive(Clone, Copy, PartialEq, Eq, facet::Facet)]
#[repr(u8)]
pub enum Syntax {
    /// Microsoft's assembler: `mov rax,[rbx+8]`.
    Masm,
    /// Intel's own: `mov rax, qword ptr [rbx+8]`.
    Intel,
    /// The Netwide Assembler: `mov rax,[rbx+8]`.
    Nasm,
    /// The GNU assembler (AT&T): `mov 8(%rbx),%rax`.
    Gas,
}

one_of! {
    /// The syntax `format` writes in: a `Syntax`, or one of [`SYNTAX_NAMES`]
    /// as a string.
    enum SyntaxArg {
        Syntax(Syntax),
        Name(String),
    }
}

/// The strings `format` takes for a syntax.
const SYNTAX_NAMES: [(&str, Syntax); 5] = [
    ("masm", Syntax::Masm),
    ("intel", Syntax::Intel),
    ("nasm", Syntax::Nasm),
    ("gas", Syntax::Gas),
    ("att", Syntax::Gas),
];

/// `insn` as text in `syntax`, MASM when none is given.
fn format_with(syntax: OptionalArg<OneOf<SyntaxArg>>, insn: &Instruction) -> RunResult<String> {
    let syntax = match syntax.0.map(|syntax| syntax.0) {
        None => Syntax::Masm,
        Some(SyntaxArg::Syntax(syntax)) => syntax,
        Some(SyntaxArg::Name(name)) => named_value("syntax", &name, &SYNTAX_NAMES)?,
    };
    let mut output = String::new();
    match syntax {
        Syntax::Intel => IntelFormatter::new().format(insn, &mut output),
        Syntax::Nasm => NasmFormatter::new().format(insn, &mut output),
        Syntax::Masm => MasmFormatter::new().format(insn, &mut output),
        Syntax::Gas => GasFormatter::new().format(insn, &mut output),
    }
    Ok(output)
}

// ── Instruction type ────────────────────────────────────────────────

fn register_insn(x86: &mut ModuleBuilder<'_>) {
    x86.ty_named::<Insn>("Instruction")
        // ── address & size ──
        .method("ip", |insn: &Insn| insn.0.ip())
        .method("next_ip", |insn: &Insn| insn.0.next_ip())
        .method("len", |insn: &Insn| insn.0.len() as u64)
        .method("is_invalid", |insn: &Insn| insn.0.is_invalid())
        // ── opcode ──
        .method("mnemonic", |insn: &Insn| format!("{:?}", insn.0.mnemonic()))
        .method("code", |insn: &Insn| format!("{:?}", insn.0.code()))
        // ── operands ──
        .method("op_count", |insn: &Insn| insn.0.op_count())
        .named_method("op_kind", &["n"], |insn: &Insn, n: u32| -> Raise<String> {
            Raise(
                insn.0
                    .try_op_kind(n)
                    .map(|kind| format!("{kind:?}"))
                    .map_err(|_| no_operand(&insn.0, n)),
            )
        })
        .named_method(
            "op_register",
            &["n"],
            |insn: &Insn, n: u32| -> Raise<String> {
                Raise(
                    insn.0
                        .try_op_register(n)
                        .map(|register| format!("{register:?}"))
                        .map_err(|_| no_operand(&insn.0, n)),
                )
            },
        )
        .named_method("immediate", &["n"], |insn: &Insn, n: u32| {
            insn.0.try_immediate(n).unwrap_or(0)
        })
        .method("near_branch_target", |insn: &Insn| {
            insn.0.near_branch_target()
        })
        // ── memory operand ──
        .method("memory_base", |insn: &Insn| {
            format!("{:?}", insn.0.memory_base())
        })
        .method("memory_index", |insn: &Insn| {
            format!("{:?}", insn.0.memory_index())
        })
        .method("memory_index_scale", |insn: &Insn| {
            insn.0.memory_index_scale()
        })
        .method("memory_displacement", |insn: &Insn| {
            insn.0.memory_displacement64()
        })
        .method("memory_segment", |insn: &Insn| {
            format!("{:?}", insn.0.memory_segment())
        })
        .method("memory_size", |insn: &Insn| {
            format!("{:?}", insn.0.memory_size())
        })
        .method("is_ip_rel_memory_operand", |insn: &Insn| {
            insn.0.is_ip_rel_memory_operand()
        })
        .method("ip_rel_memory_address", |insn: &Insn| {
            insn.0.ip_rel_memory_address()
        })
        // ── control flow ──
        .method("flow_control", |insn: &Insn| {
            format!("{:?}", insn.0.flow_control())
        })
        .method("is_privileged", |insn: &Insn| insn.0.is_privileged())
        .method("is_stack_instruction", |insn: &Insn| {
            insn.0.is_stack_instruction()
        })
        .method("stack_pointer_increment", |insn: &Insn| {
            insn.0.stack_pointer_increment()
        })
        // ── prefixes ──
        .method("has_lock_prefix", |insn: &Insn| insn.0.has_lock_prefix())
        .method("has_rep_prefix", |insn: &Insn| insn.0.has_rep_prefix())
        .method("has_repe_prefix", |insn: &Insn| insn.0.has_repe_prefix())
        .method("has_repne_prefix", |insn: &Insn| insn.0.has_repne_prefix())
        .method("segment_prefix", |insn: &Insn| {
            format!("{:?}", insn.0.segment_prefix())
        })
        // ── formatting ──
        .named_method(
            "format",
            &["syntax"],
            |insn: &Insn, syntax: OptionalArg<OneOf<SyntaxArg>>| -> Raise<String> {
                Raise(format_with(syntax, &insn.0))
            },
        );
}

// ── instruction construction ────────────────────────────────────────

/// `x86::insn(code, ops...)` → `Result<Instruction, str>`.
///
/// Builds an instruction from a `Code` name and 0–4 operands.
/// Operands can be register names (strings like `"RAX"`), integers, or
/// memory operands built with `x86::mem(...)`.
fn create_insn(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let (code, ops) = match args.split_first() {
        Some((Value::Str(name), rest)) => (parse_code(name)?, rest),
        Some((Value::Int(n), rest)) => (
            int_to_code(
                n.to_i64()
                    .ok_or_else(|| RuntimeError::new(format!("{n} is not a valid Code")))?,
            )?,
            rest,
        ),
        Some((Value::Adt(adt), rest)) => {
            let v = cx
                .repr_value(adt.ctor)
                .ok_or_else(|| RuntimeError::new("expected a Code enum value"))?;
            (int_to_code(v)?, rest)
        }
        _ => {
            return Err(RuntimeError::new(
                "`insn` takes a Code (name or enum) and 0–4 operands",
            ));
        }
    };
    let insn = match ops.len() {
        0 => Ok(Instruction::with(code)),
        1 => build1(cx, code, &ops[0]),
        2 => build2(cx, code, &ops[0], &ops[1]),
        3 => build3(cx, code, &ops[0], &ops[1], &ops[2]),
        _ => {
            return Err(RuntimeError::new(
                "`insn` supports at most 3 operands for now",
            ));
        }
    };
    match insn {
        Ok(i) => {
            let value = into_value(cx, Insn(i))?;
            Ok(crate::result(cx, Ok(value)))
        }
        Err(e) => Ok(crate::result(cx, Err(e.into_message()))),
    }
}

/// A memory operand wrapper for passing through Xur.
#[derive(Clone, facet::Facet)]
#[facet(opaque)]
struct MemOp(MemoryOperand);

impl std::fmt::Display for MemOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let m = &self.0;
        write!(f, "[{:?}", m.base)?;
        if m.index != IcedRegister::None {
            write!(f, "+{:?}*{}", m.index, m.scale)?;
        }
        if m.displacement != 0 {
            write!(f, "+{:#x}", m.displacement)?;
        }
        write!(f, "]")
    }
}

/// `x86::mem(base)` or `x86::mem(base, index, scale, displacement)`.
fn create_mem(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let mem = match args {
        [Value::Str(base)] => MemoryOperand::with_base(parse_reg(base)?),
        [Value::Str(base), Value::Int(disp)] => MemoryOperand::with_base_displ(
            parse_reg(base)?,
            disp.to_i64().ok_or_else(|| {
                RuntimeError::new(format!("{disp} does not fit in an i64 displacement"))
            })?,
        ),
        [
            Value::Str(base),
            Value::Str(index),
            Value::Int(scale),
            Value::Int(disp),
        ] => MemoryOperand::with_base_index_scale_displ_size(
            parse_reg(base)?,
            parse_reg(index)?,
            scale
                .to_u32()
                .filter(|scale| matches!(scale, 1 | 2 | 4 | 8))
                .ok_or_else(|| {
                    RuntimeError::new(format!("{scale} is not a scale: use 1, 2, 4 or 8"))
                })?,
            disp.to_i64().ok_or_else(|| {
                RuntimeError::new(format!("{disp} does not fit in an i64 displacement"))
            })?,
            1,
        ),
        _ => {
            return Err(RuntimeError::new(
                "`mem` takes (base), (base, disp), or (base, index, scale, disp)",
            ));
        }
    };
    into_value(cx, MemOp(mem))
}

/// An operand as seen by the instruction builder.
enum Operand {
    Reg(IcedRegister),
    Imm(i64),
    Mem(MemoryOperand),
}

fn parse_operand(cx: &dyn Context, value: &Value) -> RunResult<Operand> {
    match value {
        Value::Str(s) => Ok(Operand::Reg(parse_reg(s)?)),
        Value::Int(n) => Ok(Operand::Imm(n.to_i64().ok_or_else(|| {
            RuntimeError::new(format!("{n} does not fit in an i64 immediate"))
        })?)),
        Value::Adt(adt) => {
            let v = cx
                .repr_value(adt.ctor)
                .ok_or_else(|| RuntimeError::new("enum operand has no repr value"))?;
            Ok(Operand::Reg(int_to_reg(v)?))
        }
        Value::Native(obj) => {
            if let Some(m) = obj.with(|m: &MemOp| m.0) {
                return Ok(Operand::Mem(m));
            }
            Err(RuntimeError::new(
                "operand must be a register, integer, or memory operand",
            ))
        }
        _ => Err(RuntimeError::new(
            "operand must be a register, integer, or memory operand",
        )),
    }
}

fn build1(cx: &dyn Context, code: Code, op0: &Value) -> RunResult<Instruction> {
    match parse_operand(cx, op0)? {
        Operand::Reg(r) => Instruction::with1(code, r).map_err(iced_err),
        Operand::Imm(n) => Instruction::with1::<i32>(code, imm32(n)?).map_err(iced_err),
        Operand::Mem(m) => Instruction::with1(code, m).map_err(iced_err),
    }
}

fn build2(cx: &dyn Context, code: Code, op0: &Value, op1: &Value) -> RunResult<Instruction> {
    let a = parse_operand(cx, op0)?;
    let b = parse_operand(cx, op1)?;
    match (a, b) {
        (Operand::Reg(r0), Operand::Reg(r1)) => Instruction::with2(code, r0, r1),
        (Operand::Reg(r), Operand::Imm(n)) => Instruction::with2::<_, i64>(code, r, n),
        (Operand::Reg(r), Operand::Mem(m)) => Instruction::with2(code, r, m),
        (Operand::Mem(m), Operand::Reg(r)) => Instruction::with2(code, m, r),
        (Operand::Mem(m), Operand::Imm(n)) => Instruction::with2::<_, i32>(code, m, imm32(n)?),
        (Operand::Imm(a), Operand::Imm(b)) => {
            Instruction::with2::<i32, i32>(code, imm32(a)?, imm32(b)?)
        }
        (Operand::Imm(n), Operand::Reg(r)) => Instruction::with2::<i32, _>(code, imm32(n)?, r),
        _ => return Err(RuntimeError::new("unsupported operand combination")),
    }
    .map_err(iced_err)
}

fn build3(
    cx: &dyn Context,
    code: Code,
    op0: &Value,
    op1: &Value,
    op2: &Value,
) -> RunResult<Instruction> {
    let a = parse_operand(cx, op0)?;
    let b = parse_operand(cx, op1)?;
    let c = parse_operand(cx, op2)?;
    match (a, b, c) {
        (Operand::Reg(r0), Operand::Reg(r1), Operand::Reg(r2)) => {
            Instruction::with3(code, r0, r1, r2)
        }
        (Operand::Reg(r0), Operand::Reg(r1), Operand::Imm(n)) => {
            Instruction::with3::<_, _, i32>(code, r0, r1, imm32(n)?)
        }
        (Operand::Reg(r0), Operand::Mem(m), Operand::Reg(r2)) => {
            Instruction::with3(code, r0, m, r2)
        }
        (Operand::Reg(r0), Operand::Mem(m), Operand::Imm(n)) => {
            Instruction::with3::<_, _, i32>(code, r0, m, imm32(n)?)
        }
        (Operand::Mem(m), Operand::Reg(r1), Operand::Reg(r2)) => {
            Instruction::with3(code, m, r1, r2)
        }
        (Operand::Mem(m), Operand::Reg(r1), Operand::Imm(n)) => {
            Instruction::with3::<_, _, i32>(code, m, r1, imm32(n)?)
        }
        _ => return Err(RuntimeError::new("unsupported 3-operand combination")),
    }
    .map_err(iced_err)
}

/// `value` as a 32-bit immediate, signed or unsigned.
fn imm32(value: i64) -> RunResult<i32> {
    i32::try_from(value)
        .or_else(|_| u32::try_from(value).map(|unsigned| unsigned.cast_signed()))
        .map_err(|_| RuntimeError::new(format!("{value} does not fit in a 32-bit immediate")))
}

/// The error for operand number `n` of an instruction with fewer operands.
fn no_operand(insn: &Instruction, n: u32) -> RuntimeError {
    RuntimeError::new(format!(
        "no operand {n}: the instruction has {} operand(s)",
        insn.op_count()
    ))
}

fn iced_err(e: iced_x86::IcedError) -> RuntimeError {
    RuntimeError::new(error_text(e))
}

fn parse_code(name: &str) -> RunResult<Code> {
    CODE_MAP
        .get(name)
        .copied()
        .ok_or_else(|| RuntimeError::new(format!("unknown Code `{name}`")))
}

fn int_to_code(n: i64) -> RunResult<Code> {
    usize::try_from(n)
        .ok()
        .and_then(|n| Code::try_from(n).ok())
        .ok_or_else(|| RuntimeError::new(format!("invalid Code value `{n}`")))
}

fn int_to_reg(n: i64) -> RunResult<IcedRegister> {
    usize::try_from(n)
        .ok()
        .and_then(|n| IcedRegister::try_from(n).ok())
        .ok_or_else(|| RuntimeError::new(format!("invalid Register value `{n}`")))
}

fn parse_reg(name: &str) -> RunResult<IcedRegister> {
    REG_MAP
        .get(&name.to_uppercase())
        .copied()
        .ok_or_else(|| RuntimeError::new(format!("unknown register `{name}`")))
}

// ── helpers ─────────────────────────────────────────────────────────

fn validate_bitness(b: i64) -> RunResult<u32> {
    match b {
        16 | 32 | 64 => Ok(b as u32),
        _ => Err(RuntimeError::new(format!(
            "bitness must be 16, 32 or 64, got {b}"
        ))),
    }
}
