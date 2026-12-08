use std::sync::{Arc, Mutex};

use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Raise, RuntimeError, XurStr};

use hao::dotnet::il::{Instruction, MethodBody, OpCode, Operand};
use xur_runtime::RunResult;

use super::{DotnetEmitter, DotnetField, DotnetMethodBody, DotnetToken, DotnetTypeSig};

macro_rules! emit {
    ($e:expr) => {
        $e.0.lock().unwrap().as_mut().expect("emitter finished")
    };
}

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    let mut il = dotnet.submodule("il");
    il.function("emitter", || {
        DotnetEmitter(Arc::new(Mutex::new(Some(hao::dotnet::il::Emitter::new()))))
    });

    il.ty_named::<DotnetEmitter>("Emitter")
        .named_method("ldstr", &["s"], |e: &DotnetEmitter, s: String| {
            emit!(e).ldstr(&s);
        })
        .named_method(
            "call",
            &["token"],
            |e: &DotnetEmitter, token: DotnetToken| {
                emit!(e).call(token.0);
            },
        )
        .named_method(
            "callvirt",
            &["token"],
            |e: &DotnetEmitter, token: DotnetToken| {
                emit!(e).callvirt(token.0);
            },
        )
        .named_method(
            "newobj",
            &["token"],
            |e: &DotnetEmitter, token: DotnetToken| {
                emit!(e).newobj(token.0);
            },
        )
        .named_method(
            "ldfld",
            &["field"],
            |e: &DotnetEmitter, field: DotnetField| {
                emit!(e).ldfld(field.0.clone());
            },
        )
        .named_method(
            "stfld",
            &["field"],
            |e: &DotnetEmitter, field: DotnetField| {
                emit!(e).stfld(field.0.clone());
            },
        )
        .named_method(
            "ldsfld",
            &["field"],
            |e: &DotnetEmitter, field: DotnetField| {
                emit!(e).ldsfld(field.0.clone());
            },
        )
        .named_method(
            "stsfld",
            &["field"],
            |e: &DotnetEmitter, field: DotnetField| {
                emit!(e).stsfld(field.0.clone());
            },
        )
        // Any opcode without an operand, by its ILAsm name: `op("mul")`,
        // `op("conv.i8")`, `op("add")`.
        .named_method(
            "op",
            &["name"],
            |e: &DotnetEmitter, name: XurStr| -> Result<(), String> {
                let want = name.trim().to_ascii_lowercase();
                let op = (0..=0xFFu16)
                    .chain(0xFE00..=0xFEFF)
                    .filter_map(OpCode::from_repr)
                    .find(|op| op.name() == want)
                    .ok_or_else(|| format!("unknown opcode `{}`", name.trim()))?;
                if op.operand_type() != hao::dotnet::il::OperandType::None {
                    return Err(format!(
                        "`{want}` takes an operand: use its own method (ldarg, ldc_i4, call, ...)"
                    ));
                }
                emit!(e).op(op);
                Ok(())
            },
        )
        .named_method("ldc_i4", &["v"], |e: &DotnetEmitter, v: i64| {
            emit!(e).ldc_i4(v as i32);
        })
        .named_method("ldarg", &["i"], |e: &DotnetEmitter, i: i64| -> Raise<()> {
            Raise(index("argument", i).map(|i| {
                emit!(e).ldarg(i);
            }))
        })
        .named_method(
            "declare_local",
            &["ty"],
            |e: &DotnetEmitter, ty: DotnetTypeSig| -> i64 {
                i64::from(emit!(e).declare_local(ty.0))
            },
        )
        .named_method("ldloc", &["i"], |e: &DotnetEmitter, i: i64| -> Raise<()> {
            Raise(index("local", i).map(|i| {
                emit!(e).ldloc(i);
            }))
        })
        .named_method("stloc", &["i"], |e: &DotnetEmitter, i: i64| -> Raise<()> {
            Raise(index("local", i).map(|i| {
                emit!(e).stloc(i);
            }))
        })
        .named_method("ldloca", &["i"], |e: &DotnetEmitter, i: i64| -> Raise<()> {
            Raise(index("local", i).map(|i| {
                emit!(e).ldloca(i);
            }))
        })
        .method("ret", |e: &DotnetEmitter| {
            emit!(e).ret();
        })
        .method("pop", |e: &DotnetEmitter| {
            emit!(e).pop();
        })
        .method("dup", |e: &DotnetEmitter| {
            emit!(e).dup();
        })
        .method("ldnull", |e: &DotnetEmitter| {
            emit!(e).ldnull();
        })
        .method("finish", |e: &DotnetEmitter| -> Raise<DotnetMethodBody> {
            Raise(match e.0.lock().unwrap().take() {
                Some(emitter) => {
                    let body = emitter.finish();
                    check_locals(&body).map(|()| DotnetMethodBody(body))
                }
                None => Err(RuntimeError::new("emitter already finished")),
            })
        });
}

/// An argument or local index, which IL encodes in 16 bits.
fn index(what: &str, i: i64) -> RunResult<u16> {
    u16::try_from(i).map_err(|_| RuntimeError::new(format!("{i} is not a valid {what} index")))
}

/// The local an instruction loads, stores or takes the address of.
fn local_of(insn: &Instruction) -> Option<u16> {
    match insn.opcode {
        OpCode::Ldloc_0 | OpCode::Stloc_0 => Some(0),
        OpCode::Ldloc_1 | OpCode::Stloc_1 => Some(1),
        OpCode::Ldloc_2 | OpCode::Stloc_2 => Some(2),
        OpCode::Ldloc_3 | OpCode::Stloc_3 => Some(3),
        _ => match insn.operand {
            Operand::Local(i) => Some(i),
            _ => None,
        },
    }
}

/// Every local the body uses was declared, so the assembly is valid.
fn check_locals(body: &MethodBody) -> RunResult<()> {
    let declared = body.locals.len();
    match body.instructions.iter().find_map(|insn| {
        local_of(insn)
            .filter(|&i| usize::from(i) >= declared)
            .map(|i| (insn.opcode, i))
    }) {
        Some((opcode, i)) => Err(RuntimeError::new(format!(
            "`{}` uses local {i}, but only {declared} local(s) were declared (see declare_local)",
            opcode.name()
        ))),
        None => Ok(()),
    }
}
