//! A written type spelled like a builtin means the builtin, even where a
//! module of that name is in scope (`use std::bytes`).

use super::run;

#[test]
fn a_written_bytes_is_the_type_with_std_bytes_in_scope() {
    let program = |body: &str| {
        run(&format!(
            "use std::bytes;
             fn len(b: bytes) -> i64 {{ b.len() }}
             fn main() {{ {body} }}"
        ))
    };
    assert_eq!(
        program("len(\"not bytes\");"),
        Err("expected `bytes`, found string".into())
    );
    assert_eq!(
        program("let x: bytes = 5;"),
        Err("expected `bytes`, found integer".into())
    );
    // The module is still there as a value.
    assert_eq!(
        program("let b: bytes = bytes::zeroed(2); std::io::println(\"{}\", len(b));"),
        Ok("2\n".into())
    );
}

#[test]
fn a_written_str_is_the_type_with_std_str_in_scope() {
    assert_eq!(
        run("use std::str;
             fn shout(s: str) -> str { s.to_upper() }
             fn main() { std::io::println(\"{}\", shout(\"hi\")); shout(5); }"),
        Err("expected `str`, found integer".into())
    );
}
