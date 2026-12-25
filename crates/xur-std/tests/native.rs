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

#[test]
fn mapped_images_and_modules_are_found_by_name() {
    let printed = with_libc(
        r#"    let found = native::find("libc")?;
    io::println("{}", found.symbol("strlen")? == libc.symbol("strlen")?);
    io::println("{}", found.handle() != std::ptr::null());
    io::println("{}", native::find("no_such_library_1234").is_err());
    let info = found.info()?;
    let strlen = libc.symbol("strlen")?;
    io::println("{} {}", info.contains(strlen), info.contains(info.base + info.size));
    io::println("{}", info.file_name().unwrap().starts_with("libc"));
    let mapped = native::find_mapped("libc")?;
    io::println("{}", mapped.contains(strlen));
    io::println("{}", native::mapped_libraries()?.any(|image| image.base == mapped.base));
    io::println("{}", native::from_info(info)?.symbol("strlen")? == strlen);
    let module = native::ModuleInfo::find("libc")?;
    io::println("{}", module.base == info.base);
    let program = native::ModuleInfo::main_program()?;
    io::println("{}", program.base == native::current()?.info()?.base);
    io::println("{}", native::ModuleInfo::find("no_such_library_1234").is_err());"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "true\ntrue\ntrue\ntrue false\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\n"
    );
}

#[test]
fn types_have_a_layout_under_a_data_model() {
    let printed = with_libc(
        r#"    let host = native::DataModel::host();
    io::println("{} {}", host.pointer_size, Type::usize() == Type::U64);
    io::println("{} {}", Type::isize().is_signed(), Type::usize().is_signed());
    let layout = Type::F64.layout();
    io::println("{} {}", layout.size, layout.align);
    let narrow = native::DataModel::i386_sysv();
    io::println("{} {}", Type::Pointer.layout(narrow).size, Type::U64.layout(narrow).align);
    io::println("{}", Type::U64.layout(native::DataModel::i386_windows()).align);
    io::println("{}", native::DataModel::x86_64() == host);
    let pair = native::struct_type([Type::U8]).field(Type::Pointer).build();
    let wide = native::struct_layout(pair);
    io::println("{} {} {}", wide.size, wide.align, wide.offsets);
    io::println("{}", native::struct_layout(pair, narrow).offsets);
    io::println("{}", pair.layout().size);
    let nested = native::struct_type([Type::U16, pair]).build();
    io::println("{}", native::struct_scalars(nested));
    let packed = native::struct_type([]).fields([Type::U8, Type::U32]).packed().build();
    io::println("{}", native::struct_layout(packed).offsets);"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "8 true\ntrue false\n8 8\n4 4\n8\ntrue\n16 8 [0, 8]\n[0, 4]\n16\n\
         [(0, Type::U16), (8, Type::U8), (16, Type::Pointer)]\n[0, 1]\n"
    );
    let error = with_libc("    native::struct_layout(Type::I32);").unwrap_err();
    assert!(error.contains("is not a struct type"), "{error}");
}

#[test]
fn calling_conventions_and_flavors_describe_themselves() {
    let printed = with_libc(
        r#"    let host = native::CallConv::host();
    io::println("{} {} {}", host == native::CallConv::SysV64, host.bits(), host.allows_variadic());
    io::println("{} {} {} {}", host.int_arg_count(), host.float_arg_count(), host.int_ret_count(), host.float_ret_count());
    io::println("{} {}", host.shadow_space(), host.red_zone());
    let win = native::CallConv::Win64;
    io::println("{} {} {}", win.int_arg_count(), win.shadow_space(), win.red_zone());
    io::println("{} {}", native::CallConv::Stdcall.bits(), native::CallConv::Stdcall.allows_variadic());
    let flavor = native::Flavor::host();
    io::println("{}", flavor == native::Flavor::Unix);
    io::println("{}", flavor.data_model(host) == native::DataModel::host());
    io::println("{}", native::Flavor::Msvc.data_model(native::CallConv::Cdecl).align_8);"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "true 64 true\n6 8 2 2\n0 128\n4 32 0\n32 false\ntrue\ntrue\n8\n"
    );
}

