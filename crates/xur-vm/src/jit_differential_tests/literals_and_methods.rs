//! Literals, native results, method calls and type arguments.

use super::*;

// ---- list literals with a written element type -------------------------------

differential!(
    a_list_literal_with_a_written_type,
    ["triple", "bytes_of", "words"],
    "[3, 4, 7] [1, 200] [\"a\", \"b\"]\n",
    r#"
    #[jit(always)]
    fn triple(a: i64, b: i64) -> [i64] { [a, b, a + b] }
    #[jit(always)]
    fn bytes_of(a: i64, b: i64) -> [u8] { [a, b] }
    #[jit(always)]
    fn words(a: str) -> [str] { [a, "b"] }
    fn main() {
        std::io::println("{} {} {}", triple(3, 4), bytes_of(1, 200), words("a"));
    }"#
);

differential!(
    a_list_literal_item_out_of_range_raises,
    ["bytes_of"],
    "",
    r#"
    #[jit(always)]
    fn bytes_of(a: i64) -> [u8] { [a, 1] }
    fn main() { std::io::println("{}", bytes_of(300)); }"#
);

differential!(
    a_list_literal_item_of_the_wrong_type_raises,
    ["ints_of"],
    "[1, 2]\n",
    r#"
    #[jit(always)]
    fn ints_of(a: _) -> [i64] { [1, a] }
    fn main() {
        std::io::println("{}", ints_of(2));
        std::io::println("{}", ints_of("two"));
    }"#
);

// ---- scalar literals in heap registers ---------------------------------------

differential!(
    a_literal_compared_with_an_untyped_value,
    ["classify", "is_half", "is_on"],
    "one zero other true false true\n",
    r#"
    #[jit(always)]
    fn classify(id: _) -> str {
        if id == 1 { "one" } else if id == 0 { "zero" } else { "other" }
    }
    #[jit(always)]
    fn is_half(x: _) -> bool { x == 0.5 }
    #[jit(always)]
    fn is_on(flag: _) -> bool { flag == true }
    fn main() {
        std::io::println("{} {} {} {} {} {}",
            classify(1), classify(0), classify(7), is_half(0.5), is_half(1.5), is_on(true));
    }"#
);

differential!(
    an_enum_built_beside_an_untyped_param,
    ["fetch_user"],
    "alice none limited\n",
    r#"
    enum ApiResult<T> { Success(T), NotFound, RateLimited(i64) }
    #[jit(always)]
    fn fetch_user(id: _) -> ApiResult<str> {
        if id == 1 { ApiResult::Success("alice") }
        else if id == 0 { ApiResult::NotFound }
        else { ApiResult::RateLimited(60) }
    }
    fn show(r: ApiResult<str>) -> str {
        match r {
            ApiResult::Success(name) => name,
            ApiResult::NotFound => "none",
            ApiResult::RateLimited(_) => "limited",
        }
    }
    fn main() {
        std::io::println("{} {} {}", show(fetch_user(1)), show(fetch_user(0)), show(fetch_user(5)));
    }"#
);

differential!(
    a_literal_beside_an_untyped_method_result,
    ["main::closure#0", "main::closure#1"],
    "100 200\n",
    r#"
    use std::cell;
    fn main() {
        // `w.len()` and `counter.get()` have no declared result type, so the
        // literals beside them are heap values too.
        let long = 0;
        let is_long = |w| w.len() > 10;
        let counter = cell::Cell::new(0);
        let bump = || { let prev = counter.get(); counter.set(prev + 1); };
        for i in 0..200 {
            if is_long(if i % 2 == 0 { "bbbbbbbbbbbbb" } else { "a" }) { long = long + 1; }
            bump();
        }
        std::io::println("{} {}", long, counter.get());
    }"#
);

// ---- native method results and range bounds ---------------------------------

differential!(
    a_range_loop_bounded_by_a_native_u16_result,
    ["parse"],
    "[57005, 48879, 1337]\n",
    r#"
    #[jit(always)]
    fn parse(data: bytes) -> [i64] {
        let count = data.read_u16_le(0);
        let entries: [i64] = [];
        for i in 0..count {
            entries.push(data.read_u32_le(2 + i * 4));
        }
        entries
    }
    fn main() {
        let data = b"\x03\x00\xad\xde\x00\x00\xef\xbe\x00\x00\x39\x05\x00\x00";
        std::io::println("{}", parse(data));
    }"#
);

