//! Xur's bytecode, and lowering resolved syntax to it.
//!
//! Each function becomes a control-flow graph of basic blocks over virtual
//! registers (see [`ir`]). The shape is close to Cranelift's IR, so a JIT can
//! later compile the same code the interpreter runs.

mod display;
mod fold;
pub mod ir;
mod liveness;
mod lower;
mod signature;
mod types;

pub use display::display_function;
pub use fold::fold_copies;
pub use ir::{
    Block, BlockId, Constant, Decorator, DefRef, FieldSlot, Function, Inst, InstKind, LitElem,
    RecordFields, Reg, RtType, Terminator, TypeArg,
};
pub use lower::{LoweredProgram, lower, lower_program};
pub use signature::{FieldSig, FnSig, ParamSig, TypeSig, VariantSig, fn_signature};
pub use types::{field_type_param, rt_type, type_def, type_name};
pub use xur_ast::{BinOpKind, UnOp};
pub use xur_resolve::{FloatKind, IntKind, PrimTy};
pub use xur_resolve::{ItemIndex, ItemRef};

#[cfg(test)]
mod tests;
