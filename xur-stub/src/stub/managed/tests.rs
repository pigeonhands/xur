//! Guarded memory access, on buffers made here.

use super::*;

#[test]
fn a_read_is_bounded_and_checked_before_it_is_made() {
    let buffer: Vec<u8> = (0..32).collect();
    let base = buffer.as_ptr() as usize;
    assert_eq!(read_bytes_at(base, 4, 3).unwrap(), [4, 5, 6]);

    // A count a script got wrong is refused before anything is allocated.
    assert!(read_bytes_at(base, 0, -1).is_err());
    assert!(read_bytes_at(base, 0, i64::MAX).is_err());
    assert!(byte_count(MAX_READ_BYTES as i64).is_ok());
    assert!(byte_count(MAX_READ_BYTES as i64 + 1).is_err());

    // An address that is not mapped is an error, not a fault.
    assert!(read_bytes_at(8, 0, 16).is_err());
    assert!(!readable(8, 1));
    assert!(readable(base, buffer.len()));
    // An offset that leaves the address space is an error too.
    assert!(read_i32_at(usize::MAX - 2, 16).is_err());
    assert!(read_i64_at(16, -32).is_err());
}

#[test]
fn a_32_bit_write_takes_any_32_bit_value_and_refuses_the_rest() {
    let mut buffer = [0u8; 8];
    let base = buffer.as_mut_ptr() as usize;
    write_i32_at(base, 0, -7).unwrap();
    assert_eq!(read_i32_at(base, 0).unwrap(), -7);
    // An unsigned 32-bit value is stored as its bits.
    write_i32_at(base, 4, 0xffff_ffff).unwrap();
    assert_eq!(read_i32_at(base, 4).unwrap(), -1);

    let error = write_i32_at(base, 0, 1 << 40).unwrap_err();
    assert!(error.to_string().contains("32-bit"), "{error}");
    // The refused write left the field as it was.
    assert_eq!(read_i32_at(base, 0).unwrap(), -7);
}

#[test]
fn a_thrown_exception_keeps_its_parts_and_reads_as_it_did() {
    let thrown = hao_runtime::Error::Managed {
        type_name: "System.InvalidOperationException".to_owned(),
        message: "boom".to_owned(),
    };
    let text = thrown.to_string();
    let error = Error::from(thrown);
    assert!(matches!(
        &error,
        Error::Managed { type_name, message }
            if type_name == "System.InvalidOperationException" && message == "boom"
    ));
    assert_eq!(error.to_string(), text);
    assert_eq!(
        text,
        "managed exception System.InvalidOperationException: boom"
    );

    // Any other failure of the runtime layer is its message.
    let other = Error::from(hao_runtime::Error::NotFound("the method".to_owned()));
    assert!(matches!(&other, Error::Clr(message) if message == "could not find the method"));
}

#[cfg(feature = "hao-runtime")]
#[test]
fn a_script_matches_a_thrown_exception_on_its_type_name() {
    use crate::stub::native_hook::test_scripts::{callback_from_main, load};
    use xur_runtime::convert::into_value;

    let vm = load(
        r#"
use std::stub::coreclr;
use std::fmt;

fn main() -> fn(coreclr::Error) -> str {
    |error: coreclr::Error| match error {
        coreclr::Error::Managed { type_name, message } =>
            if type_name == "System.InvalidOperationException" {
                fmt::format("invalid operation: {}", message)
            } else if type_name == "" {
                fmt::format("{}", error)
            } else {
                type_name
            },
        coreclr::Error::Clr(message) => fmt::format("clr: {}", message),
        other => fmt::format("{}", other),
    }
}
"#,
    );
    let describe = callback_from_main(&vm);
    let described = |error: Error| {
        let error = into_value(&vm.shared_handle(), error).unwrap();
        match describe.call(&[error]).unwrap() {
            Value::Str(text) => text.to_string(),
            other => panic!("{}", other.kind()),
        }
    };
    let thrown = |type_name: &str| {
        Error::from(hao_runtime::Error::Managed {
            type_name: type_name.to_owned(),
            message: "boom".to_owned(),
        })
    };
    assert_eq!(
        described(thrown("System.InvalidOperationException")),
        "invalid operation: boom"
    );
    assert_eq!(
        described(thrown("System.ArgumentException")),
        "System.ArgumentException"
    );
    assert_eq!(
        described(Error::from(hao_runtime::Error::Other(
            "no such thing".to_owned()
        ))),
        "clr: no such thing"
    );
    // Printed, an error is its variant and what it carries.
    assert_eq!(described(Error::NotInitialized), "Error::NotInitialized");
    assert_eq!(
        described(thrown("")),
        r#"Error::Managed { type_name: "", message: "boom" }"#
    );
}
