//! Written types, structs, bytes, reflection and layouts.

use super::*;

#[test]
fn written_types_are_checked_at_runtime() {
    let check = |body: &str| run(&format!("struct Meters(f64);\nenum E {{ A }}\n{body}"));
    assert_eq!(
        check("fn f(x: u8) {} fn main() { f(300); }"),
        Err("expected `u8`, found 300".into())
    );
    assert_eq!(
        check("fn f(x: str) {} fn main() { f(1); }"),
        Err("expected `str`, found integer".into())
    );
    assert_eq!(
        check("fn main() { let m: Meters = E::A; }"),
        Err("expected `Meters`, found `E`".into())
    );
    assert_eq!(
        check("fn f() -> i64 { return \"no\"; } fn main() { f(); }"),
        Err("expected `i64`, found string".into())
    );
    assert_eq!(
        check("fn f(t: (i64, _)) {} fn main() { f((1, \"anything\")); f((1, 2, 3)); }"),
        Err("expected `(i64, _)`, found tuple".into())
    );
}

#[test]
fn unwritten_and_generic_types_are_not_checked() {
    let src = "fn id<T>(x: T) -> T { x }\nfn any(x: _) {}\nfn main() { id(1); id(\"a\"); any([]); let l = |x| x; l(1); }";
    assert_eq!(run(src), Ok(String::new()));
}