differential!(
    a_range_loop_with_a_negative_narrow_bound,
    ["span_sum"],
    "-2 -5\n",
    r#"
    #[jit(always)]
    fn span_sum(lo: i8, hi: u8) -> i64 {
        let total = 0;
        for i in lo..hi { total = total + i; }
        total
    }
    fn main() { std::io::println("{} {}", span_sum(-2, 2), span_sum(-5, 0) + 10); }"#
);

differential!(
    arithmetic_on_a_narrow_native_result,
    ["scaled", "longest"],
    "64 5\n",
    r#"
    #[jit(always)]
    fn scaled(data: bytes) -> u8 {
        let b = data.read_u8(0);
        b * 200
    }
    #[jit(always)]
    fn longest(words: [str]) -> i64 {
        let best = 0;
        for w in words { if w.len() > best { best = w.len(); } }
        best
    }
    fn main() {
        std::io::println("{} {}", scaled(b"\xc8"), longest(["ab", "abcde", "abc"]));
    }"#
);

// ---- integer literals in arithmetic ------------------------------------------

differential!(
    a_literal_takes_its_operands_type,
    ["scale", "mask", "below", "grow", "count_up"],
    "64 u8 255 4294967295 0 i64\n",
    r#"
    use std::any::type_of;
    // An integer literal takes the type of the operand it meets: `x * 200`
    // with a u8 `x` is u8 arithmetic, wrapping (40000 is 64 at 8 bits).
    #[jit(always)]
    fn scale(x: u8) -> u8 { x * 200 }
    #[jit(always)]
    fn mask(x: u16) -> u16 { x & 255 }
    #[jit(always)]
    fn below(x: u32) -> u32 { x - 1 }
    #[jit(always)]
    fn grow(x: u64) -> u64 { x + 1 }
    // Literals only: untyped, returned as one (reading as i64).
    #[jit(always)]
    fn count_up() {
        let i = 0;
        while i < 10 { i = i + 1; }
        i - 10
    }
    fn main() {
        let s = scale(200);
        let max = b"\xff\xff\xff\xff\xff\xff\xff\xff".read_u64_le(0);
        let c = count_up();
        std::io::println("{} {} {} {} {} {}",
            s, type_of(s), mask(65535), below(0), grow(max), type_of(c));
    }"#
);

differential!(
    a_literal_that_does_not_fit_its_operand_raises,
    [],
    "",
    r#"
    #[jit(always)]
    fn bump(x: u8) -> u8 { x + 300 }
    fn main() { std::io::println("{}", bump(1)); }"#
);

differential!(
    an_untyped_result_takes_the_type_it_meets_later,
    ["five", "main::closure#0"],
    "15 u8 212 u8\n",
    r#"
    use std::any::type_of;
    // `five` returns an untyped literal, and the closure adds an untyped
    // capture to untyped arguments, so both results meet the u8 as literals
    // do: they take its type.
    #[jit(always)]
    fn five() { 5 }
    fn main() {
        let byte: u8 = 10;
        let n = 3;
        let add_n = |x| x + n;
        let last = 0;
        let i = 0;
        while i < 200 { last = add_n(i); i = i + 1; }
        let sum = byte + five();
        let late = byte + last;
        std::io::println("{} {} {} {}", sum, type_of(sum), late, type_of(late));
    }"#
);

differential!(
    a_literal_retyped_by_its_let_stays_narrow,
    ["wraps"],
    "144 u8\n",
    r#"
    use std::any::type_of;
    #[jit(always)]
    fn wraps(y: u8) -> u8 {
        let x: u8 = 200;
        x * y
    }
    fn main() { let w = wraps(2); std::io::println("{} {}", w, type_of(w)); }"#
);

// ---- method calls on declared structs and enums ------------------------------