#[test]
fn a_signature_is_built_read_and_given_to_a_function() {
    let printed = with_libc(
        r#"    let signature = native::Signature::builder()
        .arg(Type::Pointer).args([Type::U64, Type::Pointer])
        .variadic()
        .ret(Type::I32)
        .conv(native::CallConv::host())
        .build()?;
    io::println("{}", signature);
    io::println("{} {} {}", signature.args(), signature.ret(), signature.conv());
    io::println("{} {}", signature.fixed_args(), signature.is_variadic());
    io::println("{} {}", signature.is_variadic_arg(2), signature.is_variadic_arg(3));
    io::println("{}", signature.this_before_hidden_return());
    let one_call = signature.with_variadic_args([Type::I32, Type::F64]);
    io::println("{} {}", one_call.args().len(), one_call.to_str());
    let plain = signature.to_builder().ret(Type::Void).build()?;
    io::println("{} {}", plain.ret(), plain == signature);
    io::println("{}", native::Signature::builder().arg(Type::Void).build().is_err());

    let strlen = native::Signature::builder().arg(Type::Pointer).ret(Type::U64).build()?;
    let by_signature = libc.function("strlen")?.signature(strlen).build()?;
    io::println("{} {}", by_signature.call("four"), by_signature.signature() == strlen);
    io::println("{}", by_signature.signature().fixed_args());"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "int32_t (void *, uint64_t, void *, ...)\n\
         [Type::Pointer, Type::U64, Type::Pointer] Type::I32 CallConv::SysV64\n\
         Some(3) true\nfalse true\nfalse\n\
         5 int32_t (void *, uint64_t, void *, ..., int32_t, double)\n\
         Type::Void false\ntrue\n4 true\nNone\n"
    );
}

#[test]
fn a_variadic_function_is_prepared_for_its_argument_types() {
    let printed = with_libc(
        r#"    let snprintf = libc.function("snprintf")?
        .args([Type::Pointer, Type::U64, Type::Pointer])
        .variadic()
        .ret(Type::I32)
        .build()?;
    let format_pair = snprintf.with_variadic_types([Type::I32, Type::F64])?;
    io::println("{}", format_pair.signature());
    let buffer = std::bytes::zeroed(16);
    let written = format_pair.call(buffer, 16, "%d %.1f", 4, 2.5);
    io::println("{} {}", written, buffer.slice(0, written)?);
    // The same call with the types taken from the arguments.
    let again = std::bytes::zeroed(16);
    io::println("{} {}", snprintf.call_variadic(again, 16, "%d|%s", 12, "ab"), again.slice(0, 5)?);
    io::println("{}", format_pair.address() == snprintf.address());
    io::println("{} {}", snprintf.flavor() == native::Flavor::host(), snprintf.library().is_some());
    io::println("{}", native::at(snprintf.address()).ret(Type::Void).build()?.library().is_none());
    let rebuilt = snprintf.to_builder().build()?;
    io::println("{}", rebuilt.signature() == snprintf.signature());
    let strlen = libc.bind::<fn(str) -> u64>("strlen")?;
    io::println("{}", strlen.with_variadic_types([Type::I32]).is_err());"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "int32_t (void *, uint64_t, void *, ..., int32_t, double)\n5 b\"4 2.5\"\n5 b\"12|ab\"\ntrue\n\
         true true\ntrue\ntrue\ntrue\n"
    );
}

#[test]
fn struct_values_are_made_from_fields_and_from_bytes() {
    let printed = with_libc(
        r#"    // ldiv_t ldiv(long numerator, long denominator): { long quot; long rem; }
    let ldiv_t = native::struct_type([Type::I64, Type::I64]).build();
    let ldiv = libc.function("ldiv")?.args([Type::I64, Type::I64]).ret(ldiv_t).build()?;
    let result = ldiv.call(-17, 5);
    io::println("{} {}", result.field(0), result.field(1));

    // char *inet_ntoa(struct in_addr): the struct is passed by value.
    let in_addr = native::struct_type([Type::U32]).build();
    let inet_ntoa = libc.function("inet_ntoa")?.arg(in_addr).ret(Type::Pointer).build()?;
    let text = inet_ntoa.call(native::struct_value(in_addr, [16777343]));
    io::println("{}", std::mem::read_bytes(text, 9));

    // int clock_gettime(clockid_t, struct timespec *): the struct is filled
    // through a pointer to the script's buffer.
    let timespec = native::struct_type([Type::I64, Type::I64]).build();
    let clock_gettime = libc.bind::<fn(i32, bytes) -> i32>("clock_gettime")?;
    let buffer = std::bytes::zeroed(native::size_of(timespec));
    io::println("{}", clock_gettime.call(1, buffer));
    let now = native::struct_from_bytes(timespec, buffer);
    io::println("{} {}", now.field(0) > 0, now.field(1) >= 0 && now.field(1) < 1000000000);

    let mixed = native::struct_type([Type::U8, Type::F64]).build();
    let made = native::struct_value(mixed, [200, 1.5]);
    io::println("{} {} {}", made.field(0), made.field(1), made.bytes().len());"#,
    )
    .unwrap();
    assert_eq!(printed, "-3 -2\nb\"127.0.0.1\"\n0\ntrue true\n200 1.5 16\n");
    let error =
        with_libc("    native::struct_value(native::struct_type([Type::U8]).build(), [1, 2]);")
            .unwrap_err();
    assert!(
        error.contains("the struct has 1 field(s), not 2"),
        "{error}"
    );
    let error = with_libc(
        "    native::struct_from_bytes(native::struct_type([Type::U32]).build(), b\"ab\");",
    )
    .unwrap_err();
    assert!(error.contains("4"), "{error}");
}