#[test]
fn bytes_are_shared_mutable_buffers() {
    let src = "
        fn main() {
            let header = b\"MZ\\x90\\x00\";
            let alias = header;
            alias[2] = 0x41;
            let typed: bytes = header + b\"!\";
            std::io::println(\"{} {} {} {}\", header, header[0], header[1..3], typed);
            for byte in b\"ab\" { std::io::print(\"{} \", byte); }
            std::io::println(\"{}\", b\"x\" == b\"x\");
        }";
    assert_eq!(
        run(src),
        Ok("b\"MZA\\x00\" 77 b\"ZA\" b\"MZA\\x00!\"\n97 98 true\n".into())
    );
    assert_eq!(
        run("fn main() { let b = b\"a\"; b[0] = 256; }"),
        Err("256 is not a byte (0 to 255)".into())
    );
}

#[test]
fn ranges_slice_lists_strings_and_tuples() {
    let src = "fn main() { std::io::println(\"{} {} {} {}\", [1, 2, 3, 4][1..], [1, 2, 3][..=1], \"héllo\"[1..3], (1, 2, 3)[1..]); }";
    assert_eq!(run(src), Ok("[2, 3, 4] [1, 2] él (2, 3)\n".into()));
    assert_eq!(
        run("fn main() { [1, 2][1..5]; }"),
        Err("range 1..5 is out of range for length 2".into())
    );
}

#[test]
fn bytes_methods() {
    let src = "
        fn main() {
            let data = std::bytes::zeroed(8);
            data.write_u32_le(0, 0xdeadbeef);
            data.write_i16_be(4, -2);
            std::io::println(\"{} {} {} {}\", data.to_hex(), data.read_u32_le(0).to_hex(), data.read_i16_be(4), data.read_u8(7));
            std::io::println(\"{} {}\", std::bytes::from_hex(\"4d5a\").unwrap(), \"hi\".to_bytes().decode());
            std::io::println(\"{}\", data.find(b\"\\xbe\\xad\"));
            std::io::println(\"{} {}\", [0x4d, 0x5a].to_hex(), \"4d 5a\".from_hex());
        }";
    assert_eq!(
        run(src),
        Ok(
            "efbeaddefffe0000 deadbeef -2 0\nb\"MZ\" Ok(\"hi\")\nSome(1)\nOk(\"4d5a\") Ok(b\"MZ\")\n"
                .into()
        )
    );
    assert_eq!(
        run("fn main() { b\"ab\".read_u32_le(0); }"),
        Err("4 byte(s) at offset 0 are out of range for 2 byte(s)".into())
    );
    assert_eq!(
        run("fn main() { std::bytes::zeroed(1).write_u8(0, 256); }"),
        Err("256 does not fit in `u8`".into())
    );
}

#[test]
fn the_bytes_example_runs() {
    let output = run_files(&[(
        "example/bytes/bytes.xur",
        include_str!("../../../../example/bytes/bytes.xur"),
    )]);
    assert_eq!(
        output,
        Ok("00000000  58 55 52 21 01 00 03 00 ad de 00 00 ef be 00 00\n00000010  2a 00 00 00\nentries: Ok([57005, 48879, 1337])\nErr(\"not a XUR! file\")\nmagic at 1\n".into())
    );
}

#[test]
fn structs_have_named_fields() {
    let src = r#"
        struct Point { x: i64, y: i64 }
        enum Shape { Circle { r: f64 }, Rect { w: f64, h: f64 } }
        fn area(s: Shape) -> f64 {
            match s { Shape::Circle { r } => 3.0 * r * r, Shape::Rect { w, h: height } => w * height }
        }
        fn main() {
            let y = 2;
            let p = Point { y, x: 1 };
            let q = p;
            p.x = 10;
            let Point { x, .. } = p;
            std::io::println("{} {} {} {}", p, q.x, x, area(Shape::Rect { w: 2.0, h: 3.0 }));
        }
    "#;
    assert_eq!(run(src), Ok("Point { x: 10, y: 2 } 1 10 6\n".into()));
}

#[test]
fn nested_fields_are_assigned_through_copies() {
    let src = r#"
        struct Inner { n: i64 }
        struct Outer { inner: Inner, items: [i64] }
        fn main() {
            let o = Outer { inner: Inner { n: 1 }, items: [1] };
            o.inner.n = 5;
            o.items[0] = 7;
            std::io::println("{}", o);
        }
    "#;
    assert_eq!(
        run(src),
        Ok("Outer { inner: Inner { n: 5 }, items: [7] }\n".into())
    );
}

#[test]
fn struct_literal_errors() {
    let with = |body: &str| {
        run(&format!(
            "struct P {{ x: u8, y: u8 }} fn main() {{ {body} }}"
        ))
    };
    assert_eq!(with("P { x: 1 };"), Err("missing field(s) `y`".into()));
    assert_eq!(
        with("P { x: 1, y: 2, z: 3 };"),
        Err("no field `z` in this struct".into())
    );
    assert_eq!(
        with("P { x: 1, x: 2, y: 3 };"),
        Err("field `x` specified more than once".into())
    );
    assert_eq!(
        with("P { x: 300, y: 0 };"),
        Err("expected `u8`, found 300".into())
    );
    assert_eq!(
        with("let p = P { x: 1, y: 2 }; p.z;"),
        Err("no field `z` on `P`".into())
    );
    assert_eq!(
        with("let P { x } = P { x: 1, y: 2 };"),
        Err("pattern does not mention field(s) `y`".into())
    );
}

#[test]
fn the_structs_example_runs() {
    let output = run_files(&[(
        "example/lang/structs.xur",
        include_str!("../../../../example/lang/structs.xur"),
    )]);
    assert_eq!(
        output,
        Ok(concat!(
            "Player { name: \"ada\", pos: Point { x: 0, y: 0 }, health: 100 }\n",
            "Moved { dx: 3, dy: -1 } -> ada at (3, -1), health 100\n",
            "Hit { damage: 30 } -> ada at (3, -1), health 70\n",
            "Moved { dx: 1, dy: 1 } -> ada at (4, 0), health 70\n",
            "start is still at Point { x: 0, y: 0 }\n",
        )
        .into())
    );
}

#[test]
fn reflection_lists_reads_and_calls() {
    let src = r#"
        use std::reflect;
        struct Point { x: i64, y: i64 }
        enum Shape { Circle(f64), Rect { w: f64, h: f64 } }
        impl Point {
            pub fn origin() -> Self { Point { x: 0, y: 0 } }
            pub fn sum(self) -> i64 { self.x + self.y }
            pub fn scaled(self, k: i64) -> Self { Point { x: self.x * k, y: self.y * k } }
        }
        fn main() {
            let p = Point { x: 1, y: 2 };
            let io = std::io;
            io::println("{} {} {}", reflect::type_name(p), reflect::fields(p), reflect::methods(p));
            io::println("{} {} {}", reflect::get(p, "y"), reflect::set(p, "x", 9), reflect::call(p, "scaled", [3]));
            io::println("{} {}", reflect::fields(Shape::Rect { w: 1.0, h: 2.0 }), reflect::type_name(Shape::Circle(1.0)));
            io::println("{} {} {}", reflect::fields((1, 2)), reflect::get((1, 2), "1"), reflect::has_method([1], "push"));
            io::println("{} {}", reflect::try_get(p, "z"), reflect::call("a,b", "split", [","]));
            let (sender, receiver) = std::sync::channel();
            io::println("{} {}", reflect::type_name(sender), reflect::methods(sender));
            reflect::call(sender, "send", [5]);
            io::println("{}", receiver.recv());
        }
    "#;
    assert_eq!(
        run(src),
        Ok(concat!(
            "Point [\"x\", \"y\"] [\"sum\", \"scaled\"]\n",
            "2 Point { x: 9, y: 2 } Point { x: 3, y: 6 }\n",
            "[\"w\", \"h\"] Shape::Circle\n",
            "[\"0\", \"1\"] 2 true\n",
            "None [\"a\", \"b\"]\n",
            "Sender [\"send\"]\n",
            "Some(5)\n",
        )
        .into())
    );
    assert_eq!(
        run("fn main() { std::reflect::call(1, \"nope\", []); }"),
        Err("no method `nope` on integer".into())
    );
}

#[test]
fn the_reflect_example_runs() {
    let output = run_files(&[(
        "example/reflect/reflect.xur",
        include_str!("../../../../example/reflect/reflect.xur"),
    )]);
    assert_eq!(
        output,
        Ok(concat!(
            "robot: Robot\n  name = r2\n  pos: Pos\n    x = 0\n    y = 0\n  battery = 3\n",
            "commands: [\"forward\", \"right\", \"recharge\"]\n",
            "forward 2: now at (0, 2), battery 2\n",
            "right 1: now at (1, 2), battery 1\n",
            "jump 3: unknown command\n",
            "recharge: now at (1, 2), battery 100\n",
            "forward 5: now at (1, 7), battery 99\n",
            "\n--- function reflection ---\n",
            "Robot::forward:\n",
            "  params:      2\n",
            "  param_names: [\"self\", \"steps\"]\n",
            "  param_types: [Some(Robot), Some(i64)]\n",
            "  return_type: Some(Robot)\n",
        )
        .into())
    );
}

#[test]
fn layouts_follow_repr_and_field_attributes() {
    let src = r#"
        use std::reflect;
        #[repr(C)] struct C { a: u8, b: u64, c: u16 }
        #[repr(packed)] struct P { a: u8, b: u64, c: u16 }
        #[repr(align(32))] struct A { a: u8 }
        #[endian(Big)] struct B { a: u16, #[field(offset = 4)] b: i8 }
        struct N { inner: B, tail: u8 }
        fn main() -> Result<()> {
            let io = std::io;
            io::println("{}", reflect::layout::<C>());
            io::println("{}", reflect::layout::<P>());
            io::println("{}", reflect::layout::<A>());
            let b = reflect::layout::<B>();
            let data = b.to_bytes(B { a: 0x0102, b: -2 });
            io::println("{} {}", data.to_hex(), b.from_bytes(data)?);
            io::println("{}", reflect::layout_of(N { inner: B { a: 1, b: 1 }, tail: 0 }));
            Ok(())
        }
    "#;
    assert_eq!(
        run(src),
        Ok(concat!(
            "C (size 24, align 8) { a: u8 @ 0, b: u64 @ 8, c: u16 @ 16 }\n",
            "P (size 11, align 1) { a: u8 @ 0, b: u64 @ 1, c: u16 @ 9 }\n",
            "A (size 32, align 32) { a: u8 @ 0 }\n",
            "01020000fe00 B { a: 258, b: -2 }\n",
            "N (size 8, align 2) { inner: B @ 0, tail: u8 @ 6 }\n",
        )
        .into())
    );
}

#[test]
fn layout_errors() {
    let with =
        |items: &str, body: &str| run(&format!("use std::reflect; {items} fn main() {{ {body} }}"));
    assert_eq!(
        with(
            "struct S { a: u32, #[field(offset = 2)] b: u8 }",
            "reflect::layout::<S>();"
        ),
        Err("field `b` at offset 2 overlaps the field before it, which ends at 4".into())
    );
    assert_eq!(
        with("struct S { a: bytes }", "reflect::layout::<S>();"),
        Err("field `a`: `bytes` fields need a size: `#[field(size = n)]`".into())
    );
    assert_eq!(
        with("struct S { a: str }", "reflect::layout::<S>();"),
        Err("field `a`: `str` has no layout".into())
    );
    assert_eq!(
        with(
            "struct S { a: u8 }",
            "reflect::layout::<S>().to_bytes(S { a: 1 }); reflect::layout::<S>().write(b\"\", 0, S { a: 1 });"
        ),
        Err("`S` needs 1 byte(s) at offset 0, but there are only 0".into())
    );
    assert_eq!(
        with(
            "",
            "reflect::Layout::new(\"x\").field(\"a\", \"u8\").to_bytes((300,));"
        ),
        Err("no field `a` on tuple".into())
    );
    assert_eq!(
        with(
            "struct S { a: i64 }",
            "reflect::Layout::new(\"x\").field(\"a\", \"u8\").to_bytes(S { a: 300 });"
        ),
        Err("300 does not fit in field `a` (u8)".into())
    );
    assert_eq!(
        with("", "reflect::Layout::new(\"x\").field(\"a\", \"u3\");"),
        Err("`u3` is not a primitive type".into())
    );
}

#[test]
fn the_layout_example_runs() {
    let output = run_files(&[(
        "example/reflect/layout.xur",
        include_str!("../../../../example/reflect/layout.xur"),
    )]);
    assert_eq!(output, Ok("Padded (size 8, align 4) { flag: u8 @ 0, value: u32 @ 4 }\nTagged (size 16, align 16) { tag: bytes[4] @ 0, value: u32 @ 8 }\n58555200000000000000cafe00000000\nBitmap (size 30, align 1) { file: FileHeader @ 0, info: InfoHeader @ 14 }\n38 bytes: 424d26000000000000001e000000100000000200000001000000010018000000ffff00000000\n2x1 pixels at offset 30\n  magic u16 at 0\n  size u32 at 2\n  reserved u32 at 6\n  pixels_at u32 at 10\nRecord (size 12, align 4) { id: u16 @ 0, score: f32 @ 4, alive: bool @ 8 }\n000000000000000000000000070000000000c03f01000000\n{ id: 7, score: 1.5, alive: true }\nLE layout: FileHeader (size 14, align 1) { magic: u16 @ 0, size: u32 @ 2, reserved: u32 @ 6, pixels_at: u32 @ 10 }\nBE layout: FileHeader (size 14, align 1) { magic: u16 @ 0, size: u32 @ 2, reserved: u32 @ 6, pixels_at: u32 @ 10 }\nLE bytes: 424d640000000000000036000000\nBE bytes: 4d42000000640000000000000036\nFrom BE: magic=19778, size=100, pixels_at=54\nBE bytes read as LE: magic=16973, size=1677721600\n".into()));
}

#[test]
fn reflection_names_variants() {
    let src = r#"
        enum Shape { Circle(f64), Square }
        struct Point { x: i64 }
        fn main() {
            let v = std::reflect::variant;
            std::io::println("{} {} {}", v(Shape::Circle(1.0)), v(Shape::Square), v(Point { x: 1 }));
        }
    "#;
    assert_eq!(
        run(src),
        Ok("Some(\"Circle\") Some(\"Square\") None\n".into())
    );
}

#[test]
fn structs_know_their_bytes() {
    let src = r#"
        use std::mem;
        #[endian(Big)]
        struct Header { magic: u16, #[field(offset = 4)] len: u32 }
        struct Own { a: u8 }
        impl Own { pub fn byte_size(self) -> str { "mine" } }
        enum Packet { Ping { id: u16 } }
        fn main() {
            let h = Header { magic: 0x4d5a, len: 3 };
            let io = std::io;
            io::println("{} {} {} {}", h.to_bytes().to_hex(), h.byte_size(), mem::size_of::<Header>(), mem::align_of::<Header>());
            io::println("{} {}", mem::from_bytes::<Header>(h.to_bytes()), mem::size_of_val(h));
            io::println("{} {}", Own { a: 1 }.byte_size(), Own { a: 1 }.to_bytes());
            io::println("{}", Packet::Ping { id: 1 }.to_bytes());
        }
    "#;
    assert_eq!(
        run(src),
        Ok(concat!(
            "4d5a000000000003 8 8 4\n",
            "Header { magic: 19802, len: 3 } 8\n",
            "mine b\"\\x01\"\n",
            "b\"\\x01\\x00\"\n",
        )
        .into())
    );
    assert_eq!(
        run("struct S { name: str } fn main() { S { name: \"x\" }.to_bytes(); }"),
        Err("field `name`: `str` has no layout".into())
    );
}
