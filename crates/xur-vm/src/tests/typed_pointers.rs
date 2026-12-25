//! Pointers that know what they point at.

use super::run;

/// Runs `body` in a `main` after a few structs.
fn run_main(body: &str) -> Result<String, String> {
    run(&format!(
        "use std::{{io, mem, ptr, any}};\n\
         struct Header {{ magic: u32, #[field(offset = 8)] size: u32 }}\n\
         fn takes(p: *Header) -> *Header {{ p }}\n\
         struct Holds {{ header: *Header }}\n\
         fn main() {{\n{body}\n}}"
    ))
}

#[test]
fn a_pointer_takes_the_type_written_where_it_arrives() {
    let out = run_main(
        "let bare = ptr::from_int(16);
         let written: *u8 = bare;
         let held = Holds { header: bare };
         io::println(\"{} {} {}\", any::type_of(bare), any::type_of(bare as *Header), any::type_of(written));
         io::println(\"{} {}\", any::type_of(takes(bare)), any::type_of(held.header));
         io::println(\"{} {}\", any::type_of([bare] as [*u8]), any::type_of(written as *_));",
    );
    assert_eq!(out.unwrap(), "*_ *Header *u8\n*Header *Header\n[*u8] *u8\n");
}

#[test]
fn moving_a_pointer_keeps_its_type() {
    let out = run_main(
        "let p = ptr::from_int(16) as *u32;
         io::println(\"{} {}\", any::type_of(p + 4), any::type_of(p.offset(4) - 1));
         io::println(\"{} {}\", any::type_of(p & 0xf0), p + 4 == ptr::from_int(20));",
    );
    assert_eq!(out.unwrap(), "*u32 *u32\n*u32 true\n");
}

#[test]
fn a_variable_keeps_what_its_pointer_points_at() {
    let out = run_main(
        "let p = ptr::from_int(16) as *u32;
         p = ptr::null();
         io::println(\"{}\", any::type_of(p));
         let q = ptr::null();
         q = p;
         io::println(\"{}\", any::type_of(q));",
    );
    assert_eq!(out.unwrap(), "*u32\n*u32\n");
    let error = run_main("let p = ptr::null() as *u32;\np = ptr::null() as *u8;").unwrap_err();
    assert!(error.contains("expected `*u32`, found `*u8`"), "{error}");
}

#[test]
fn pointers_to_different_things_share_a_list() {
    let out = run_main(
        "let bare = ptr::from_int(16);
         let mixed = [bare as *u8, bare as *u32];
         mixed.push(bare);
         io::println(\"{} {}\", any::type_of(mixed), mixed.len());
         io::println(\"{}\", any::type_of([bare as *u8, bare as *u8]));",
    );
    assert_eq!(out.unwrap(), "[*_] 3\n[*u8]\n");
}

#[test]
fn a_pointer_is_a_field_of_a_layout() {
    let src = r#"
        use std::{io, mem, ptr, any, reflect};
        struct Node { value: u32, next: *Node }
        fn main() -> Result<()> {
            io::println("{}", reflect::layout::<Node>());
            let data = Node { value: 7, next: ptr::from_int(0x1234) }.to_bytes();
            io::println("{}", data.to_hex());
            let node = mem::from_bytes::<Node>(data);
            io::println("{} {}", node.next.to_int(), any::type_of(node.next));
            let built = reflect::Layout::new("Built")
                .field("a", "ptr").field("b", any::type_of(node.next)).big_endian();
            io::println("{}", built);
            io::println("{}", built.from_bytes(built.to_bytes(@{ a: ptr::from_int(1), b: ptr::null() }))?.a);
            Ok(())
        }
    "#;
    assert_eq!(
        run(src),
        Ok(concat!(
            "Node (size 16, align 8) { value: u32 @ 0, next: *Node @ 8 }\n",
            "07000000000000003412000000000000\n",
            "4660 *Node\n",
            "Built (size 16, align 8) { a: *_ @ 0, b: *Node @ 8 }\n",
            "0x0000000000000001\n",
        )
        .into())
    );
}
