use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OneOf, Raise, RuntimeError, XurStr, lock, one_of};

use hao::dotnet::il::{
    Document, Instruction, MemberToken, MethodBody, OpCode, Operand, OperandType, SourceSpan,
};
use xur_runtime::RunResult;

use super::args::TypeArg;
use super::types::{DotnetEmitter, DotnetLabel, DotnetTypeDef, DotnetTypeRef, DotnetTypeSig};
use super::{DotnetField, DotnetMethodBody, DotnetMethodSig, DotnetToken};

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

one_of! {
    /// The type a type instruction names: one of the module's own types
    /// (`TypeDefEntry`), a type reference (`BaseTypeRef`, which also carries a
    /// constructed type such as an imported generic instance) or a member
    /// token that resolves to a type.
    pub(super) enum TypeTokenArg as "AnyTypeToken" {
        Def(DotnetTypeDef),
        Ref(DotnetTypeRef),
        Token(DotnetToken),
    }
}

impl TypeTokenArg {
    fn token(self) -> MemberToken {
        match self {
            TypeTokenArg::Def(ty) => ty.0.into(),
            TypeTokenArg::Ref(ty) => ty.0.into(),
            TypeTokenArg::Token(token) => token.0,
        }
    }
}

/// Runs `step` on the emitter under construction. An emitter that was
/// already finished has no body left to add to, which is the script's error.
fn with_emitter<R>(
    emitter: &DotnetEmitter,
    step: impl FnOnce(&mut hao::dotnet::il::Emitter) -> R,
) -> RunResult<R> {
    match lock(&emitter.0).as_mut() {
        Some(emitter) => Ok(step(emitter)),
        None => Err(RuntimeError::new("the emitter is already finished")),
    }
}

