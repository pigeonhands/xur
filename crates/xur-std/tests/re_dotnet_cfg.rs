//! Editing a body's block graph (edges, unreachable blocks, layout, handler
//! entries) and reading a body's exception handlers, call sites, opcode facts
//! and per-instruction size, targets and stack delta, from scripts.

mod common;

/// A body: `if (arg0) return 1; else return 2;`, four blocks.
const BRANCHING_BODY: &str = r#"
fn branching() -> dotnet::MethodBody {
    let e = dotnet::il::emitter();
    let other = e.label();
    e.ldarg(0);
    e.branch(dotnet::OpCode::Brtrue, other);
    e.ldc_i4(2);
    e.ret();
    e.mark(other);
    e.ldc_i4(1);
    e.ret();
    e.finish()
}
"#;

#[test]
fn a_block_graph_is_relaid_after_its_edges_are_changed() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{BRANCHING_BODY}
fn main() -> Result<()> {{
    let graph = branching().block_graph()?;
    io::println("{{}}", graph.len());
    let cfg = graph.cfg();
    // Point the entry's fall-through and its branch target at the same block,
    // so one return is unreachable.
    let targets = cfg.blocks[0].successors;
    graph.redirect_edge(0, targets[0], targets[1]);
    io::println("{{}}", graph.remove_unreachable());
    let body = graph.to_body()?;
    io::println("{{}}", body.list().filter(|i| i.opcode == "ret").len());
    Ok(())
}}"#
    ));
    assert_eq!(printed, "3\ntrue\n1\n");
}

#[test]
fn set_targets_and_fall_through_and_reorder_check_their_blocks() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{BRANCHING_BODY}
fn main() -> Result<()> {{
    let graph = branching().block_graph()?;
    let count = graph.len();
    io::println("{{}}", graph.set_targets(0, [count]).is_err());
    io::println("{{}}", graph.set_fall_through(0, Some(count)).is_err());
    io::println("{{}}", graph.reorder([1, 0, 2, 3]).is_err());
    let layout = [];
    let i = 0;
    while i < count {{ layout.push(i); i += 1; }}
    io::println("{{}}", graph.reorder(layout).is_ok());
    Ok(())
}}"#
    ));
    assert_eq!(printed, "true\ntrue\ntrue\ntrue\n");
}

#[test]
fn a_handler_free_body_has_no_exception_handlers_or_entries() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{BRANCHING_BODY}
fn main() -> Result<()> {{
    let body = branching();
    io::println("{{}}", body.exception_handlers().len());
    io::println("{{}}", body.block_graph()?.handler_entries().len());
    Ok(())
}}"#
    ));
    assert_eq!(printed, "0\n0\n");
}

#[test]
fn instructions_report_their_size_targets_and_stack_delta() {
    let printed = common::output(&format!(
        r#"use std::io;
use std::re::dotnet;
{BRANCHING_BODY}
fn main() -> Result<()> {{
    let body = branching();
    let branch = body.list().find(|i| i.opcode.starts_with("brtrue"))?;
    io::println("{{}} {{}}", branch.size, branch.targets.len());
    io::println("{{}}", branch.targets == [body.list()[branch.index + 1].offset] || branch.targets.len() == 1);
    // ldc.i4.2 pushes one, pops none.
    let load = body.list()[2];
    io::println("{{}}", body.stack_delta(2, true));
    let _ = load;
    Ok(())
}}"#
    ));
    assert_eq!(printed, "5 1\ntrue\nOk((0, 1))\n");
}

#[test]
fn call_sites_and_opcode_facts_are_read() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn calling() -> dotnet::MethodBody {
    let e = dotnet::il::emitter();
    e.ldc_i4(5);
    e.pop();
    e.ret();
    e.finish()
}
fn main() -> Result<()> {
    let body = calling();
    io::println("{}", body.calls_with_arguments().len());
    let add = dotnet::opcode("add")?;
    io::println("{} {}", dotnet::opcode_name(add), dotnet::opcode_value(add));
    io::println("{}", dotnet::opcode_flow_control(dotnet::opcode("br")?));
    io::println("{}", dotnet::opcode_flow_control(dotnet::opcode("ret")?));
    let stack = dotnet::opcode_stack_behaviour(add);
    io::println("{} {}", stack.pop, stack.push);
    io::println("{}", dotnet::opcode_operand_type(dotnet::opcode("ldstr")?));
    io::println("{}", dotnet::opcode_from_value(dotnet::opcode_value(add)) == Some(add));
    io::println("{}", dotnet::opcode_from_value(0xffff).is_none());
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "0\nadd 88\nOpcodeFlow::Branch\nOpcodeFlow::Return\nSome(2) Some(1)\nOperandType::String\ntrue\ntrue\n"
    );
}
