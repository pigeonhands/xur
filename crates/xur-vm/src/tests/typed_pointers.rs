//! Pointers that know what they point at.

use super::*;
use xur_runtime::Value;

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

/// Runs `body` with `page`, zeroed memory, and structs to find in it.
fn run_with_page(body: &str) -> Result<String, String> {
    run(&format!(
        r#"
        use std::{{io, mem, ptr, any}};
        struct Position {{ x: f32, y: f32 }}
        struct Player {{
            health: u32
            #[field(offset = 8)] position: Position
            #[field(offset = 24)] next: *Player
            #[field(size = 4)] tag: bytes
            alive: bool
        }}
        #[endian(Big)] struct Wire {{ kind: u16, #[field(offset = 4)] len: i32 }}
        struct Pair(u8, u16);
        enum Shape {{ Round, Square }}
        fn main() {{
            let page = mem::alloc_page(4096);
            {body}
            mem::free_page(page, 4096);
        }}"#
    ))
}

#[test]
fn a_field_is_read_where_the_pointer_points() {
    let out = run_with_page(
        r#"let p = page as *Player;
        mem::write_bytes(page + 8, b"\x00\x00\xc0\x3f\x00\x00\x20\xc0");
        io::println("{} {} {}", p.position.x, p.position.y, p.position);
        // Read each time, not once.
        for health in [b"\x01\x00", b"\x2c\x01"] {
            mem::write_bytes(page, health);
            io::println("{} {}", p.health, any::type_of(p.health));
        }
        let wire = page as *Wire;
        mem::write_bytes(page, b"\x01\x02\xff\xff\xff\xff\xff\xfe");
        io::println("{} {}", wire.kind, wire.len);
        io::println("{} {}", (page as *Pair).0, (page as *Pair).1);"#,
    );
    assert_eq!(
        out.unwrap(),
        "1.5 -2.5 Position { x: 1.5, y: -2.5 }\n1 u32\n300 u32\n258 -2\n1 65535\n"
    );
}

#[test]
fn a_dereference_copies_the_whole_value() {
    let out = run_with_page(
        r#"let p = page as *Player;
        p.health = 5;
        let copy = *p;
        p.health = 6;
        io::println("{} {}", copy.health, (*p).health);
        io::println("{} {}", *(page as *u32), any::type_of(*(page as *u8)));
        p.next = page;
        let next = *((page + 24) as **Player);
        io::println("{} {}", next == page, (next as *Player).health);"#,
    );
    assert_eq!(out.unwrap(), "5 6\n6 u8\ntrue 6\n");
}

#[test]
fn only_the_bytes_of_the_field_are_written() {
    // Every byte is 0xaa but those the assignment writes.
    let changed = |assignment: &str| {
        run_with_page(&format!(
            r#"let p = page as *Player;
            let fill = [];
            for i in 0..64 {{ fill.push(0xaa); }}
            mem::write_bytes(page, std::bytes::from_list(fill));
            p.next = page + 64;
            p.next.health = 0;
            {assignment}
            let after = mem::read_bytes(page, 68);
            for i in 0..68 {{
                if after[i] != 0xaa && (i < 24 || i >= 32) {{ io::print("{{}}={{}} ", i, after[i]); }}
            }}"#
        ))
        .unwrap()
    };
    let next = "64=0 65=0 66=0 67=0 ";
    assert_eq!(changed(""), next);
    assert_eq!(
        changed("p.health = 258;"),
        format!("0=2 1=1 2=0 3=0 {next}")
    );
    assert_eq!(changed("p.alive = true;"), format!("36=1 {next}"));
    assert_eq!(
        changed("p.tag = b\"hi\";"),
        format!("32=104 33=105 34=0 35=0 {next}")
    );
    assert_eq!(
        changed("p.position.x = 1.0;"),
        format!("8=0 9=0 10=128 11=63 {next}")
    );
    assert_eq!(changed("p.next.health = 258;"), "64=2 65=1 66=0 67=0 ");
    assert_eq!(changed("p.next.health += 1;"), "64=1 65=0 66=0 67=0 ");
}

#[test]
fn a_value_that_does_not_fit_is_not_written() {
    let fails = |assignment: &str| {
        run_with_page(&format!(
            "let p = page as *Player;\np.health = 7;\n{assignment}"
        ))
        .unwrap_err()
    };
    assert_eq!(fails("p.health = -1;"), "expected `u32`, found -1");
    assert_eq!(
        fails("p.health = \"full\";"),
        "expected `u32`, found string"
    );
    assert_eq!(
        fails("p.tag = b\"too long\";"),
        "field `tag` holds 4 byte(s), not 8"
    );
}

#[test]
fn a_list_in_memory_is_followed() {
    let out = run_with_page(
        r#"for i in 0..5 {
            let player = page.offset(i * 64) as *Player;
            player.health = i;
            player.next = if i < 4 { page.offset(i * 64 + 64) } else { ptr::null() };
        }
        let total = 0;
        let player = page as *Player;
        while !player.is_null() {
            total += player.health;
            player = player.next;
        }
        io::println("{} {}", total, (page as *Player).next.next.health);"#,
    );
    assert_eq!(out.unwrap(), "10 2\n");
}