/// `with_emitter` for the steps that only append to the body.
fn emit(emitter: &DotnetEmitter, step: impl FnOnce(&mut hao::dotnet::il::Emitter)) -> Raise<()> {
    Raise(with_emitter(emitter, step))
}

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    let mut il = dotnet.submodule("il");
    il.function("emitter", DotnetEmitter::new);
    il.ty_named::<DotnetLabel>("EmitLabel");

    il.ty_named::<DotnetEmitter>("Emitter")
        .named_method("ldstr", &["s"], |e: &DotnetEmitter, s: String| {
            emit(e, |emitter| {
                emitter.ldstr(&s);
            })
        })
        .named_method(
            "call",
            &["token"],
            |e: &DotnetEmitter, token: DotnetToken| {
                emit(e, |emitter| {
                    emitter.call(token.0);
                })
            },
        )
        .named_method(
            "callvirt",
            &["token"],
            |e: &DotnetEmitter, token: DotnetToken| {
                emit(e, |emitter| {
                    emitter.callvirt(token.0);
                })
            },
        )
        .named_method(
            "newobj",
            &["token"],
            |e: &DotnetEmitter, token: DotnetToken| {
                emit(e, |emitter| {
                    emitter.newobj(token.0);
                })
            },
        )
        .named_method(
            "ldfld",
            &["field"],
            |e: &DotnetEmitter, field: OneOf<FieldArg>| {
                emit(e, |emitter| {
                    emitter.ldfld(field.0.token());
                })
            },
        )
        // Pushes the address of a field of the object on the stack.
        .named_method(
            "ldflda",
            &["field"],
            |e: &DotnetEmitter, field: OneOf<FieldArg>| {
                emit(e, |emitter| {
                    emitter.ldflda(field.0.token());
                })
            },
        )
        .named_method(
            "stfld",
            &["field"],
            |e: &DotnetEmitter, field: OneOf<FieldArg>| {
                emit(e, |emitter| {
                    emitter.stfld(field.0.token());
                })
            },
        )
        .named_method(
            "ldsfld",
            &["field"],
            |e: &DotnetEmitter, field: OneOf<FieldArg>| {
                emit(e, |emitter| {
                    emitter.ldsfld(field.0.token());
                })
            },
        )
        .named_method(
            "stsfld",
            &["field"],
            |e: &DotnetEmitter, field: OneOf<FieldArg>| {
                emit(e, |emitter| {
                    emitter.stsfld(field.0.token());
                })
            },
        )
        // Any opcode without an operand, as the reflected `dotnet::OpCode`:
        // `op(OpCode::Add)`, `op(OpCode::Conv_I8)`. One that takes an operand
        // raises: it has its own method (`ldarg`, `ldc_i4`, `call`, …).
        .named_method(
            "op",
            &["opcode"],
            |e: &DotnetEmitter, op: OpCode| -> Raise<()> {
                if op.operand_type() != OperandType::None {
                    return Raise(Err(RuntimeError::new(format!(
                        "`{}` takes an operand: use its own method (ldarg, ldc_i4, call, ...)",
                        op.name()
                    ))));
                }
                emit(e, |emitter| {
                    emitter.op(op);
                })
            },
        )
        .named_method("ldc_i4", &["v"], |e: &DotnetEmitter, v: i64| -> Raise<()> {
            Raise(
                i32::try_from(v)
                    .map_err(|_| {
                        RuntimeError::new(format!("{v} does not fit `ldc.i4` (use ldc_i8)"))
                    })
                    .and_then(|v| {
                        with_emitter(e, |emitter| {
                            emitter.ldc_i4(v);
                        })
                    }),
            )
        })
        .named_method("ldarg", &["i"], |e: &DotnetEmitter, i: i64| -> Raise<()> {
            Raise(index("argument", i).and_then(|i| {
                with_emitter(e, |emitter| {
                    emitter.ldarg(i);
                })
            }))
        })
        .named_method(
            "declare_local",
            &["ty"],
            |e: &DotnetEmitter, ty: DotnetTypeSig| -> Raise<i64> {
                Raise((|| {
                    let mut locals = lock(&e.1.locals);
                    if *locals >= MAX_LOCALS {
                        return Err(RuntimeError::new(format!(
                            "a body can declare at most {MAX_LOCALS} locals"
                        )));
                    }
                    let index = with_emitter(e, |emitter| i64::from(emitter.declare_local(ty.0)))?;
                    *locals += 1;
                    Ok(index)
                })())
            },
        )
        .named_method("ldloc", &["i"], |e: &DotnetEmitter, i: i64| -> Raise<()> {
            Raise(index("local", i).and_then(|i| {
                with_emitter(e, |emitter| {
                    emitter.ldloc(i);
                })
            }))
        })
        .named_method("stloc", &["i"], |e: &DotnetEmitter, i: i64| -> Raise<()> {
            Raise(index("local", i).and_then(|i| {
                with_emitter(e, |emitter| {
                    emitter.stloc(i);
                })
            }))
        })
        .named_method("ldloca", &["i"], |e: &DotnetEmitter, i: i64| -> Raise<()> {
            Raise(index("local", i).and_then(|i| {
                with_emitter(e, |emitter| {
                    emitter.ldloca(i);
                })
            }))
        })
        // Through an address on the stack: `ldind.*`/`stind.*` for a primitive,
        // pointer or reference, `ldobj`/`stobj` for a struct.
        .named_method(
            "load_indirect",
            &["pointee"],
            |e: &DotnetEmitter, pointee: DotnetTypeSig| {
                emit(e, |emitter| {
                    emitter.load_indirect(&pointee.0);
                })
            },
        )
        .named_method(
            "store_indirect",
            &["pointee"],
            |e: &DotnetEmitter, pointee: DotnetTypeSig| {
                emit(e, |emitter| {
                    emitter.store_indirect(&pointee.0);
                })
            },
        )
        .method("ret", |e: &DotnetEmitter| {
            emit(e, |emitter| {
                emitter.ret();
            })
        })
        .method("pop", |e: &DotnetEmitter| {
            emit(e, |emitter| {
                emitter.pop();
            })
        })
        .method("dup", |e: &DotnetEmitter| {
            emit(e, |emitter| {
                emitter.dup();
            })
        })
        .method("ldnull", |e: &DotnetEmitter| {
            emit(e, |emitter| {
                emitter.ldnull();
            })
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
                emit(e, |emitter| {
                    emitter.set_document(doc);
                })
            },
        )
        .named_method(
            "sequence_point",
            &["span"],
            |e: &DotnetEmitter, span: SourceSpan| {
                emit(e, |emitter| {
                    emitter.sequence_point(span);
                })
            },
        )
        .method("hidden_sequence_point", |e: &DotnetEmitter| {
            emit(e, |emitter| {
                emitter.hidden_sequence_point();
            })
        })
        // A new label, to branch to now and `mark` later (or earlier).
        .method("label", |e: &DotnetEmitter| -> Raise<DotnetLabel> {
            Raise(with_emitter(e, |emitter| {
                let mut marked = lock(&e.1.marked);
                marked.push(false);
                DotnetLabel {
                    emitter: e.1.id,
                    index: marked.len() - 1,
                    label: emitter.label(),
                }
            }))
        })
        // Points `label` at the next emitted instruction. A label names one
        // position, so marking it twice raises.
        .named_method(
            "mark",
            &["label"],
            |e: &DotnetEmitter, label: DotnetLabel| -> Raise<()> {
                Raise((|| {
                    own_label(e, &label)?;
                    let mut marked = lock(&e.1.marked);
                    if marked[label.index] {
                        return Err(RuntimeError::new("the label is already marked"));
                    }
                    with_emitter(e, |emitter| emitter.mark(label.label))?;
                    marked[label.index] = true;
                    Ok(())
                })())
            },
        )
        // A branch (`OpCode::Br`, `Brtrue`, `Beq`, `Leave`, ...) to `label`,
        // which may be marked later. Either the short or the long form is
        // fine: writing widens a short one whose target is out of range.
        .named_method(
            "branch",
            &["opcode", "label"],
            |e: &DotnetEmitter, opcode: OpCode, label: DotnetLabel| -> Raise<()> {
                Raise((|| {
                    own_label(e, &label)?;
                    match opcode.operand_type() {
                        OperandType::Branch | OperandType::ShortBranch => {}
                        _ => {
                            return Err(RuntimeError::new(format!(
                                "`{}` is not a branch",
                                opcode.name()
                            )));
                        }
                    }
                    with_emitter(e, |emitter| {
                        emitter.branch(opcode, label.label);
                    })
                })())
            },
        )
        .named_method("ldc_i8", &["v"], |e: &DotnetEmitter, v: i64| {
            emit(e, |emitter| {
                emitter.ldc_i8(v);
            })
        })
        .named_method("ldc_r4", &["v"], |e: &DotnetEmitter, v: f32| {
            emit(e, |emitter| {
                emitter.ldc_r4(v);
            })
        })
        // Calls the function pointer on top of the stack, above the
        // arguments, with this signature.
        .named_method(
            "calli",
            &["signature"],
            |e: &DotnetEmitter, signature: DotnetMethodSig| {
                emit(e, |emitter| {
                    emitter.calli(signature.0);
                })
            },
        )
        .named_method("ldc_r8", &["v"], |e: &DotnetEmitter, v: f64| {
            emit(e, |emitter| {
                emitter.ldc_r8(v);
            })
        })
        .named_method("starg", &["i"], |e: &DotnetEmitter, i: i64| -> Raise<()> {
            Raise(index("argument", i).and_then(|i| {
                with_emitter(e, |emitter| {
                    emitter.starg(i);
                })
            }))
        })
        .named_method("ldarga", &["i"], |e: &DotnetEmitter, i: i64| -> Raise<()> {
            Raise(index("argument", i).and_then(|i| {
                with_emitter(e, |emitter| {
                    emitter.ldarga(i);
                })
            }))
        })
        // --- Instructions that name a type ---
        //
        // Each takes a type as a definition (`TypeDefEntry`), a reference
        // (`BaseTypeRef`, including a constructed type such as an imported
        // generic instance) or a member token.
        //
        // Allocates a one-dimensional array of the element type.
        .named_method(
            "newarr",
            &["element_type"],
            |e: &DotnetEmitter, element_type: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.newarr(element_type.0.token());
                })
            },
        )
        // Casts the reference on the stack to the type, throwing on failure.
        .named_method(
            "castclass",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.castclass(ty.0.token());
                })
            },
        )
        // Tests the reference on the stack against the type, yielding the
        // reference or null.
        .named_method(
            "isinst",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.isinst(ty.0.token());
                })
            },
        )
        // Boxes the value on the stack as the type.
        .named_method(
            "box",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.box_(ty.0.token());
                })
            },
        )
        // Unboxes the boxed value to a managed pointer to it.
        .named_method(
            "unbox",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.unbox(ty.0.token());
                })
            },
        )
        // Unboxes the boxed value, or casts a reference, to the type's value.
        .named_method(
            "unbox_any",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.unbox_any(ty.0.token());
                })
            },
        )
        // Pushes the runtime handle of a type, field or method.
        .named_method(
            "ldtoken",
            &["member"],
            |e: &DotnetEmitter, member: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.ldtoken(member.0.token());
                })
            },
        )
        // Initialises the value type at the address on the stack to all zero.
        .named_method(
            "initobj",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.initobj(ty.0.token());
                })
            },
        )
        // Loads a value of the type from the address on the stack.
        .named_method(
            "ldobj",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.ldobj(ty.0.token());
                })
            },
        )
        // Stores the value on the stack to the address beneath it.
        .named_method(
            "stobj",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.stobj(ty.0.token());
                })
            },
        )
        // Loads the element of the type from an array and index.
        .named_method(
            "ldelem",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.ldelem(ty.0.token());
                })
            },
        )
        // Loads the address of the element of the type from an array and index.
        .named_method(
            "ldelema",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.ldelema(ty.0.token());
                })
            },
        )
        // Stores a value to the element of the type of an array and index.
        .named_method(
            "stelem",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.stelem(ty.0.token());
                })
            },
        )
        // Pushes the size in bytes of the value type.
        .named_method(
            "sizeof",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.emit(Instruction::new(
                        OpCode::Sizeof,
                        Operand::Token(ty.0.token()),
                    ));
                })
            },
        )
        // The prefix that makes the following `callvirt` dispatch through the
        // type, for a call on a generic parameter's value.
        .named_method(
            "constrained",
            &["ty"],
            |e: &DotnetEmitter, ty: OneOf<TypeTokenArg>| {
                emit(e, |emitter| {
                    emitter.emit(Instruction::new(
                        OpCode::Constrained,
                        Operand::Token(ty.0.token()),
                    ));
                })
            },
        )
        // Pushes a pointer to the method (`ldftn`), or to its most derived
        // override for the object on the stack (`ldvirtftn`).
        .named_method(
            "ldftn",
            &["method"],
            |e: &DotnetEmitter, method: DotnetToken| {
                emit(e, |emitter| {
                    emitter.ldftn(method.0);
                })
            },
        )
        .named_method(
            "ldvirtftn",
            &["method"],
            |e: &DotnetEmitter, method: DotnetToken| {
                emit(e, |emitter| {
                    emitter.ldvirtftn(method.0);
                })
            },
        )
        // A `switch` over the labels: the value on the stack indexes into them,
        // and control falls through when it is out of range.
        .named_method(
            "switch",
            &["labels"],
            |e: &DotnetEmitter, labels: Vec<DotnetLabel>| -> Raise<()> {
                Raise((|| {
                    for label in &labels {
                        own_label(e, label)?;
                    }
                    let targets = labels.into_iter().map(|label| label.label).collect();
                    with_emitter(e, |emitter| {
                        emitter.switch(targets);
                    })
                })())
            },
        )
        // --- Exception regions ---
        //
        // Each marks a region by the labels bounding its `try` and handler (and,
        // for a filter, the start of the filter clause). Mark the labels at the
        // instructions that open and close each range; a label left unmarked is
        // caught by `finish`.
        //
        // A `catch` of `catch_type` (a type definition or reference).
        .named_method(
            "exception_catch",
            &[
                "catch_type",
                "try_start",
                "try_end",
                "handler_start",
                "handler_end",
            ],
            |e: &DotnetEmitter,
             catch_type: OneOf<TypeArg>,
             try_start: DotnetLabel,
             try_end: DotnetLabel,
             handler_start: DotnetLabel,
             handler_end: DotnetLabel|
             -> Raise<()> {
                let catch = catch_type.0.into_type();
                add_region(
                    e,
                    [&try_start, &try_end, &handler_start, &handler_end],
                    move |emitter| {
                        emitter.exception_handler(
                            Some(catch),
                            try_start.label,
                            try_end.label,
                            handler_start.label,
                            handler_end.label,
                        );
                    },
                )
            },
        )
        // A `finally`, which always runs as control leaves the `try`.
        .named_method(
            "exception_finally",
            &["try_start", "try_end", "handler_start", "handler_end"],
            |e: &DotnetEmitter,
             try_start: DotnetLabel,
             try_end: DotnetLabel,
             handler_start: DotnetLabel,
             handler_end: DotnetLabel|
             -> Raise<()> {
                add_region(
                    e,
                    [&try_start, &try_end, &handler_start, &handler_end],
                    move |emitter| {
                        emitter.exception_finally(
                            try_start.label,
                            try_end.label,
                            handler_start.label,
                            handler_end.label,
                        );
                    },
                )
            },
        )
        // A filtered `catch`: the filter clause runs from `filter_start` and
        // decides whether the handler runs.
        .named_method(
            "exception_filter",
            &[
                "try_start",
                "try_end",
                "filter_start",
                "handler_start",
                "handler_end",
            ],
            |e: &DotnetEmitter,
             try_start: DotnetLabel,
             try_end: DotnetLabel,
             filter_start: DotnetLabel,
             handler_start: DotnetLabel,
             handler_end: DotnetLabel|
             -> Raise<()> {
                add_region(
                    e,
                    [
                        &try_start,
                        &try_end,
                        &filter_start,
                        &handler_start,
                        &handler_end,
                    ],
                    move |emitter| {
                        emitter.exception_filter(
                            try_start.label,
                            try_end.label,
                            filter_start.label,
                            handler_start.label,
                            handler_end.label,
                        );
                    },
                )
            },
        )
        // A `fault`, which runs only when the `try` leaves by an exception.
        .named_method(
            "exception_fault",
            &["try_start", "try_end", "handler_start", "handler_end"],
            |e: &DotnetEmitter,
             try_start: DotnetLabel,
             try_end: DotnetLabel,
             handler_start: DotnetLabel,
             handler_end: DotnetLabel|
             -> Raise<()> {
                add_region(
                    e,
                    [&try_start, &try_end, &handler_start, &handler_end],
                    move |emitter| {
                        emitter.exception_fault(
                            try_start.label,
                            try_end.label,
                            handler_start.label,
                            handler_end.label,
                        );
                    },
                )
            },
        )
        // Resolves the labels and returns the body. A label that is branched
        // to but was never marked, or a local that is used but was never
        // declared, is the script's mistake and raises; `try_finish` returns
        // it as an `Err` instead.
        .method("finish", |e: &DotnetEmitter| -> Raise<DotnetMethodBody> {
            Raise(finish(e).and_then(|body| body.map_err(RuntimeError::new)))
        })
        .method(
            "try_finish",
            |e: &DotnetEmitter| -> Raise<Result<DotnetMethodBody, String>> { Raise(finish(e)) },
        );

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

