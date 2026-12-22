//! The `?` operator and `let Variant(..) = value?;`.

use super::run;

#[test]
fn a_struct_pattern_binds_the_unwrapped_value() {
    let src = r#"
        struct Point { x: i64, y: i64 }
        struct Pair(i64, i64);
        fn parse(ok: bool) -> Result<Point, str> {
            if ok { Ok(Point { x: 1, y: 2 }) } else { Err("bad point") }
        }
        fn pair() -> Result<Pair, str> { Ok(Pair(3, 4)) }
        fn sum(ok: bool) -> Result<i64, str> {
            let Point { x, y } = parse(ok)?;
            let Pair(a, b) = pair()?;
            let [first, second] = Ok([5, 6])?;
            Ok(x + y + a + b + first + second)
        }
        fn main() {
            std::io::println("{} {}", sum(true), sum(false));
        }"#;
    assert_eq!(run(src), Ok("Ok(21) Err(\"bad point\")\n".into()));
}

#[test]
fn a_try_variant_pattern_binds_or_returns_the_value() {
    let src = r#"
        fn half(n: i64) -> Result<i64, str> {
            if n % 2 == 0 { Ok(n / 2) } else { Err("odd") }
        }
        fn quarter(n: i64) -> Result<i64, str> {
            let Ok(h) = half(n)?;
            half(h)
        }
        fn first(xs: [i64]) -> Option<i64> {
            let Some(x) = xs.first()?;
            Some(x + 1)
        }
        fn main() {
            std::io::println("{} {} {} {}", quarter(8), quarter(5), first([1]), first([]));
        }"#;
    assert_eq!(run(src), Ok("Ok(2) Err(\"odd\") Some(2) None\n".into()));
}
