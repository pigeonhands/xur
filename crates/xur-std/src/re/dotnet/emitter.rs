use std::sync::{Arc, Mutex};

use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OneOf, Raise, RuntimeError, XurStr, one_of};

use hao::dotnet::il::{
    Document, Instruction, MemberToken, MethodBody, OpCode, Operand, SourceSpan,
};
use xur_runtime::RunResult;

use super::{DotnetEmitter, DotnetField, DotnetMethodBody, DotnetToken, DotnetTypeSig};

one_of! {
    /// The field a field instruction names: one of the module's own fields, or a
    /// member token (an imported field, such as
    /// `module.import_well_known_field(StringField::Empty)`).
    pub(super) enum FieldArg as "FieldRef" {
        Def(DotnetField),
        Token(DotnetToken),
    }
}

impl FieldArg {
    fn token(self) -> MemberToken {
        match self {
            FieldArg::Def(field) => field.0.into(),
            FieldArg::Token(token) => token.0,
        }
    }
}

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
            |e: &DotnetEmitter, field: OneOf<FieldArg>| {
                emit!(e).ldfld(field.0.token());
            },
        )
        .named_method(
            "stfld",
            &["field"],
            |e: &DotnetEmitter, field: OneOf<FieldArg>| {
                emit!(e).stfld(field.0.token());
            },
        )
        .named_method(
            "ldsfld",
            &["field"],
            |e: &DotnetEmitter, field: OneOf<FieldArg>| {
                emit!(e).ldsfld(field.0.token());
            },
        )
        .named_method(
            "stsfld",
            &["field"],
            |e: &DotnetEmitter, field: OneOf<FieldArg>| {
                emit!(e).stsfld(field.0.token());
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
        // --- Portable PDB debug info ---
        //
        // Record the source the body maps to as it is emitted; `write_pdb` then
        // turns it into a standalone `.pdb`. `set_document` names the source
        // file; each `sequence_point` maps the *next* instruction to a source
        // span (call it just before the instruction that starts a statement);
        // `hidden_sequence_point` marks a spot the debugger steps over.
        .named_method(
            "set_document",
            &["doc"],
            |e: &DotnetEmitter, doc: Document| {
                emit!(e).set_document(doc);
            },
        )
        .named_method(
            "sequence_point",
            &["span"],
            |e: &DotnetEmitter, span: SourceSpan| {
                emit!(e).sequence_point(span);
            },
        )
        .method("hidden_sequence_point", |e: &DotnetEmitter| {
            emit!(e).hidden_sequence_point();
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

    // Constructors for the reflected debug-model values the emitter consumes.
    // `document` names a C# source file (the common case; the language and hash
    // fields stay at their defaults). `source_span` builds a 1-based source
    // range; columns are 16-bit in the metadata, so oversized ones are clamped.
    il.named_function("document", &["name"], |name: XurStr| -> Document {
        Document::new(&*name)
    });
    il.named_function(
        "source_span",
        &["start_line", "start_column", "end_line", "end_column"],
        |start_line: u32, start_column: u32, end_line: u32, end_column: u32| -> SourceSpan {
            SourceSpan {
                start_line,
                start_column: start_column.min(u16::MAX as u32) as u16,
                end_line,
                end_column: end_column.min(u16::MAX as u32) as u16,
            }
        },
    );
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
