//! Integer arithmetic, casts and floats.

use super::*;

// ---- integer arithmetic ---------------------------------------------------

differential!(
    signed_division_and_remainder_round_toward_zero,
    ["f"],
    "-3 -1 3 1 -3 1\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> str { std::fmt::format("{} {}", a / b, a % b) }
    fn main() {
        std::io::println("{} {} {}", f(-7, 2), f(7, 2), f(7, -2));
    }"#
);

differential!(
    compound_assignments,
    ["f"],
    "4 15 4 2\n",
    r#"
    #[jit(always)]
    fn f(a: i64, xs: [i64]) -> i64 {
        let i = 0;
        a += 2; a -= 1; a *= 6; a /= 2; a %= 13; a <<= 3; a >>= 2;
        xs[i] += a;
        i += 1;
        xs[i] *= 3;
        a
    }
    fn main() {
        let xs = [0, 5];
        let a = f(4, xs);
        std::io::println("{} {} {} {}", xs[0], xs[1], a, xs.len());
    }"#
);

differential!(
    division_by_zero_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> i64 { a / b }
    fn main() { std::io::println("{}", f(1, 0)); }"#
);

differential!(
    remainder_by_zero_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> i64 { a % b }
    fn main() { std::io::println("{}", f(1, 0)); }"#
);

differential!(
    i64_min_divided_by_minus_one,
    ["f"],
    "-9223372036854775808\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> i64 { a / b }
    fn main() { std::io::println("{}", f(-9223372036854775807 - 1, -1)); }"#
);

differential!(
    i64_add_overflow,
    ["f"],
    "-9223372036854775808\n",
    r#"
    #[jit(always)]
    fn f(a: i64) -> i64 { a + 1 }
    fn main() { std::io::println("{}", f(9223372036854775807)); }"#
);

differential!(
    i64_mul_overflow,
    ["f"],
    "0\n",
    r#"
    #[jit(always)]
    fn f(a: i64) -> i64 { a * a }
    fn main() { std::io::println("{}", f(4294967296)); }"#
);

differential!(
    narrow_signed_arithmetic,
    ["f"],
    "-56\n",
    r#"
    #[jit(always)]
    fn f(a: i8, b: i8) -> i8 { a + b }
    fn main() { std::io::println("{}", f(100 as i8, 100 as i8)); }"#
);

differential!(
    narrow_unsigned_arithmetic_in_range,
    ["f"],
    "250\n",
    r#"
    #[jit(always)]
    fn f(a: u8, b: u8) -> u8 { a + b }
    fn main() { std::io::println("{}", f(200 as u8, 50 as u8)); }"#
);

differential!(
    unsigned_subtraction_below_zero,
    ["f"],
    "4294967295\n",
    r#"
    #[jit(always)]
    fn f(a: u32, b: u32) -> u32 { a - b }
    fn main() { std::io::println("{}", f(1 as u32, 2 as u32)); }"#
);

differential!(
    u64_above_i64_max,
    ["f"],
    "18446744073709551615 true\n",
    r#"
    #[jit(always)]
    fn f(a: u64) -> str { std::fmt::format("{} {}", a, a > (1 as u64)) }
    fn main() { std::io::println("{}", f((0 as u64) - (1 as u64))); }"#
);

differential!(
    unsigned_division_and_comparison,
    ["f"],
    "2147483647 1 true\n",
    r#"
    #[jit(always)]
    fn f(a: u32, b: u32) -> str { std::fmt::format("{} {} {}", a / b, a % b, a > b) }
    fn main() { std::io::println("{}", f(4294967295 as u32, 2 as u32)); }"#
);

differential!(
    bitwise_and_shifts,
    ["f"],
    "8 14 6 -16 -1 -1\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> str {
        std::fmt::format("{} {} {} {} {} {}", a & b, a | b, a ^ b, -1 << 4, -8 >> 3, -1 >> 2)
    }
    fn main() { std::io::println("{}", f(12, 10)); }"#
);

differential!(
    shift_by_large_amounts,
    ["f"],
    "-9223372036854775808 1\n",
    r#"
    #[jit(always)]
    fn f(a: i64, s: i64) -> i64 { a << s }
    fn main() { std::io::println("{} {}", f(1, 63), f(1, 64)); }"#
);

differential!(
    unary_negation_and_not,
    ["f"],
    "-5 false 5\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: bool) -> str { std::fmt::format("{} {} {}", -a, !b, -(-a)) }
    fn main() { std::io::println("{}", f(5, true)); }"#
);

