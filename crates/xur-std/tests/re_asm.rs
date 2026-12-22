//! `std::re::asm::x86`, checked with operands a script can get wrong.
#![cfg(feature = "re-asm")]

mod common;

use common::{error, output};

#[test]
fn an_operand_number_past_the_last_is_an_error() {
    let message = error(
        r#"
use std::bytes;
use std::re::asm::x86;
fn main() {
    let insns = x86::decode(64, bytes::from_list([0xC3]), 0);
    insns[0].op_kind(9);
}
"#,
    );
    assert!(message.contains("operand"), "{message}");
    let message = error(
        r#"
use std::bytes;
use std::re::asm::x86;
fn main() {
    let insns = x86::decode(64, bytes::from_list([0xC3]), 0);
    insns[0].op_register(9);
}
"#,
    );
    assert!(message.contains("operand"), "{message}");
}

#[test]
fn the_immediate_of_an_operand_that_is_not_one_is_zero() {
    let printed = output(
        r#"
use std::bytes;
use std::io;
use std::re::asm::x86;
fn main() {
    // mov rax, rbx; push 0x12
    let insns = x86::decode(64, bytes::from_list([0x48, 0x89, 0xD8, 0x6A, 0x12]), 0);
    io::println("{} {} {}", insns[0].immediate(0), insns[0].immediate(9), insns[1].immediate(0));
}
"#,
    );
    assert_eq!(printed, "0 0 18\n");
}

#[test]
fn a_scale_that_is_not_1_2_4_or_8_is_an_error() {
    let message = error(
        r#"
use std::re::asm::x86;
fn main() {
    x86::mem("RAX", "RBX", 3, 0);
}
"#,
    );
    assert!(message.contains("scale"), "{message}");
}

#[test]
fn an_immediate_wider_than_32_bits_is_not_cut_down() {
    let printed = output(
        r#"
use std::io;
use std::re::asm::x86;
fn main() {
    match x86::insn("Pushq_imm32", 4294967297) {
        Ok(insn) => io::println("built {}", insn),
        Err(message) => io::println("{}", message),
    }
    match x86::insn("Pushq_imm32", -1) {
        Ok(insn) => io::println("built"),
        Err(message) => io::println("{}", message),
    }
    match x86::insn("Mov_r32_imm32", "EAX", 4294967295) {
        Ok(insn) => io::println("built"),
        Err(message) => io::println("{}", message),
    }
}
"#,
    );
    assert_eq!(
        printed,
        "4294967297 does not fit in a 32-bit immediate\nbuilt\nbuilt\n"
    );
}

#[test]
fn a_memory_operand_builds_an_instruction() {
    let printed = output(
        r#"
use std::io;
use std::re::asm::x86;
fn main() -> Result<()> {
    let operand = x86::mem("RAX", "RBX", 4, 16);
    io::println("{}", x86::insn("Mov_r64_rm64", "RCX", operand)?);
    Ok(())
}
"#,
    );
    assert_eq!(printed, "mov rcx,[rax+rbx*4+10h]\n");
}

#[test]
fn a_syntax_is_an_enum_value_or_its_name() {
    let printed = output(
        r#"
use std::bytes;
use std::io;
use std::re::asm::x86;
use std::re::asm::x86::Syntax;
fn main() {
    // mov rax, [rbx+8]
    let insn = x86::decode(64, bytes::from_list([0x48, 0x8B, 0x43, 0x08]), 0)[0];
    for syntax in [Syntax::Masm, Syntax::Intel, Syntax::Nasm, Syntax::Gas] {
        io::println("{}", x86::format(insn, syntax));
    }
    io::println("{}", x86::format(insn) == x86::format(insn, Syntax::Masm));
    io::println("{}", x86::format(insn, "masm") == x86::format(insn, Syntax::Masm));
    io::println("{}", x86::format(insn, "intel") == x86::format(insn, Syntax::Intel));
    io::println("{}", x86::format(insn, "nasm") == x86::format(insn, Syntax::Nasm));
    io::println("{}", x86::format(insn, "gas") == insn.format(Syntax::Gas));
    io::println("{}", insn.format("att") == insn.format(Syntax::Gas));
}
"#,
    );
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(lines.len(), 10, "{printed}");
    assert!(lines[3].contains("%rax"), "{printed}");
    assert_eq!(lines[4..], ["true"; 6], "{printed}");
    for call in ["x86::format(insn, \"fasm\")", "insn.format(\"fasm\")"] {
        let message = error(&format!(
            "use std::bytes;\nuse std::re::asm::x86;\nfn main() {{ let insn = x86::decode(64, bytes::from_list([0xC3]), 0)[0]; {call}; }}"
        ));
        assert!(
            message.contains("fasm")
                && message.contains("\"masm\"")
                && message.contains("\"intel\"")
                && message.contains("\"nasm\"")
                && message.contains("\"gas\""),
            "{message}"
        );
    }
}
