//! Pointers, and the memory they point at, in compiled code.

use super::*;

differential!(
    fields_are_read_and_written_through_a_pointer,
    ["fill", "total", "both", "advance"],
    "3 60.5 true\n7 1.5 2.5\n16 12\n",
    r#"
    use std::{io, mem, ptr};
    struct Position { x: f32, y: f32 }
    struct Node { size: u32, live: bool, #[field(offset = 8)] at: Position, next: *Node }
    #[jit(always)]
    fn fill(node: *Node, size: u32, next: *Node) {
        node.size = size;
        node.live = true;
        node.at = Position { x: 1.5, y: 2.5 };
        node.next = next;
    }
    #[jit(always)]
    fn total(first: *Node) -> f64 {
        let sum = 0.5;
        let node = first;
        while !node.is_null() {
            sum += node.size.to_float();
            node = node.next;
        }
        sum
    }
    #[jit(always)]
    fn both(page: *_) -> u32 {
        let cast = page as *Node;
        let written: *Node = page;
        cast.size = 7;
        written.size
    }
    #[jit(always)]
    fn advance(node: *Node, by: i64) -> *Node { node.offset(by) }
    fn main() {
        let page = mem::alloc_page(4096);
        fill(page, 10, page + 64);
        fill(page + 64, 20, page + 128);
        fill(page + 128, 30, ptr::null());
        let first: *Node = page;
        io::println("{} {} {}", 3, total(page), first.next.live);
        io::println("{} {} {}", both(page), first.at.x, first.at.y);
        let second = advance(first, 64);
        second.size = 12;
        io::println("{} {}", mem::size_of::<Position>() * 2, first.next.size);
    }"#
);

differential!(
    what_a_pointer_in_a_list_or_tuple_points_at_is_its_own,
    ["listed", "paired", "wrapped"],
    "[258] [2] [258]\n",
    r#"
    use std::{io, mem};
    struct Small { size: u8 }
    struct Wide { size: u16 }
    #[jit(always)]
    fn listed(ps: [*Small]) -> [_] { let p = ps[0]; [p.size] }
    #[jit(always)]
    fn paired(pair: (*Wide, i64)) -> [_] { let (p, _) = pair; [p.size] }
    #[jit(always)]
    fn wrapped(p: Option<*Small>) -> [_] {
        match p { Some(p) => [p.size], None => [] }
    }
    fn main() {
        let page = mem::alloc_page(4096);
        mem::write_bytes(page, b"\x02\x01");
        let wides = [page as *Wide];
        io::println("{} {} {}",
            listed(wides), paired((page as *Small, 1)), wrapped(Some(page as *Wide)));
    }"#
);

/// Each of these raises in compiled code what it does interpreted.
#[test]
fn a_pointer_that_cannot_be_followed_raises_the_same() {
    for body in [
        "read(std::ptr::null())",
        "write(std::ptr::null(), 1)",
        "write(std::mem::alloc_page(4096), 300)",
        "bare(std::mem::alloc_page(4096))",
        "read(std::ptr::from_int(0) - 1)",
        "cast(5)",
    ] {
        let source = format!(
            r#"struct Header {{ size: u8, #[field(offset = 8)] end: u8 }}
            #[jit(always)]
            fn read(h: *Header) -> u8 {{ h.end }}
            #[jit(always)]
            fn write(h: *Header, size: i64) {{ h.size = size; }}
            #[jit(always)]
            fn bare(h: *_) -> u8 {{ h.size }}
            #[jit(always)]
            fn cast(h: _) -> u8 {{ (h as *Header).size }}
            fn main() {{ {body}; }}"#
        );
        let name = body.split('(').next().unwrap();
        assert_eq!(same_compiled_and_interpreted(&source, &[name]), "");
    }
}
