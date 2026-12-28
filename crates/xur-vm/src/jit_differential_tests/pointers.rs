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

differential!(
    a_field_of_every_width_is_read_and_written_in_place,
    ["fill", "sums", "literals"],
    "-1 -2 -3 -4 250 65000 4000000000 18446744073709551615 9 -10 1.5 -2.25 true\n\
     12345 false\n\
     ff feff fdffffff fcffffffffffffff fa e8fd 00286bee ffffffffffffffff\n\
     -128 255 -5 7 0.10000000149011612 0.1 false\n",
    r#"
    use std::{io, mem};
    #[repr(packed)]
    struct All {
        a: i8, b: i16, c: i32, d: i64, e: u8, f: u16, g: u32, h: u64,
        i: usize, j: isize, k: f32, l: f64, m: bool,
    }
    #[jit(always)]
    fn fill(p: *All, a: i8, b: i16, c: i32, d: i64, e: u8, f: u16, g: u32, h: u64,
            i: usize, j: isize, k: f32, l: f64, m: bool) {
        p.a = a; p.b = b; p.c = c; p.d = d; p.e = e; p.f = f; p.g = g; p.h = h;
        p.i = i; p.j = j; p.k = k; p.l = l; p.m = m;
    }
    #[jit(always)]
    fn sums(p: *All, n: i64) -> i64 {
        let total = 0;
        for i in 0..n { total += p.d + (p.b as i64); }
        p.m = !p.m;
        total + 12645
    }
    #[jit(always)]
    fn literals(p: *All, wide: f64) {
        p.a = -128; p.e = 255; p.j = -5; p.i = 7; p.k = wide; p.l = wide; p.m = false;
    }
    fn show(p: *All) {
        io::println("{} {} {} {} {} {} {} {} {} {} {} {} {}",
            p.a, p.b, p.c, p.d, p.e, p.f, p.g, p.h, p.i, p.j, p.k as f64, p.l, p.m);
    }
    fn main() {
        let page = mem::alloc_page(4096);
        fill(page + 1, -1, -2, -3, -4, 250, 65000, 4000000000, 18446744073709551615,
             9, -10, 1.5, -2.25, true);
        let p = (page + 1) as *All;
        show(p);
        io::println("{} {}", sums(p, 50), p.m);
        let at = page + 1;
        io::println("{} {} {} {} {} {} {} {}",
            mem::read_bytes(at, 1).to_hex(), mem::read_bytes(at + 1, 2).to_hex(),
            mem::read_bytes(at + 3, 4).to_hex(), mem::read_bytes(at + 7, 8).to_hex(),
            mem::read_bytes(at + 15, 1).to_hex(), mem::read_bytes(at + 16, 2).to_hex(),
            mem::read_bytes(at + 18, 4).to_hex(), mem::read_bytes(at + 22, 8).to_hex());
        literals(p, 0.1);
        io::println("{} {} {} {} {} {} {}", p.a, p.e, p.j, p.i, p.k as f64, p.l, p.m);
    }"#
);

