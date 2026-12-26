//! Pointers into memory that isn't this process's (see [`crate::test_memory`]).

use super::run_files_with;

/// Runs `body` in a `main` after a few structs, with the modules `other` and
/// `another`.
fn run_main(body: &str) -> Result<String, String> {
    let registry = xur_std::registry();
    crate::test_memory::register(&registry);
    let source = format!(
        "use std::{{io, mem, native, ptr, any}};
         struct Position {{ x: f32, y: f32 }}
         struct Node {{ size: u32, live: bool, #[field(offset = 8)] at: Position, next: *Node }}
         #[endian(Big)] struct Big {{ a: u16, b: i32, #[field(size = 3)] name: bytes, d: f64 }}
         fn main() {{\n{body}\n}}"
    );
    run_files_with(registry, &[("main.xur", &source)])
}

fn error(body: &str) -> String {
    run_main(body).expect_err(body)
}

#[test]
fn every_kind_of_field_is_read_and_written() {
    let out = run_main(
        "let n = other::pointer(0x1000) as *Node;
         n.size = 7; n.live = true; n.at = Position { x: 1.5, y: 2.5 }; n.next = ptr::null();
         io::println(\"{} {} {} {} {}\", n.size, n.live, n.at.x, n.at.y, n.next.is_null());
         let b = other::pointer(0x1040) as *Big;
         b.a = 0x0102; b.b = -2; b.name = b\"abc\"; b.d = 0.5;
         io::println(\"{} {} {} {}\", b.a, b.b, b.name, b.d);
         io::println(\"{}\", *(other::pointer(0x1040) as *u16));
         let copy = *n;
         n.size = 8;
         io::println(\"{} {}\", copy.size, n.size);",
    );
    assert_eq!(
        out.unwrap(),
        "7 true 1.5 2.5 true\n258 -2 b\"abc\" 0.5\n513\n7 8\n"
    );
}

#[test]
fn a_pointer_read_from_other_memory_points_into_it() {
    let out = run_main(
        "let first = other::pointer(0x1000) as *Node;
         let second = other::pointer(0x1080) as *Node;
         first.next = second;
         second.next = ptr::null();
         first.next.size = 40;
         first.next.at.y = 0.5;
         let copy = *first;
         io::println(\"{} {} {}\", second.size, second.at.y, copy.next.size);
         let sum = 0;
         first.size = 2;
         let node = first;
         while !node.is_null() { sum += node.size; node = node.next; }
         io::println(\"{} {}\", sum, any::type_of(copy.next));",
    );
    assert_eq!(out.unwrap(), "40 0.5 40\n42 *Node\n");
}

#[test]
fn only_what_changes_is_written() {
    let out = run_main(
        "let n = other::pointer(0x1000) as *Node;
         n.at = Position { x: 1.0, y: 2.0 };
         other::writes();
         n.at.y = 3.0;
         io::println(\"{}\", other::writes());
         n.at.y = 3.0;
         io::println(\"[{}]\", other::writes());
         n.next = other::pointer(0x1080);
         other::writes();
         n.next.size = 1;
         io::println(\"{}\", other::writes());",
    );
    assert_eq!(out.unwrap(), "100c:4\n[]\n1080:4\n");
}

#[test]
fn it_is_used_as_any_pointer_is_and_stays_in_its_memory() {
    let out = run_main(
        "let p = other::pointer(0x1000);
         let q: *u32 = p;
         *q;
         let moved = (p as *u8).offset(4) + 4 - 2;
         io::println(\"{} {} {} {}\", moved, moved.to_int(), moved.to_hex(), moved.is_null());
         io::println(\"{} {}\", *moved, moved - p);
         io::println(\"{} {}\", *((moved & 0xfff0) | 1), any::type_of(moved));
         io::println(\"{} {}\", p < moved, p == moved.offset(-6));
         let list = [p as *u8, ptr::null() as *u8];
         io::println(\"{}\", any::type_of(list));",
    );
    assert_eq!(
        out.unwrap(),
        "0x0000000000001006 4102 0x1006 false\n170 6\n170 *u8\ntrue true\n[*u8]\n"
    );
}

#[test]
fn it_is_not_equal_to_a_pointer_into_any_other_memory() {
    let out = run_main(
        "let p = other::pointer(0x1000);
         io::println(\"{} {} {}\", p == other::pointer(0x1000), p == another::pointer(0x1000), p == ptr::from_int(0x1000));
         io::println(\"{} {}\", other::pointer(0) == ptr::null(), p == ptr::null());",
    );
    assert_eq!(out.unwrap(), "true false false\ntrue false\n");
    for body in [
        "other::pointer(1) < ptr::from_int(2);",
        "other::pointer(1) - ptr::from_int(2);",
        "other::pointer(1) < another::pointer(2);",
        "ptr::from_int(2) - other::pointer(1);",
    ] {
        assert!(error(body).starts_with("cannot apply `"), "{body}");
    }
}

#[test]
fn nothing_takes_it_for_a_pointer_into_this_process() {
    let expected = "expected a pointer into this process, found one into other memory";
    for body in [
        "mem::read_bytes(other::pointer(0x1000), 1);",
        "mem::write_bytes(other::pointer(0x1000), b\"a\");",
        "mem::view(other::pointer(0x1000), 1);",
        "native::read(native::Type::U8, other::pointer(0x1000));",
        "native::write(native::Type::U8, other::pointer(0x1000), 1);",
        "mem::protect(other::pointer(0x1000), 4096, \"r\");",
        "mem::scan(other::pointer(0x1000), 16, \"aa\");",
        "native::bind_at::<fn() -> i32>(other::pointer(0x1000));",
    ] {
        assert!(error(body).contains(expected), "{}", error(body));
    }
    for (body, expected) in [
        (
            "native::bind_at::<fn(*u8) -> i32>(0x1000).call(other::pointer(0x1000));",
            "cannot pass a pointer into other memory to a native function",
        ),
        (
            "native::open(\"libc.so.6\").unwrap().bind::<fn(*u8) -> usize>(\"strlen\").unwrap().call(other::pointer(0x1000));",
            "cannot pass a pointer into other memory to a native function",
        ),
        (
            "let f = other::pointer(0x1000); f();",
            "pointer into other memory is not callable",
        ),
        (
            "let f = other::pointer(0x1000); f(1);",
            "pointer into other memory is not callable",
        ),
    ] {
        assert_eq!(error(body), expected, "{body}");
    }
}

#[test]
fn a_pointer_is_only_stored_in_the_memory_it_is_into() {
    let refused = "field `next` can't hold a pointer into other memory than its own";
    let here = "let page = mem::alloc_page(4096); let here = page as *Node;
                let there = other::pointer(0x1000) as *Node;";
    assert_eq!(error(&format!("{here} there.next = here;")), refused);
    assert_eq!(error(&format!("{here} here.next = there;")), refused);
    assert_eq!(
        error(&format!("{here} there.next = another::pointer(0x1000);")),
        refused
    );
    // Null is the same everywhere, and bytes can go anywhere.
    let out = run_main(&format!(
        "{here} there.next = ptr::null(); here.next = other::pointer(0);
         there.next = there; there.size = 5;
         io::println(\"{{}} {{}}\", here.next.is_null(), there.next.next.size);
         io::println(\"{{}}\", mem::from_bytes::<Node>(mem::to_bytes(*there)).next);"
    ));
    assert_eq!(out.unwrap(), "true 5\n0x0000000000001000\n");
}

#[test]
fn an_access_the_memory_refuses_raises_and_changes_nothing() {
    let node = "let n = other::pointer(0x10f0) as *Node;";
    assert_eq!(error(&format!("{node} n.next;")), "nothing at 0x1100");
    assert_eq!(error(&format!("{node} *n;")), "nothing at 0x10f0");
    assert_eq!(
        error("(other::pointer(0) as *Node).size;"),
        "this pointer is null"
    );
    assert_eq!(
        error("(other::pointer(0xffff_ffff_ffff_fff8) as *Node).next;"),
        "0xfffffffffffffff8 is too near the end of memory"
    );
    assert!(error("other::pointer(0x1000).size;").contains("cast it to what it points at first"));
    let out = run_main(
        "let n = other::pointer(0x1000) as *Node;
         n.size = 3; other::writes();
         io::println(\"{} [{}]\", n.size, other::writes());",
    );
    assert_eq!(out.unwrap(), "3 []\n");
}