differential!(
    a_struct_method_call_is_a_direct_call,
    ["run", "Game::bonus", "Game::depth"],
    "4500 120\n",
    r#"
    // `game` is declared `Game`, so `game.bonus()` is `Game::bonus(game)`,
    // compiled into `run`'s group and called natively, recursion included.
    struct Game { gold: i64 }
    impl Game {
        fn bonus(self) -> i64 { self.gold * 2 }
        fn depth(self, n: i64) -> i64 { if n == 0 { 0 } else { self.gold + self.depth(n - 1) } }
    }
    #[jit(always)]
    fn run(game: Game) -> i64 {
        let t = 0;
        for i in 0..300 { t = t + game.bonus() + game.gold; }
        t
    }
    fn main() {
        let g = Game { gold: 5 };
        std::io::println("{} {}", run(g), run_depth(g));
    }
    #[jit(always)]
    fn run_depth(game: Game) -> i64 { game.depth(24) }"#
);

differential!(
    an_enum_method_call_is_a_direct_call,
    ["area", "Shape::area"],
    "12 3\n",
    r#"
    enum Shape { Rect(i64, i64), Line(i64) }
    impl Shape {
        fn area(self) -> i64 {
            match self { Shape::Rect(w, h) => w * h, Shape::Line(n) => n }
        }
    }
    #[jit(always)]
    fn area(shape: Shape) -> i64 { shape.area() }
    fn main() {
        std::io::println("{} {}", area(Shape::Rect(3, 4)), area(Shape::Line(3)));
    }"#
);

differential!(
    a_builtin_struct_method_stays_dynamic,
    ["size"],
    "8\n",
    r#"
    // `byte_size` isn't `P`'s own method: the VM's builtin struct method.
    struct P { x: i64 }
    #[jit(always)]
    fn size(p: P) -> i64 { p.byte_size() }
    fn main() { std::io::println("{}", size(P { x: 1 })); }"#
);

differential!(
    a_method_call_with_the_wrong_arity_raises,
    ["bad"],
    "",
    r#"
    struct Game { gold: i64 }
    impl Game { fn bonus(self) -> i64 { self.gold * 2 } }
    #[jit(always)]
    fn bad(g: Game) -> i64 { g.bonus(1) }
    fn main() { std::io::println("{}", bad(Game { gold: 5 })); }"#
);

differential!(
    a_method_call_on_a_captured_struct,
    ["main::closure#0", "Game::bonus"],
    "1990\n",
    r#"
    struct Game { gold: i64 }
    impl Game { fn bonus(self, by: i64) -> i64 { self.gold * by } }
    fn main() {
        let game: Game = Game { gold: 10 };
        let score = |by| game.bonus(by);
        let last = 0;
        let i = 0;
        while i < 200 { last = score(i); i = i + 1; }
        std::io::println("{}", last);
    }"#
);

// ---- type arguments ----------------------------------------------------------

differential!(
    a_matched_payload_has_its_type_argument,
    ["total", "Game::bonus"],
    "1500 0 30 -1 10\n",
    r#"
    // `o: Option<Game>` is checked down to the payload, so `game` in the
    // `Some` arm is a `Game` and `game.bonus()` a direct call.
    struct Game { gold: i64 }
    impl Game { fn bonus(self) -> i64 { self.gold * 2 } }
    #[jit(always)]
    fn total(o: Option<Game>) -> i64 {
        let t = 0;
        for i in 0..100 { t = t + match o { Some(game) => game.bonus() + game.gold, None => 0 }; }
        t
    }
    #[jit(always)]
    fn either(r: Result<Game, str>) -> i64 {
        match r { Ok(game) => game.bonus(), Err(e) => -1 }
    }
    #[jit(always)]
    fn nested(o: Option<Option<Game>>) -> i64 {
        match o { Some(Some(game)) => game.bonus(), Some(None) => 1, None => 0 }
    }
    fn main() {
        let g = Game { gold: 5 };
        std::io::println("{} {} {} {} {}", total(Some(g)), total(None),
            either(Ok(Game { gold: 15 })), either(Err("no")), nested(Some(Some(g))));
    }"#
);