#[test]
fn a_native_value_is_read_and_written_at_an_address() {
    let printed = with_libc(
        r#"    let page = std::mem::alloc_page(4096);
    native::write(Type::U16, page, 513);
    native::write(Type::F64, page + 8, 2.5);
    native::write(Type::Pointer, page + 16, page);
    io::println("{}", std::mem::read_bytes(page, 2));
    io::println("{} {}", native::read(Type::U8, page), native::read(Type::U8, page + 1));
    io::println("{} {}", native::read(Type::F64, page + 8), native::read(Type::Pointer, page + 16) == page);
    native::write(Type::I32, page + 1, -2);
    io::println("{} {}", native::read(Type::I32, page + 1), native::read(Type::U32, page + 1));
    let pair = native::struct_type([Type::U8, Type::U32]).build();
    native::write(pair, page + 32, native::struct_value(pair, [7, 9]));
    io::println("{} {}", native::read(Type::U32, page + 36), native::read(pair, page + 32).field(0));
    std::mem::free_page(page, 4096)?;"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "b\"\\x01\\x02\"\n1 2\n2.5 true\n-2 4294967294\n9 7\n"
    );
    let error = with_libc("    native::write(Type::U8, std::ptr::null(), 1);").unwrap_err();
    assert!(error.contains("the address is null"), "{error}");
    let error = with_libc(
        "    let page = std::mem::alloc_page(4096);\n    native::write(Type::U8, page, 256);",
    )
    .unwrap_err();
    assert!(error.contains("256 does not fit"), "{error}");
    let error = with_libc("    native::read(Type::Void, 16);").unwrap_err();
    assert!(error.contains("`void` has no value"), "{error}");
}

#[test]
fn a_call_plan_says_where_arguments_and_the_return_value_go() {
    let printed = with_libc(
        r#"    let pair = native::struct_type([Type::I64, Type::F64]).build();
    let signature = native::Signature::builder().args([Type::I32, Type::F64, pair]).ret(Type::I16).build()?;
    let plan = native::CallPlan::new(signature)?;
    io::println("{} {} {} {} {}", plan.conv, plan.stack_size, plan.shadow_space, plan.callee_pops, plan.sse_count);
    for argument in plan.args {
        for piece in argument.pieces() {
            io::println("{} {} {} {}", piece.offset, piece.size, piece.ext, piece.loc);
        }
    }
    io::println("{}", plan.ret);
    let win = native::CallPlan::new(signature.to_builder().conv(native::CallConv::Win64).build()?, native::Flavor::Msvc)?;
    io::println("{} {} {}", win.shadow_space, win.args[2], win.args[2].pieces().len());
    // A signature with a variadic argument that cannot be passed is refused.
    io::println("{}", native::CallPlan::new(signature.with_variadic_args([Type::Void])).is_err());"#,
    )
    .unwrap();
    assert_eq!(
        printed,
        "CallConv::SysV64 0 0 0 None\n0 4 Ext::Sign Loc::Gpr(0)\n0 8 Ext::Zero Loc::Sse(0)\n\
         0 8 Ext::Zero Loc::Gpr(1)\n8 8 Ext::Zero Loc::Sse(1)\n\
         RetPlan::Regs([Piece { offset: 0, size: 2, ext: Sign, loc: Gpr(0) }])\n\
         32 ArgPlan::ByRef { size: 16, align: 8, loc: Loc::Gpr(2) } 0\ntrue\n"
    );
}

#[test]
fn a_call_stub_is_shared_or_made_and_given_to_a_function() {
    let printed = with_libc(
        r#"    let abs = libc.bind::<fn(i32) -> i32>("abs")?;
    let toupper = libc.bind::<fn(i32) -> i32>("toupper")?;
    // Functions of one signature share a stub.
    io::println("{}", abs.call_stub().address() == toupper.call_stub().address());
    // One of its own, for two functions.
    let stub = native::CallStub::new(abs.signature())?;
    io::println("{}", stub.address() != abs.call_stub().address());
    io::println("{} {}", stub.signature() == abs.signature(), stub.flavor() == abs.flavor());
    let abs = libc.function("abs")?.call_stub(stub).build()?;
    let toupper = libc.function("toupper")?.call_stub(stub).build()?;
    io::println("{} {}", abs.call(-4), toupper.call(97));
    io::println("{}", abs.call_stub().address() == stub.address());
    // It makes calls of its own signature only.
    let two = libc.function("abs")?.call_stub(stub).arg(Type::I32).build();
    io::println("{}", two.is_err());"#,
    )
    .unwrap();
    assert_eq!(printed, "true\ntrue\ntrue true\n4 65\ntrue\ntrue\n");
}