/// The most locals a body can declare.
const MAX_LOCALS: usize = 65534;

/// Whether `label` came from `emitter`: another emitter's label names a
/// position this one doesn't have.
fn own_label(emitter: &DotnetEmitter, label: &DotnetLabel) -> RunResult<()> {
    if label.emitter == emitter.1.id {
        Ok(())
    } else {
        Err(RuntimeError::new("the label belongs to another emitter"))
    }
}

/// Adds an exception region after checking every bounding label is this
/// emitter's. The labels need not be marked yet; `finish` catches an unmarked
/// one.
fn add_region<const N: usize>(
    emitter: &DotnetEmitter,
    labels: [&DotnetLabel; N],
    step: impl FnOnce(&mut hao::dotnet::il::Emitter),
) -> Raise<()> {
    Raise((|| {
        for label in labels {
            own_label(emitter, label)?;
        }
        with_emitter(emitter, step)
    })())
}

/// Takes the emitter's body. The outer error is a finished emitter; the
/// inner one is a body that can't be completed (an unmarked label, an
/// undeclared local).
fn finish(emitter: &DotnetEmitter) -> RunResult<Result<DotnetMethodBody, String>> {
    let Some(emitter) = lock(&emitter.0).take() else {
        return Err(RuntimeError::new("the emitter is already finished"));
    };
    Ok(emitter
        .try_finish()
        .map_err(crate::error_text)
        .and_then(|body| {
            check_locals(&body)
                .map(|()| DotnetMethodBody::new(body))
                .map_err(|error| error.message().to_owned())
        }))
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
