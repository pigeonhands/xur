//! Integer and float widths, and operations on a value and itself.

use super::*;

#[test]
fn integer_width_arithmetic_wraps_and_preserves_type() {
    // Byte indexing yields narrow (u8) values; these exercise the width rules,
    // checking both the resulting value and its type via any::type_of.
    let src = r#"
        use std::assert;
        use std::any;
        fn main() {
            let d = b"\xc8\x64\x01\x00";  // [200, 100, 1, 0], all u8
            assert::is_eq(u8, any::type_of(d[0]));
            // Overflow wraps to the operand width (u8): 200 + 100 == 44 : u8.
            assert::is_eq(d[0] + d[1], 44);
            assert::is_eq(u8, any::type_of(d[0] + d[1]));
            // A shift keeps the LEFT operand's type and masks the count to its
            // width, so 1u8 << 9 == 1u8 << 1 == 2 : u8 (not a widened 512).
            assert::is_eq(d[2] << 9, 2);
            assert::is_eq(u8, any::type_of(d[2] << 9));
            // A literal takes its typed operand's type: d[0] * 2 is u8
            // arithmetic (400 wraps to 144), and d[0] | 1 is the u8 201.
            assert::is_eq(d[0] * 2, 144);
            assert::is_eq(u8, any::type_of(d[0] * 2));
            assert::is_eq(d[0] | 1, 201);
            assert::is_eq(u8, any::type_of(d[0] | 1));
        }
    "#;
    assert_eq!(run(src), Ok(String::new()));
}

#[test]
fn float_arithmetic_preserves_width() {
    // read_f32_le yields an f32; f32 + f32 stays f32 (checked via type_of) and
    // keeps f32 precision: 0.1 + 0.2 rounds to exactly 0.3, not 0.30000000447…
    let src = r#"
        use std::assert;
        use std::any;
        fn main() {
            let d = std::bytes::zeroed(8);
            d.write_f32_le(0, 0.1);
            d.write_f32_le(4, 0.2);
            let a = d.read_f32_le(0);
            assert::is_eq(f32, any::type_of(a));
            let sum = a + d.read_f32_le(4);
            assert::is_eq(f32, any::type_of(sum));
            std::io::println("{}", sum);
        }
    "#;
    assert_eq!(run(src), Ok("0.3\n".into()));
}

#[test]
fn f64_arithmetic_follows_ieee() {
    let src = r#"
        use std::io;
        fn main() {
            let x = 1.5;
            io::println("{} {} {} {} {}", x + 2.0, x - 2.0, x * 2.0, x / 2.0, x % 1.0);
            // Dividing by zero is an infinity, not an error as for integers.
            io::println("{}", x / 0.0 > 1000000.0);
        }
    "#;
    assert_eq!(run(src), Ok("3.5 -0.5 3 0.75 0.5\ntrue\n".into()));
}

#[test]
fn comparing_a_nan_raises() {
    let result = run("fn main() { let nan = 0.0 / 0.0; let less = nan < 1.0; }");
    assert_eq!(
        result,
        Err("cannot apply `<` to float and float".to_owned())
    );
}

#[test]
fn repr_enum_equality_is_type_scoped() {
    // A repr-enum variant coerces to its discriminant only against an int, not
    // against a *different* enum that happens to share that discriminant.
    let src = r#"
        use std::assert;
        use std::io;
        #[repr(u32)] enum Color { Red = 1  Green = 2 }
        #[repr(u32)] enum Protection { Read = 1  Write = 2 }
        fn main() {
            // enum vs int still coerces (the intended feature)
            assert::is_eq(Color::Red, 1);
            assert::is_eq(Protection::Read, 1);
            // same enum: same variant equal, different variant not
            assert::is_eq(Color::Red, Color::Red);
            assert::is_ne(Color::Red, Color::Green);
            // different enum types with the same discriminant must NOT be equal
            assert::is_ne(Color::Red, Protection::Read);        // assert::repr_eq path
            assert::is_eq(Color::Red == Protection::Read, false); // values_eq path
            assert::is_eq(Color::Red == 1, true);
            io::println("ok");
        }
    "#;
    assert_eq!(run(src), Ok("ok\n".into()));
}

#[test]
fn list_to_hex_validates_bytes() {
    // Out-of-byte-range element yields an error (propagated via `?`) instead of
    // silently truncating `as u8`.
    let over =
        run(r#"fn main() -> Result<()> { std::io::println("{}", [256].to_hex()?); Ok(()) }"#);
    assert!(over.is_err(), "to_hex should reject 256, got {over:?}");
    // Non-int element errors instead of being silently dropped.
    let nonint =
        run(r#"fn main() -> Result<()> { std::io::println("{}", ["x"].to_hex()?); Ok(()) }"#);
    assert!(
        nonint.is_err(),
        "to_hex should reject a string element, got {nonint:?}"
    );
    // Valid bytes still render.
    let ok = run(
        r#"fn main() -> Result<()> { std::io::println("{}", [255, 0, 16].to_hex()?); Ok(()) }"#,
    );
    assert_eq!(ok, Ok("ff0010\n".into()));
}

#[test]
fn self_aliased_collection_ops_dont_deadlock() {
    // The receiver holds the collection's Mutex for the whole call; a locking
    // argument that aliases it (xs.zip(xs), data.find(data)) must not re-lock.
    let src = r#"
        fn main() {
            let xs = [1, 2, 3];
            let _ = xs.zip(xs);
            let data = std::bytes::from_list([1, 2, 1, 2]);
            let _ = data.find(data);
            let _ = data.starts_with(data);
            std::io::println("ok");
        }
    "#;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(run(src));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(r) => assert_eq!(r, Ok("ok\n".into())),
        Err(_) => panic!("a self-aliased collection op deadlocked (timed out)"),
    }
}

#[test]
fn deep_recursion_and_captured_closures_survive_register_reuse() {
    // Guards the register-file pool: deep recursion exercises take/recycle of
    // register buffers on the call stack, while the closure capturing `base`
    // must have that capture written back correctly before its frame is
    // recycled into the pool (a stale buffer would corrupt the captured value).
    let src = r#"
fn fact(n: i64) -> i64 { if n <= 1 { 1 } else { n * fact(n - 1) } }
fn main() {
    let base = 10;
    let add_base = |x| x + base;
    std::io::println("{} {}", fact(12), add_base(fact(5)));
}
"#;
    assert_eq!(run(src), Ok("479001600 130\n".into()));
}
