//! A value of a declared or cast float type is of that width, interpreted
//! and compiled.

use super::*;

differential!(
    a_cast_to_f32_rounds,
    [],
    "0.1 0.3 0.10000000149011612 false\n",
    r#"
    fn main() {
        let a = 0.1 as f32;
        std::io::println("{} {} {} {}", a, a * (3.0 as f32), a as f64, a == 0.1);
    }"#
);

differential!(
    a_declared_f32_rounds_wherever_it_is_declared,
    [],
    "0.10000000149011612 0.10000000149011612 0.10000000149011612 0.10000000149011612\n",
    r#"
    struct P { x: f32 }
    #[jit(always)]
    fn argument(x: f32) -> f64 { x as f64 }
    #[jit(always)]
    fn returned(x: f64) -> f32 { x }
    #[jit(always)]
    fn field(p: P) -> f64 { p.x as f64 }
    fn main() {
        let local: f32 = 0.1;
        std::io::println("{} {} {} {}",
            local as f64, argument(0.1), returned(0.1) as f64, field(P { x: 0.1 }));
    }"#
);

differential!(
    a_field_assigned_an_f64_keeps_its_f32,
    [],
    "0.20000000298023224\n",
    r#"
    struct P { x: f32 }
    fn main() { let p = P { x: 0.1 }; p.x = 0.2; std::io::println("{}", p.x as f64); }"#
);

differential!(
    a_declared_f64_widens_an_f32,
    [],
    "0.10000000149011612 0.20000000298023224 0.10000000149011612\n",
    r#"
    struct P { x: f64 }
    #[jit(always)]
    fn twice(x: f64) -> f64 { x + x }
    #[jit(always)]
    fn field(p: P) -> f64 { p.x }
    fn main() {
        let v = b"\xcd\xcc\xcc\x3d".read_f32_le(0);
        let wide: f64 = v;
        std::io::println("{} {} {}", wide, twice(v), field(P { x: v }));
    }"#
);

differential!(
    f32_arithmetic_is_the_same_interpreted_and_compiled,
    [],
    "0.3 0.4 0.050000004 0.15 -0.1\n",
    r#"
    #[jit(always)]
    fn product(a: f32, b: f32) -> f32 { a * b }
    #[jit(always)]
    fn chain(a: f32, b: f32) -> f32 { a * b + a }
    #[jit(always)]
    fn half(a: f32) -> f32 { a * 0.5 + 0.0000000037 }
    #[jit(always)]
    fn through_a_let(a: f32) -> f32 { let h: f32 = a * 0.5; h + a }
    #[jit(always)]
    fn negated(a: f32) -> f32 { -a }
    fn main() {
        std::io::println("{} {} {} {} {}",
            product(0.1, 3.0), chain(0.1, 3.0), half(0.1), through_a_let(0.1), negated(0.1));
    }"#
);

differential!(
    a_list_declared_f32_holds_f32s,
    [],
    "0.10000000149011612 0.20000000298023224 0.30000001192092896\n",
    r#"
    #[jit(always)]
    fn first(xs: [f32]) -> f64 { xs[0] as f64 }
    fn main() {
        let xs: [f32] = [0.1, 0.2];
        xs.push(0.3);
        std::io::println("{} {} {}", first(xs), xs[1] as f64, xs[2] as f64);
    }"#
);

differential!(
    a_list_cast_to_f32_converts_its_items,
    [],
    "0.10000000149011612 0.1\n",
    r#"
    fn main() {
        let wide = [0.1, 0.2];
        let narrow = wide as [f32];
        std::io::println("{} {}", narrow[0] as f64, wide[0]);
    }"#
);

differential!(
    a_list_of_f64s_is_no_list_of_f32s,
    [],
    "",
    r#"
    fn first(xs: [f32]) -> f32 { xs[0] }
    fn wide() -> _ { let xs: [f64] = [0.1]; xs }
    fn main() { std::io::println("{}", first(wide())); }"#
);

differential!(
    a_dynamic_value_declared_f32_rounds,
    [],
    "0.10000000149011612 0.10000000149011612\n",
    r#"
    use std::cell;
    #[jit(always)]
    fn item(xs: _) -> f32 { let x: f32 = xs[0]; x }
    #[jit(always)]
    fn held(c: cell::Cell<f32>) -> f32 { c.get() }
    fn main() {
        let c: cell::Cell<f32> = cell::new(0.1);
        std::io::println("{} {}", item([0.1]) as f64, held(c) as f64);
    }"#
);
