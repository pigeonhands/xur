//! Rust types seen from Xur, and values built from them.

use super::*;

#[test]
fn tuple_fields_are_read_and_assigned_by_number() {
    let src = r#"
        struct P { pair: (i64, (i64, i64)) }
        fn main() {
            let t = ((1, 2), (3, (4, 5)));
            let p = P { pair: (1, (2, 3)) };
            p.pair.1.0 = 20;
            t.0 = 9;
            std::io::println("{} {} {} {}", t.0, t.1.1.0, p, p.pair.1);
        }
    "#;
    assert_eq!(
        run(src),
        Ok("9 4 P { pair: (1, (20, 3)) } (20, 3)\n".into())
    );
    assert_eq!(
        run("fn main() { (1, 2).2; }"),
        Err("no field `2` on tuple".into())
    );
}

#[test]
fn rust_types_are_built_and_matched_like_xur_ones() {
    let src = r#"
        use std::re::{ExportLocation, pe::ImageFileMachine, pe::ImageDataDirectory};
        fn describe(m: ImageFileMachine) -> str {
            match m {
                ImageFileMachine::Amd64 => "x86-64",
                ImageFileMachine::Other(n) => "other " + n.to_hex(),
                _ => "something else",
            }
        }
        fn main() {
            let io = std::io;
            let dll = std::re::pe::ImageDef::new_dll(ImageFileMachine::Amd64);
            io::println("{} {}", dll.coff_header.machine == ImageFileMachine::Amd64, dll.coff_header.machine);
            io::println("{} {} {}", describe(ImageFileMachine::Amd64), describe(ImageFileMachine::Other(0x1234)), describe(ImageFileMachine::I386));
            let at = ExportLocation::Address(4096);
            match at {
                ExportLocation::Address(a) => io::println("{} {}", a, at.0),
                ExportLocation::Forwarder(name) => io::println("{}", name),
            }
            let dir = ImageDataDirectory { size: 16, virtual_address: 0x1000 };
            let ImageDataDirectory { virtual_address, .. } = dir;
            io::println("{} {} {}", dir, virtual_address, std::reflect::type_name(dir));
        }
    "#;
    assert_eq!(
        run(src),
        Ok(concat!(
            "true ImageFileMachine::Amd64\n",
            "x86-64 other 1234 something else\n",
            "4096 4096\n",
            "ImageDataDirectory { virtual_address: 4096, size: 16 } 4096 ImageDataDirectory\n",
        )
        .into())
    );
    let with = |body: &str| {
        run(&format!(
            "use std::re::{{ExportLocation, pe::ImageDataDirectory}}; fn main() {{ {body} }}"
        ))
    };
    assert_eq!(
        with("ExportLocation::Address(1, 2);"),
        Err("`ExportLocation::Address` takes 1 field(s), but 2 were given".into())
    );
    assert_eq!(
        with("ExportLocation::Address;"),
        Err("`ExportLocation::Address` takes 1 field(s), but 0 were given".into())
    );
    assert_eq!(
        with("ImageDataDirectory { size: 1 };"),
        Err("missing field `virtual_address` for `ImageDataDirectory`".into())
    );
    assert_eq!(
        with("ImageDataDirectory { size: 1, virtual_address: 2, extra: 3 };"),
        Err("`ImageDataDirectory` has no field `extra`".into())
    );
    assert_eq!(
        with("std::re::pe::ImageDef::new_dll(std::re::pe::ImageFileMachine::Other(-1));"),
        Err("-1 does not fit in `u16`".into())
    );
}

#[test]
fn any_image_gives_the_file_inside() {
    let src = r#"
        use std::re::{AnyImage, pe::{ImageDef, ImageFileMachine}};
        fn main() {
            let data = ImageDef::new_dll(ImageFileMachine::I386).write().unwrap();
            let image = AnyImage::load(data).unwrap();
            let pe = image.as_pe().unwrap();
            std::io::println("{} {}-bit {} {}", image.format(), if image.is_64() { 64 } else { 32 }, pe.coff_header.machine, image.as_elf());
        }
    "#;
    assert_eq!(
        run(src),
        Ok("pe 32-bit ImageFileMachine::I386 None\n".into())
    );
}

#[test]
fn main_may_return_a_result() {
    // `Ok` and plain values succeed with no output.
    assert_eq!(
        run("fn main() -> Result<i64, str> { Ok(7) }"),
        Ok(String::new())
    );
    assert_eq!(run("fn main() { 1 + 1; }"), Ok(String::new()));
    // `Err` from `main` fails the program, showing the error's value.
    let src = r#"
        fn bad() -> Result<i64, str> { Err("boom") }
        fn main() -> Result<(), str> {
            std::io::println("before");
            bad()?;
            std::io::println("after");
            Ok(())
        }
    "#;
    assert_eq!(run(src), Err("main returned an error: boom".into()));
}

#[test]
fn field_assignment_checks_the_declared_type() {
    let src = "struct P { x: u8, y: i64 } fn main() { let p = P { x: 1, y: 2 }; p.x = 5; p.y = p.x; std::io::println(\"{}\", p); }";
    assert_eq!(run(src), Ok("P { x: 5, y: 5 }\n".into()));
    let bad = "struct P { x: u8 } fn main() { let p = P { x: 1 }; p.x = 300; }";
    assert_eq!(run(bad), Err("expected `u8`, found 300".into()));
    // `reflect::set` goes through the same check.
    let reflect = "struct P { x: u8 } fn main() { std::reflect::set(P { x: 1 }, \"x\", 300); }";
    assert_eq!(run(reflect), Err("expected `u8`, found 300".into()));
    // An untyped or generic field is never checked.
    let loose = "struct P { x: _ } fn main() { let p = P { x: 1 }; p.x = \"now a string\"; std::io::println(\"{}\", p); }";
    assert_eq!(run(loose), Ok("P { x: \"now a string\" }\n".into()));
}

#[test]
fn struct_patterns_on_rust_types_must_name_every_field() {
    let whole = "use std::re::pe::ImageDataDirectory;
        fn main() {
            let d = ImageDataDirectory { virtual_address: 16, size: 8 };
            let io = std::io;
            match d { ImageDataDirectory { virtual_address, size } => io::println(\"{} {}\", virtual_address, size) }
            match d { ImageDataDirectory { virtual_address, .. } => io::println(\"{}\", virtual_address) }
            match d {
                ImageDataDirectory { virtual_address } => io::println(\"no\"),
                _ => io::println(\"needs all fields\"),
            }
        }";
    assert_eq!(run(whole), Ok("16 8\n16\nneeds all fields\n".into()));
    let dup = "use std::re::pe::ImageDataDirectory;
        fn main() { let d = ImageDataDirectory { virtual_address: 1, size: 2 }; match d { ImageDataDirectory { size: a, size: b } => 1 }; }";
    assert_eq!(run(dup), Err("field `size` bound more than once".into()));
}

#[test]
fn native_objects_without_display_show_their_type_name() {
    let src = "fn main() {
            let data = std::re::pe::ImageDef::new_dll(std::re::pe::ImageFileMachine::Amd64).write().unwrap();
            std::io::println(\"{}\", std::re::pe::PEFile::parse(data).unwrap());
        }";
    assert_eq!(run(src), Ok("<PEFile>\n".into()));
}
