//! `std::re::proc` from scripts.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod common;

#[test]
fn write_takes_a_byte_buffer_and_addresses_from_records_or_pointers() {
    let printed = common::output(
        r#"use std::io;
use std::mem;
use std::re::proc;
fn main() -> Result<()> {
    let handle = proc::open(proc::current_pid(), proc::Access::ReadWrite)?;
    let page = mem::alloc_page(4096);
    let data = b"\x01\x02\x03\x04";
    handle.write(page, data)?;
    io::println("{} {}", mem::read_bytes(page, 4) == data, data.len());
    let module = handle.modules()?[0];
    io::println("{}", handle.read(module.base, 4)?.len());
    Ok(())
}"#,
    );
    assert_eq!(printed, "true 4\n4\n");
}
