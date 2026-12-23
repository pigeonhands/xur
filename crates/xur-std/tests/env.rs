//! `std::env` where a script changes the environment: one test, alone in its
//! process.

mod common;

#[test]
fn the_home_directory_is_the_systems_when_no_variable_names_it() {
    let printed = common::output(
        r#"use std::env;
use std::io;
fn main() {
    let named = env::home_dir();
    for name in ["HOME", "USERPROFILE"] { env::remove(name); }
    io::println("{} {}", named.is_some(), env::home_dir());
}"#,
    );
    // The variables are gone from this process too.
    let home = std::env::home_dir().map(|home| home.into_os_string().into_string().unwrap());
    assert_eq!(printed, format!("true {home:?}\n"));
}
