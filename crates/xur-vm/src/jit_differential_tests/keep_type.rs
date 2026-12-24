//! Assigning to a variable without a written type, compiled.

use super::*;

differential!(
    assigned_numbers_keep_the_first_ones_type,
    ["sum", "count", "sizes", "bytes"],
    "1.6500000953674316 10 5 u8 6\n",
    r#"
    #[jit(always)]
    fn sum(x: f32, n: i64) -> f32 {
        let v = x * 0.0 as f32;
        for i in 0..n { v = v + x * 0.5; }
        v
    }
    #[jit(always)]
    fn count(n: i64) -> i64 { let total = 0; for i in 0..n { total = total + i; } total }
    #[jit(always)]
    fn sizes(first: usize) -> usize { let n = first; n = n + 2; n }
    #[jit(always)]
    fn bytes(b: u8) -> u8 { let best = b; if b < 6 { best = b + 1; } best }
    fn main() {
        let b = bytes(5);
        std::io::println("{} {} {} {} {}",
            sum(1.1, 3) as f64, count(5), sizes(3), std::any::type_of(b), b);
    }"#
);

differential!(
    assigned_heap_values_keep_the_first_ones_type,
    ["join", "last", "point"],
    "aab c Point { x: 3 }\n",
    r#"
    struct Point { x: i64 }
    #[jit(always)]
    fn join(s: str, n: i64) -> str { let out = s; for i in 0..n { out = s + out; } out }
    #[jit(always)]
    fn last(xs: [str]) -> str { let l = xs[0]; for x in xs { l = x; } l }
    #[jit(always)]
    fn point(p: Point, q: Point) -> Point { let r = p; r = q; r }
    fn main() {
        std::io::println("{} {} {}", join("a", 1) + "b", last(["a", "b", "c"]),
            point(Point { x: 1 }, Point { x: 3 }));
    }"#
);