#[test]
fn a_pointer_that_cannot_be_followed_raises() {
    let error = |body: &str| run_with_page(body).unwrap_err();
    assert_eq!(
        error("(ptr::null() as *Player).health;"),
        "this pointer is null"
    );
    assert_eq!(
        error("let p = ptr::null() as *Player;\np.health = 1;"),
        "this pointer is null"
    );
    assert_eq!(error("*(ptr::null() as *u8);"), "this pointer is null");
    assert_eq!(
        error("page.health;"),
        "no field `health` on pointer: cast it to what it points at first, as in `p as *Header`"
    );
    assert_eq!(
        error("(page as *Player).mana;"),
        "no field `mana` on `*Player`"
    );
    assert_eq!(
        error("*page;"),
        "this pointer doesn't say what it points at: cast it first, as in `p as *u32`"
    );
    assert_eq!(
        error("*(page as *str);"),
        "a `str` has no fixed size in memory, so it can't be read through a pointer: \
         use `mem::read_bytes`"
    );
    assert_eq!(
        error("*(page as *Shape);"),
        "only structs and enum variants have layouts"
    );
    assert_eq!(error("*5;"), "cannot dereference integer");
}

#[test]
fn a_host_that_gives_no_memory_has_pointers_that_cannot_be_followed() {
    const PRELUDE: &str = "pub enum Option<T> { None, Some(T) }\n\
        pub enum Result<T, E> { Ok(T), Err(E) }\n\
        pub use Option::{None, Some};\n\
        pub use Result::{Ok, Err};";
    let registry = xur_runtime::Registry::new();
    registry
        .module("host")
        .named_function("pointer", &[], || xur_runtime::XurPtr(16));
    let source = "struct S { a: u8 }\nfn main() { (host::pointer() as *S).a; }";
    assert_eq!(
        super::run_files_over(registry, Some(PRELUDE), &[("main.xur", source)]),
        Err("this program has no access to memory, so it can't follow a pointer".into())
    );
}

/// Runs `body` with `p`, a pointer to an `S`, in a host with no memory
/// access, where the layout of `S` is known already.
fn without_memory(body: &str) -> Result<String, String> {
    const PRELUDE: &str = "pub enum Option<T> { None, Some(T) }\n\
        pub enum Result<T, E> { Ok(T), Err(E) }\n\
        pub use Option::{None, Some};\n\
        pub use Result::{Ok, Err};";
    let registry = xur_runtime::Registry::new();
    registry
        .module("std")
        .register_attribute::<xur_runtime::JitLevel>("jit", xur_resolve::AttributeKind::Fn);
    registry
        .module("host")
        .named_function("pointer", &[], || xur_runtime::XurPtr(16))
        .raw_function("size_of", |cx, _args| {
            let def = cx.type_args().first().and_then(|ty| ty.def);
            let layout = cx.struct_layout(def.expect("a struct"))?;
            Ok(Value::int(layout.size() as i64))
        });
    let source = format!(
        "struct Inner {{ b: f32 }}
         struct S {{ a: u32, inner: Inner }}
         #[jit(always)]
         fn follow(p: *S) {{ {body} }}
         fn main() {{ host::size_of::<S>(); follow(host::pointer() as *S); }}"
    );
    super::run_files_over(registry, Some(PRELUDE), &[("main.xur", &source)])
}

#[test]
fn no_way_of_following_a_pointer_gets_past_a_host_that_gives_no_memory() {
    for body in [
        "p.a;",
        "p.a = 1;",
        "p.inner.b;",
        "p.inner.b = 1.5;",
        "p.inner;",
        "*p;",
        "*(p as *u32);",
    ] {
        assert_eq!(
            without_memory(body),
            Err("this program has no access to memory, so it can't follow a pointer".into()),
            "{body}"
        );
    }
}

#[test]
fn a_struct_is_laid_out_once_for_everything_that_asks() {
    let source = r#"
        use std::{mem, reflect, thread};
        struct Inner { b: f32 }
        struct S { a: u32, inner: Inner }
        #[jit(always)]
        fn sum(p: *S) -> f64 { p.a = p.a + 1; p.inner.b = 0.5; p.a.to_float() }
        fn main() -> i64 {
            let page = mem::alloc_page(4096);
            for _ in 0..3 {
                mem::size_of::<S>();
                mem::to_bytes(*(page as *S));
                thread::spawn(|| sum(page as *S)).join();
            }
            [1, 2, 3].map(|n| { let p = page as *S; p.a = n as u32; reflect::layout::<S>().size() });
            let size = mem::size_of::<S>();
            mem::free_page(page, 4096);
            size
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
    let vm = Vm::new(program, registry, Box::new(Output::default()));
    assert_eq!(vm.run_main(), Ok(Value::int(8)));
    let computed = &vm.shared.struct_layouts.computed;
    // `S`, and `Inner` for `p.inner.b` in compiled code.
    let structs = if cfg!(feature = "jit") { 2 } else { 1 };
    assert_eq!(computed.load(std::sync::atomic::Ordering::Relaxed), structs);
}