differential!(
    a_nested_field_is_one_access_and_writes_nothing_else,
    ["get", "set", "bump", "odd_bool", "swapped"],
    "2.5 7\n\
     eeeeeeee00002041eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\n\
     11.5\ntrue 1\n258 0102\n",
    r#"
    use std::{io, mem};
    struct Inner { a: u32, x: f32 }
    struct Middle { inner: Inner, tail: u32 }
    struct Outer { middle: Middle, #[field(offset = 16)] live: bool, #[field(offset = 20)] end: u32 }
    #[endian(Big)]
    struct Swapped { size: u16 }
    #[jit(always)]
    fn get(p: *Outer) -> f32 { p.middle.inner.x }
    #[jit(always)]
    fn set(p: *Outer, x: f32) { p.middle.inner.x = x; }
    #[jit(always)]
    fn bump(p: *Outer, by: f32) -> f32 { p.middle.inner.x += by; p.middle.inner.x }
    #[jit(always)]
    fn odd_bool(p: *Outer) -> bool { p.live }
    #[jit(always)]
    fn swapped(p: *Swapped, size: u16) -> u16 { p.size = size; p.size }
    fn main() {
        let page = mem::alloc_page(4096);
        let p = page as *Outer;
        p.middle = Middle { inner: Inner { a: 7, x: 2.5 }, tail: 1 };
        io::println("{} {}", get(p), p.middle.inner.a);
        mem::write_bytes(page, std::bytes::from_hex("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee").unwrap());
        set(p, 10.0);
        io::println("{}", mem::read_bytes(page, 24).to_hex());
        io::println("{}", bump(p, 1.5));
        // Any byte but zero is true.
        mem::write_bytes(page + 16, b"\x02");
        io::println("{} {}", odd_bool(p), mem::read_bytes(page, 1).len());
        io::println("{} {}", swapped(page, 258), mem::read_bytes(page, 2).to_hex());
    }"#
);

/// A pointer that isn't what its variable is declared to be is read as what
/// it is, and one that can't be followed raises as when interpreted.
#[test]
fn an_access_that_cannot_be_made_in_place_is_left_to_the_vm() {
    let source = |body: &str| {
        format!(
            r#"use std::{{io, mem, ptr}};
            struct Pos {{ x: f32, y: f32 }}
            struct Header {{ size: u8, #[field(offset = 8)] pos: Pos }}
            #[jit(always)]
            fn read(h: *Header) -> f32 {{ h.pos.y }}
            #[jit(always)]
            fn write(h: *Header, y: f32) {{ h.pos.y = y; }}
            #[jit(always)]
            fn narrow(h: *Header, size: i64) {{ h.size = size; }}
            #[jit(always)]
            fn literal(h: *Header) {{ h.size = 256; }}
            #[jit(always)]
            fn walk(hs: [*Header]) -> f64 {{ let n = 0.0; for h in hs {{ n += read(h) as f64; }} n }}
            fn main() {{ {body} }}"#
        )
    };
    for (body, compiled) in [
        ("read(ptr::null());", "read"),
        ("write(ptr::null(), 1.0);", "write"),
        // The field would be past the end of memory.
        ("read(ptr::null() - 1);", "read"),
        ("read(ptr::null() - 16);", "read"),
        ("write(ptr::null() - 12, 1.0);", "write"),
        ("narrow(mem::alloc_page(4096), 256);", "narrow"),
        ("literal(mem::alloc_page(4096));", "literal"),
        ("walk([ptr::null()]);", "walk"),
    ] {
        assert_eq!(
            same_compiled_and_interpreted(&source(body), &[compiled]),
            ""
        );
    }
    let printed = same_compiled_and_interpreted(
        &source(
            r#"let page = mem::alloc_page(4096);
            write(page, 2.5);
            narrow(page, 255);
            let untyped = [page, page];
            io::println("{} {}", walk(untyped), (page as *Header).size);"#,
        ),
        &["read", "write", "narrow", "walk"],
    );
    assert_eq!(printed, "5 255\n");
}

/// The accesses above agree with the interpreter whether or not they are made
/// in place, so this looks at the code: one load or store of the memory for
/// each access, which is never merged with another.
#[test]
fn fields_are_accessed_in_place() {
    let source = r#"
        struct Pos { x: f32, y: f32 }
        #[repr(packed)]
        struct Header { size: u8, live: bool, pos: Pos, next: *Header }
        #[jit(always)]
        fn twice(h: *Header) -> f32 { h.pos.y + h.pos.y }
        #[jit(always)]
        fn store(h: *Header, y: f32) { h.pos.y = y; }
        #[jit(always)]
        fn whole(h: *Header) -> Pos { h.pos }
        fn main() {
            let page = std::mem::alloc_page(4096);
            store(page, 1.5);
            whole(page);
            std::io::println("{}", twice(page));
            let header = page as *Header;
            for i in 0..30000 { header.pos.y = 2.5; }
            let read = |h| h.pos.y + 0.5;
            for i in 0..200 { read(header); }
        }"#;
    let registry = Arc::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", source)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let output = Output::default();
    let vm = Vm::new(program, registry, Box::new(output.clone()));
    let ir: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let collected = Arc::clone(&ir);
    vm.set_jit_ir_sink(Box::new(move |name, ir| {
        collected
            .lock()
            .unwrap()
            .push((name.to_owned(), ir.to_owned()));
    }));
    vm.run_main().unwrap();
    assert_eq!(*output.0.lock().unwrap(), b"3\n");
    let ir = ir.lock().unwrap();
    let accesses = |function: &str| -> Vec<String> {
        let (_, ir) = ir.iter().find(|(name, _)| name == function).unwrap();
        ir.lines()
            .filter(|line| line.contains("volatile") && line.contains("+6"))
            .map(|line| {
                let op = line.split('=').next_back().unwrap().trim();
                op.split_whitespace().next().unwrap().to_owned()
            })
            .collect()
    };
    assert_eq!(accesses("twice"), ["load.f32", "load.f32"]);
    assert_eq!(accesses("store"), ["load.i32", "store.i32"]);
    assert!(accesses("whole").is_empty());
    // A loop compiled while it runs, and a closure.
    assert_eq!(accesses("main::loop#0"), ["load.i32", "store.i32"]);
    assert_eq!(accesses("main::closure#0"), ["load.f32"]);
}

differential!(
    a_function_follows_a_pointer_into_any_memory,
    ["bump", "total"],
    "3 1.5 true 45\n3 1.5 true 45\n",
    r#"
    use std::{io, mem, ptr};
    struct Position { x: f32, y: f32 }
    struct Node { size: u32, live: bool, #[field(offset = 8)] at: Position, next: *Node }
    #[jit(always)]
    fn bump(node: *Node, size: u32) {
        node.size = size;
        node.size = node.size + 1;
        node.at.x = 1.5;
        node.live = true;
    }
    #[jit(always)]
    fn total(first: *Node) -> i64 {
        let sum = 0;
        let node = first;
        while !node.is_null() {
            sum += node.size as i64;
            node = node.next;
        }
        sum
    }
    fn show(first: *Node, second: *Node) {
        first.next = second;
        second.next = ptr::null();
        bump(first, 2);
        bump(second, 41);
        io::println("{} {} {} {}", first.size, first.at.x, second.live, total(first));
    }
    fn main() {
        let page = mem::alloc_page(4096);
        show(page, page.offset(0x40));
        show(other::pointer(0x1000), other::pointer(0x1040));
        mem::free_page(page, 4096);
    }
"#
);

#[test]
fn compiled_code_raises_what_other_memory_does() {
    let src = r#"
        struct S { a: u32 }
        #[jit(always)]
        fn read(p: *S) -> u32 { p.a }
        fn main() { read(other::pointer(0x1000)); read(other::pointer(0x2000)); }"#;
    same_compiled_and_interpreted(src, &["read"]);
    let error = run_files(&[("main.xur", src.to_owned())]).error;
    assert_eq!(error.unwrap().message, "nothing at 0x2000");
}

differential!(
    a_running_loop_follows_pointers,
    ["main::loop#0"],
    "30000 30000.5 true\n",
    r#"
    use std::{io, mem};
    struct Pos { x: f32, y: f64 }
    struct Player { health: i32, alive: bool, #[field(offset = 8)] at: Pos }
    fn main() {
        let player: *Player = mem::alloc_page(4096);
        player.alive = true;
        player.at.y = 0.5;
        let i = 0;
        while i < 30000 {
            player.health = player.health + 1;
            if player.alive { player.at.y = player.at.y + 1.0; }
            i = i + 1;
        }
        io::println("{} {} {}", player.health, player.at.y, player.alive);
    }"#
);

/// A closure's code is compiled for a pointer to one struct and then given
/// one to another, null, and one in a page that can't be read.
#[test]
fn a_closure_given_other_pointers() {
    let source = |last: &str| {
        format!(
            r#"use std::{{io, mem, ptr}};
            struct Player {{ health: i32, armor: u8 }}
            struct Enemy {{ name: u16, #[field(offset = 8)] health: f64 }}
            fn main() {{
                let page = mem::alloc_page(4096);
                let player = page as *Player;
                player.health = 7;
                let enemy = (page + 64) as *Enemy;
                enemy.health = 2.5;
                let health = |p| p.health;
                let sum = 0;
                for i in 0..3000 {{ sum = sum + health(player); }}
                io::println("{{}} {{}} {{}}", sum, health(enemy), health(player));
                {last}
            }}"#
        )
    };
    for last in [
        "",
        "health(ptr::null() as *Player);",
        "health(ptr::null());",
    ] {
        assert_eq!(
            same_compiled_and_interpreted(&source(last), &["main::closure#0"]),
            "21000 2.5 7\n"
        );
    }
}
