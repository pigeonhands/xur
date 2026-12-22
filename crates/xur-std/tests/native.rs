//! `std::native` from scripts, against the C library.
#![cfg(target_os = "linux")]

mod common;

/// Runs `body` as the statements of a `main` that has libc open as `libc`.
fn with_libc(body: &str) -> Result<String, String> {
    common::run(&format!(
        "use std::io;\nuse std::native;\nuse std::native::Type;\n\
         fn main() -> Result<()> {{\n    let libc = native::open(\"libc.so.6\")?;\n{body}\n    Ok(())\n}}"
    ))
}

#[test]
fn a_bytes_argument_is_the_scripts_own_buffer() {
    let printed = with_libc(
        r#"    let memset = libc.bind::<fn(bytes, i32, u64) -> *u8>("memset")?;
    let buffer = std::bytes::zeroed(4);
    memset.call(buffer, 65, 3);
    io::println("{}", buffer);
    // The same buffer twice is locked once.
    let memcpy = libc.bind::<fn(bytes, bytes, u64) -> *u8>("memcpy")?;
    memcpy.call(buffer, buffer, 0);
    io::println("{}", buffer.len());"#,
    )
    .unwrap();
    assert_eq!(printed, "b\"AAA\\x00\"\n4\n");
}

#[test]
fn bool_is_one_byte_and_comes_back_as_a_bool() {
    // `abs` returns an int; read as C's `bool` only its low byte counts.
    let printed = with_libc(
        r#"    let low_byte_set = libc.bind::<fn(i32) -> bool>("abs")?;
    io::println("{} {}", low_byte_set.call(-1), low_byte_set.call(256));
    let from_bool = libc.bind::<fn(bool) -> i32>("abs")?;
    io::println("{}", from_bool.signature());"#,
    )
    .unwrap();
    assert_eq!(printed, "true false\nint32_t (uint8_t)\n");
}

#[test]
fn an_integer_must_fit_its_native_width() {
    let error = with_libc(
        r#"    let abs = libc.bind::<fn(i32) -> i32>("abs")?;
    abs.call(4294967296);"#,
    )
    .unwrap_err();
    assert!(
        error.contains("4294967296 does not fit the native `int32_t` argument"),
        "{error}"
    );
    let printed = with_libc(
        r#"    let abs = libc.bind::<fn(i32) -> i32>("abs")?;
    io::println("{} {}", abs.call(-7), abs.call(4294967295));"#,
    )
    .unwrap();
    assert_eq!(printed, "7 1\n");
}

#[test]
fn a_struct_is_returned_and_passed_by_value() {
    let printed = with_libc(
        r#"    // div_t div(int numerator, int denominator): { int quot; int rem; }
    let div_t = native::struct_type([Type::I32, Type::I32]).build();
    io::println("{} {}", native::size_of(div_t), native::size_of(Type::U16));
    let div = libc.function("div")?.args([Type::I32, Type::I32]).ret(div_t).build()?;
    let result = div.call(17, 5);
    io::println("{} {} {}", result.field(0), result.field(1), result.bytes().len());

    // char *inet_ntoa(struct in_addr): { uint32_t s_addr; }
    let in_addr = native::struct_type([Type::U32]).build();
    let address = native::struct_zeroed(in_addr);
    address.set_field(0, 16777343);
    let inet_ntoa = libc.function("inet_ntoa")?.arg(in_addr).ret(Type::Pointer).build()?;
    let strlen = libc.bind::<fn(*u8) -> u64>("strlen")?;
    io::println("{}", strlen.call(inet_ntoa.call(address)));"#,
    )
    .unwrap();
    assert_eq!(printed, "8 2\n3 2 8\n9\n");
}

#[test]
fn struct_builders_lay_fields_out() {
    let printed = with_libc(
        r#"    let packed = native::struct_type([Type::U8, Type::U32]).pack(1).build();
    let aligned = native::struct_type([Type::F32, Type::F32, Type::F32]).align(16).build();
    let sparse = native::struct_type([Type::U32]).field_at(16, Type::F64).build();
    io::println("{} {} {}", native::size_of(packed), native::size_of(aligned), native::size_of(sparse));
    let value = native::struct_zeroed(sparse);
    value.set_field(1, 2.5);
    io::println("{} {}", value.field(1), value.ty() == sparse);
    match packed {
        Type::Struct(described) => io::println("{} {} {}", described.fields, described.pack, described.align),
        _ => io::println("not a struct"),
    }
    match sparse {
        Type::Struct(described) => io::println("{}", described.offsets),
        _ => io::println("not a struct"),
    }
    io::println("{}", packed == native::struct_type([Type::U8, Type::U32]).pack(1).build());
    io::println("{}", packed == native::struct_type([Type::U8, Type::U32]).build());"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "5 16 24\n2.5 true\n[Type::U8, Type::U32] Some(1) None\n[None, Some(16)]\ntrue\nfalse\n"
    );
    let error = with_libc("    native::struct_type([Type::U8]).pack(3);").unwrap_err();
    assert!(error.contains("not a power of two"), "{error}");
    let error = with_libc("    native::struct_zeroed(Type::I32);").unwrap_err();
    assert!(error.contains("is not a struct type"), "{error}");
}

#[test]
fn each_builder_step_returns_a_new_builder() {
    let printed = with_libc(
        r#"    let base = libc.function("abs")?.ret(Type::I32);
    let one = base.arg(Type::I32).build()?;
    let two = base.arg(Type::I64).build()?;
    io::println("{} | {}", one.signature(), two.signature());"#,
    )
    .unwrap();
    assert_eq!(printed, "int32_t (int32_t) | int32_t (int64_t)\n");
}

#[test]
fn libraries_and_symbols_are_found_without_opening_them() {
    let printed = with_libc(
        r#"    let strlen = native::find_symbol("strlen", "libc")?;
    io::println("{}", strlen.to_int() == libc.symbol("strlen")?);
    io::println("{}", native::find_symbol("no_such_symbol_1234").is_err());
    let owner = native::containing(strlen)?;
    let info = owner.info()?;
    io::println("{}", info.path.contains("libc"));
    io::println("{}", info.base <= strlen.to_int() && strlen.to_int() < info.base + info.size);
    let listed = native::loaded_libraries()?;
    io::println("{}", listed.any(|library| library.base == info.base));
    owner.leak();
    let by_address = native::at(strlen).arg(Type::Pointer).ret(Type::U64).build()?;
    io::println("{}", by_address.call("four"));"#,
    )
    .unwrap();
    assert_eq!(printed, "true\ntrue\ntrue\ntrue\ntrue\n4\n");
}

#[test]
fn the_os_error_of_a_call_is_captured() {
    let printed = with_libc(
        r#"    let close = libc.function("close")?
        .arg(Type::I32).ret(Type::I32)
        .flavor(native::Flavor::Unix)
        .capture_os_error()
        .build()?;
    io::println("{} {}", close.call(-1), native::last_os_error());"#,
    )
    .unwrap();
    assert_eq!(printed, "-1 9\n");
}

#[test]
fn a_type_says_whether_it_is_an_integer_a_float_and_signed() {
    // A pointer counts as an integer; only integers are signed.
    let printed = common::output(
        r#"use std::io;
use std::native;
use std::native::Type;
fn main() {
    for ty in [Type::I32, Type::U64, Type::F32, Type::Pointer, Type::Void] {
        io::println("{} {} {}", ty.is_integer(), ty.is_float(), ty.is_signed());
    }
}"#,
    );
    assert_eq!(
        printed,
        "true false true\ntrue false false\nfalse true false\ntrue false false\nfalse false false\n"
    );
}