differential!(
    a_list_typed_from_its_items_meets_a_type_argument,
    ["first"],
    "7\n",
    r#"
    // The list's element type comes from its items (`Option`); a written
    // `[Option<Game>]` accepts it, so an element isn't trusted to hold a Game.
    struct Game { gold: i64 }
    impl Game { fn bonus(self) -> i64 { self.gold + 2 } }
    #[jit(always)]
    fn first(xs: [Option<Game>]) -> i64 {
        match xs[0] { Some(game) => game.bonus(), None => 0 }
    }
    fn main() {
        let xs = [Some(Game { gold: 5 })];
        std::io::println("{}", first(xs));
    }"#
);

differential!(
    a_payload_of_the_wrong_type_raises,
    ["gold"],
    "",
    r#"
    struct Game { gold: i64 }
    #[jit(always)]
    fn gold(o: Option<Game>) -> i64 { match o { Some(g) => g.gold, None => 0 } }
    fn main() { std::io::println("{}", gold(Some(5))); }"#
);

// ---- methods registered with a written signature ---------------------------

// `map.len` is registered raw, with its `i64` result written beside it.

differential!(
    a_raw_methods_result_returned_as_a_narrower_integer,
    [],
    "-1 2\n",
    r#"
    struct Holder { counts: map }
    impl Holder {
        #[jit(always)]
        fn size(self, skip: bool) -> i32 { if skip { return -1; } self.counts.len() }
    }
    fn main() {
        let h = Holder { counts: #{ "a": 1, "b": 2 } };
        std::io::println("{} {}", h.size(true), h.size(false));
    }"#
);

differential!(
    a_raw_methods_result_beside_a_narrower_integer,
    [],
    "7\n",
    r#"
    #[jit(always)]
    fn grow(counts: map, amount: i32) -> _ { counts.len() + amount }
    fn main() {
        let amount: i32 = 5;
        std::io::println("{}", grow(#{ "a": 1, "b": 2 }, amount));
    }"#
);

differential!(
    a_raw_methods_result_compiles_as_its_written_type,
    ["total"],
    "12\n",
    r#"
    #[jit(always)]
    fn total(counts: map, extra: i64) -> i64 { let n = counts.len(); n * 5 + extra }
    fn main() { std::io::println("{}", total(#{ "a": 1, "b": 2 }, 2)); }"#
);

// ---- literals built from the function's own constants ----------------------

differential!(
    each_evaluation_of_a_bytes_literal_is_a_new_buffer,
    ["fill"],
    "b\"\\t\\x02\\x03\" b\"\\x01\\x02\\x03\" 0 70\n",
    r#"
    #[jit(always)]
    fn fill(n: i64) -> str {
        let seen = [];
        let i = 0;
        while i < n {
            let block = b"\x01\x02\x03";
            if i == 0 { block[0] = 9; }
            seen.push(block);
            i = i + 1;
        }
        let empty = b"";
        let long = b"0123456789012345678901234567890123456789012345678901234567890123456789";
        std::fmt::format("{} {} {} {}", seen[0], seen[1], empty.len(), long.len())
    }
    fn main() { std::io::println("{}", fill(2)); }"#
);

differential!(
    a_string_literal_keeps_its_text_whatever_is_done_with_its_value,
    ["grow"],
    "ab! ab!  2\n",
    r#"
    #[jit(always)]
    fn grow(n: i64) -> str {
        let out = "";
        let i = 0;
        while i < n {
            let word = "ab";
            word = word + "!";
            out = out + word + " ";
            i = i + 1;
        }
        let empty = "";
        out + empty + " " + std::fmt::format("{}", "é!".len())
    }
    fn main() { std::io::println("{}", grow(2)); }"#
);

differential!(
    a_hot_closure_with_literals_keeps_them_after_its_maker_returned,
    [],
    "300 x-0|x-1|x-2\n",
    r#"
    fn labeller() -> fn(i64) -> str { |i| "x-" + std::fmt::format("{}", i) + b"|".len().to_string().slice(0, 0) }
    fn main() {
        let label = labeller();
        let total = 0;
        for i in 0..300 { total = total + label(i).len() - label(i).len() + 1; }
        std::io::println("{} {}|{}|{}", total, label(0), label(1), label(2));
    }"#
);