differential!(
    negating_i64_min,
    ["f"],
    "-9223372036854775808\n",
    r#"
    #[jit(always)]
    fn f(a: i64) -> i64 { -a }
    fn main() { std::io::println("{}", f(-9223372036854775807 - 1)); }"#
);

differential!(
    negating_a_widened_unsigned_value,
    ["f"],
    "-1 -1 false -200\n",
    r#"
    #[jit(always)]
    fn f(a: u64, b: u8) -> str {
        let n = -(a as i64);
        std::fmt::format("{} {} {} {}", n, n >> 2, n > 0, -(b as i64))
    }
    fn main() { std::io::println("{}", f(1 as u64, 200 as u8)); }"#
);

// ---- casts ----------------------------------------------------------------

differential!(
    integer_casts_between_widths,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(a: i64) -> str {
        std::fmt::format("{} {} {} {}", a as u8, a as i8, a as u16, a as i32)
    }
    fn main() { std::io::println("{}", f(300)); std::io::println("{}", f(-1)); }"#
);

differential!(
    integer_casts_in_range,
    ["f"],
    "100 100 100 100\n",
    r#"
    #[jit(always)]
    fn f(a: i64) -> str {
        std::fmt::format("{} {} {} {}", a as u8, a as i8, a as u16, a as i32)
    }
    fn main() { std::io::println("{}", f(100)); }"#
);

differential!(
    float_to_int_and_back,
    [],
    "",
    r#"
    #[jit(always)]
    fn f(x: f64) -> str { std::fmt::format("{} {}", x as i64, (x as i64) as f64) }
    fn main() {
        std::io::println("{}", f(3.9));
        std::io::println("{}", f(-3.9));
        std::io::println("{}", f(1000000000000000000000000000000.0));
    }"#
);

// ---- floats ---------------------------------------------------------------

differential!(
    float_arithmetic_and_comparison,
    ["f"],
    "4 -1 3.75 0.6 true false\n",
    r#"
    #[jit(always)]
    fn f(a: f64, b: f64) -> str {
        std::fmt::format("{} {} {} {} {} {}", a + b, a - b, a * b, a / b, a < b, a == b)
    }
    fn main() { std::io::println("{}", f(1.5, 2.5)); }"#
);

differential!(
    float_division_by_zero_and_nan,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(a: f64, b: f64) -> str {
        let n = (a - a) / (b - b);
        std::fmt::format("{} {} {} {} {}", a / (b - b), -a / (b - b), n == n, n != n, n < 1.0)
    }
    fn main() { std::io::println("{}", f(1.0, 2.0)); }"#
);

differential!(
    float_remainder,
    ["f"],
    "1.5 -1.5\n",
    r#"
    #[jit(always)]
    fn f(a: f64, b: f64) -> f64 { a % b }
    fn main() { std::io::println("{} {}", f(7.5, 2.0), f(-7.5, 2.0)); }"#
);

differential!(
    f32_arithmetic_rounds_to_f32,
    ["f"],
    "0.4\n",
    r#"
    #[jit(always)]
    fn f(a: f32, b: f32) -> f32 { a * b + a }
    fn main() { std::io::println("{}", f(0.1 as f32, 3.0 as f32)); }"#
);

// ---- shifts: the count has its own type ------------------------------------

differential!(
    a_shift_count_of_another_width_does_not_narrow_the_value,
    ["f", "g", "h", "k"],
    "1024 4 -2 1024 1024\n",
    r#"
    #[jit(always)]
    fn f(n: u8) -> i64 { 1 << n }
    #[jit(always)]
    fn g(x: u8, n: i64) -> u8 { x << n }
    #[jit(always)]
    fn h(x: i8, n: u64) -> i8 { x >> n }
    #[jit(always)]
    fn k(n: u8) { 1 << n }
    fn main() {
        let ten: u8 = 10;
        let one: u8 = 1;
        let low: i8 = -8;
        let two: u64 = 2;
        std::io::println("{} {} {} {} {}", f(ten), g(one, 10), h(low, two), k(ten), 1 << ten);
    }"#
);
differential!(
    a_shift_by_a_huge_unsigned_count_raises,
    ["f"],
    "",
    r#"
    #[jit(always)]
    fn f(x: i64, n: u64) -> i64 { x << n }
    fn main() {
        let huge: u64 = 18446744073709551615;
        std::io::println("{}", f(1, huge));
    }"#
);

