//! `std::re::dotnet::il2cpp` from scripts.
//!
//! Reading an IL2CPP game needs a real `global-metadata.dat` and its compiled
//! binary (produced by Unity's il2cpp toolchain), which can't be synthesised
//! in a script. These tests cover the binding's wiring and its error paths;
//! the end-to-end read is exercised against real games elsewhere.

mod common;

#[test]
fn opening_a_missing_game_is_a_recoverable_error() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() {
    let opened = dotnet::il2cpp::open("/no/such/global-metadata.dat");
    io::println("{}", opened.is_err());
}"#,
    );
    assert_eq!(printed, "true\n");
}

#[test]
fn from_bytes_rejects_bytes_that_are_not_il2cpp_metadata() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() {
    let not_metadata = [0, 1, 2, 3, 4, 5, 6, 7];
    let game = dotnet::il2cpp::from_bytes(not_metadata, not_metadata);
    io::println("{}", game.is_err());
}"#,
    );
    assert_eq!(printed, "true\n");
}

#[test]
fn from_files_rejects_missing_files() {
    let printed = common::output(
        r#"use std::io;
use std::re::dotnet;
fn main() {
    let game = dotnet::il2cpp::from_files("/no/such/metadata.dat", "/no/such/binary");
    io::println("{}", game.is_err());
}"#,
    );
    assert_eq!(printed, "true\n");
}