differential!(
    a_usize_passed_through_stays_a_usize,
    ["g", "h"],
    "3 4 4 [4]\n",
    r#"
    #[jit(always)]
    fn g(n: _) { let m = n; m }
    #[jit(always)]
    fn h(n: usize) -> usize { n + 1 }
    fn show(n: usize) -> usize { n }
    fn main() {
        let n = [1, 2, 3].len();
        let small: u8 = 1;
        let sizes: [usize] = [h(n)];
        std::io::println("{} {} {} {}", show(g(n)), g(n) + small, show(h(n)), sizes);
    }"#
);

// ---- operators a bool does not have ---------------------------------------

differential!(
    negating_a_bool_raises,
    [],
    "",
    r#"
    #[jit(always)]
    fn f(a: bool) -> bool { -a }
    fn main() { std::io::println("{}", f(true)); }"#
);

differential!(
    ordering_bools_raises,
    [],
    "",
    r#"
    #[jit(always)]
    fn f(a: bool, b: bool) -> bool { a < b }
    fn main() { std::io::println("{}", f(false, true)); }"#
);

differential!(
    adding_bools_raises,
    [],
    "",
    r#"
    #[jit(always)]
    fn f(a: bool, b: bool) -> bool { a + b }
    fn main() { std::io::println("{}", f(false, true)); }"#
);

// ---- negating an unsigned integer ------------------------------------------

differential!(
    negating_an_unsigned_integer_raises,
    [],
    "",
    r#"
    #[jit(always)]
    fn f(a: u8) -> i8 { -a }
    fn main() { let a: u8 = 200; std::io::println("{}", f(a)); }"#
);

differential!(
    negating_a_usize_raises,
    [],
    "",
    r#"
    #[jit(always)]
    fn f(n: usize) { -n }
    fn main() { let n: usize = 5; std::io::println("{}", f(n)); }"#
);

differential!(
    negating_signed_integers_and_literals_still_works,
    ["f"],
    "-5 -7 3 -200\n",
    r#"
    #[jit(always)]
    fn f(a: i64, b: i64) -> i64 { let c = -a; c + -b }
    fn main() {
        let a: i8 = 5;
        let small: u8 = 3;
        std::io::println("{} {} {} {}", -a, f(5, 2), small + -0, -200);
    }"#
);

// ---- a local with a declared integer type ----------------------------------

differential!(
    a_loop_over_a_local_declared_u32_compiles,
    ["count", "accumulate"],
    "10 7\n",
    r#"
    #[jit(always)]
    fn count(limit: u32) -> u32 {
        let n: u32 = 0;
        while n < limit { n = n + 1; }
        n
    }
    #[jit(always)]
    fn accumulate(limit: i64) -> u8 {
        let total: u8 = 1;
        let i = 0;
        while i < limit { total = total + 2; i = i + 1; }
        total
    }
    fn main() { std::io::println("{} {}", count(10), accumulate(3)); }"#
);

differential!(
    a_usize_and_an_isize_leave_compiled_code_as_what_they_are,
    ["f", "size_of_it"],
    "usize isize u64 i64 isize i64 [3, 3] usize usize Pair { a: 3, b: 4 } usize\n",
    r#"
    use std::any::type_of;
    struct Pair { a: usize, b: isize }
    #[jit(always)]
    fn size_of_it(n: usize) -> usize { n }
    #[jit(always)]
    fn f(a: usize, b: isize) {
        let sizes: [usize] = [];
        sizes.push(a);
        sizes.push(a);
        let copy = a;
        let pair = Pair { a: a, b: b };
        std::io::println("{} {} {} {} {} {} {} {} {} {} {}", type_of(a), type_of(b),
            type_of(a + 1), type_of(b + 1), type_of(~b), type_of(b * 2), sizes,
            type_of(copy), type_of(size_of_it(a)), pair, type_of(pair.a));
    }
    fn main() { f(3, 4); }"#
);

differential!(
    a_usize_variable_that_is_added_to_stays_one,
    ["main::closure#0", "main::closure#1", "total"],
    "300 usize usize usize 300 isize\n",
    r#"
    use std::any::type_of;
    #[jit(always)]
    fn total(n: i64) -> usize {
        let sum: usize = 0;
        let i = 0;
        while i < n { sum = sum + 1; i = i + 1; }
        sum
    }
    fn main() {
        let size: usize = 0;
        let step: isize = 0;
        let kinds = [];
        let bump = || { size = size + 1; if size == 300 { kinds.push(type_of(size)); } size };
        let back = |by| { step = step + by; step };
        let last = bump();
        let i = 1;
        while i < 300 { last = bump(); back(1); i = i + 1; }
        let steps = back(1);
        std::io::println("{} {} {} {} {} {}", last, type_of(last), kinds[0],
            type_of(total(5)), steps, type_of(steps));
    }"#
);
