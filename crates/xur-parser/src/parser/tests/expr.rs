use xur_span::Span;

use super::show::Show;
use super::{parse_errors, parse_ok};
use crate::parser::Parser;

fn expr(src: &str) -> String {
    parse_ok(src, Parser::parse_expr).show()
}

fn expr_errors(src: &str) -> Vec<String> {
    parse_errors(src, Parser::parse_expr)
}

#[test]
fn primaries() {
    assert_eq!(expr("42"), "42");
    assert_eq!(expr("x"), "x");
    assert_eq!(expr("std::io"), "std::io");
    assert_eq!(expr(r#""hi""#), r#""hi""#);
}

#[test]
fn arithmetic_precedence() {
    assert_eq!(expr("1 + 2 * 3"), "(1 + (2 * 3))");
    assert_eq!(expr("1 * 2 + 3"), "((1 * 2) + 3)");
    assert_eq!(expr("a % b - c / d"), "((a % b) - (c / d))");
}

#[test]
fn left_associativity() {
    assert_eq!(expr("a - b - c"), "((a - b) - c)");
    assert_eq!(expr("a / b * c"), "((a / b) * c)");
}

#[test]
fn logic_and_comparison() {
    assert_eq!(expr("a || b && c"), "(a || (b && c))");
    assert_eq!(expr("a == b && c < d"), "((a == b) && (c < d))");
    assert_eq!(expr("i % 2 == 0"), "((i % 2) == 0)");
}

#[test]
fn assignment_is_right_associative_and_loosest() {
    assert_eq!(expr("a = b = c"), "(a = (b = c))");
    assert_eq!(expr("a = b || c"), "(a = (b || c))");
    assert_eq!(expr("x = 1..2"), "(x = (1..2))");
}

#[test]
fn prefix_operators() {
    assert_eq!(expr("-a * b"), "((-a) * b)");
    assert_eq!(expr("!a.b()"), "(!a.b())");
    assert_eq!(expr("--x"), "(-(-x))");
}

#[test]
fn postfix_operators() {
    assert_eq!(expr("math.div(total, count)?"), "math.div(total, count)?");
    assert_eq!(expr("a.b.c(1)(2)"), "a.b.c(1)(2)");
    assert_eq!(expr("f()?.g"), "f()?.g");
    assert_eq!(
        expr("std::any::type_name::<T>()"),
        "std::any::type_name<T>()"
    );
    assert_eq!(expr("it.collect::<Vec<T>>()"), "it.collect::<Vec<T>>()");
}

#[test]
fn ranges() {
    assert_eq!(expr("0..10"), "(0..10)");
    assert_eq!(expr("1..=5"), "(1..=5)");
    assert_eq!(expr("0..n + 1"), "(0..(n + 1))");
    assert_eq!(expr("a.."), "(a..)");
    assert_eq!(expr("..b"), "(..b)");
    assert_eq!(expr(".."), "(..)");
}

#[test]
fn paren_and_tuple() {
    assert_eq!(expr("()"), "()");
    assert_eq!(expr("(1)"), "(1)");
    assert_eq!(expr("(1,)"), "(1,)");
    assert_eq!(expr("(1, 2)"), "(1, 2)");
    assert_eq!(expr("(1 + 2) * 3"), "(((1 + 2)) * 3)");
}

#[test]
fn closures() {
    assert_eq!(expr("|x: u32| x * 2"), "(|x: u32| (x * 2))");
    assert_eq!(expr("|| 1"), "(|| 1)");
    assert_eq!(expr("|a, b| a + b"), "(|a, b| (a + b))");
    assert_eq!(
        expr("|x| { let y = double(x); y + offset }"),
        "(|x| { let y = double(x); (y + offset) })"
    );
    assert_eq!(expr("|x| -> u32 { x }"), "(|x| -> u32 { x })");
}

#[test]
fn closure_body_extends_right() {
    assert_eq!(expr("|x| x = 1"), "(|x| (x = 1))");
}

#[test]
fn if_is_an_expression() {
    assert_eq!(
        expr(r#"if i % 2 == 0 { "even" } else { "odd" }"#),
        r#"if ((i % 2) == 0) { "even" } else { "odd" }"#
    );
    assert_eq!(
        expr("if a { 1 } else if b { 2 } else { 3 }"),
        "if a { 1 } else if b { 2 } else { 3 }"
    );
    assert_eq!(
        expr("1 + if a { 2 } else { 3 } * 4"),
        "(1 + (if a { 2 } else { 3 } * 4))"
    );
}

#[test]
fn match_arms() {
    assert_eq!(
        expr("match average(10, 0) { Ok(avg) => avg, Err(_) => 0 }"),
        "match average(10, 0) { Ok(avg) => avg, Err(_) => 0 }"
    );
}

#[test]
fn if_let_desugars_to_match() {
    assert_eq!(
        expr("if let Some(x) = o { x } else { 0 }"),
        "match o { Some(x) => { x }, _ => { 0 } }"
    );
    assert_eq!(
        expr("if let Some(x) = o { x }"),
        "match o { Some(x) => { x }, _ => {} }"
    );
    // `else if let` chains desugar to a nested match in the `_` arm.
    assert_eq!(
        expr("if let Some(a) = x { a } else if let Some(b) = y { b } else { 0 }"),
        "match x { Some(a) => { a }, _ => match y { Some(b) => { b }, _ => { 0 } } }"
    );
}

#[test]
fn block_like_arms_need_no_comma() {
    assert_eq!(
        expr("match s { A => { 1 } B => if c { 2 } else { 3 } _ => 4 }"),
        "match s { A => { 1 }, B => if c { 2 } else { 3 }, _ => 4 }"
    );
}

#[test]
fn loops() {
    assert_eq!(
        expr("for i in 0..10 { f(i); }"),
        "for i in (0..10) { f(i); }"
    );
    assert_eq!(expr("for i in 0.. { }"), "for i in (0..) {}");
    assert_eq!(
        expr("while x < 3 { x = x + 1; }"),
        "while (x < 3) { (x = (x + 1)); }"
    );
    assert_eq!(expr("loop { break; }"), "loop { break; }");
}

#[test]
fn jumps() {
    assert_eq!(expr("return"), "return");
    assert_eq!(expr("return a + 1"), "(return (a + 1))");
    assert_eq!(expr("loop { break 1 }"), "loop { (break 1) }");
    assert_eq!(expr("loop { continue }"), "loop { continue }");
}

#[test]
fn spans_cover_whole_expressions() {
    let e = parse_ok("a + b * c", Parser::parse_expr);
    assert_eq!(e.span, Span::new(0, 9));
    let e = parse_ok("math.add(1, i)", Parser::parse_expr);
    assert_eq!(e.span, Span::new(0, 14));
}

#[test]
fn chained_comparisons_are_rejected() {
    assert_eq!(
        expr_errors("a < b < c"),
        ["comparison operators cannot be chained"]
    );
    assert_eq!(
        expr_errors("a..b..c"),
        ["range operators cannot be chained"]
    );
    assert_eq!(expr_errors("(a < b) < c"), Vec::<String>::new());
}

#[test]
fn inclusive_range_needs_an_end() {
    assert_eq!(expr_errors("a..="), ["inclusive range with no end"]);
}

#[test]
fn missing_condition() {
    assert_eq!(
        expr_errors("if { 1 }"),
        ["missing condition for `if` expression"]
    );
}

#[test]
fn missing_operand() {
    assert_eq!(expr_errors("1 + ;"), ["expected expression, found `;`"]);
}

#[test]
fn unclosed_call() {
    assert_eq!(
        expr_errors("f(1 2)"),
        ["expected one of `(`, `)`, `,`, `.`, `?`, `[`, `as`, `is`, or an operator, found `2`"]
    );
}

#[test]
fn match_arm_needs_comma() {
    assert_eq!(
        expr_errors("match x { A => 1 B => 2 }"),
        ["expected one of `(`, `,`, `.`, `?`, `[`, `as`, `is`, `}`, or an operator, found `B`"]
    );
}

#[test]
fn generic_args_on_field() {
    assert_eq!(
        expr_errors("a.b::<T>"),
        ["field expressions cannot have generic arguments"]
    );
}

#[test]
fn lists_and_indexing() {
    assert_eq!(expr("[]"), "[]");
    assert_eq!(expr("[1, 2 + 3,]"), "[1, (2 + 3)]");
    assert_eq!(expr("xs[0]"), "xs[0]");
    assert_eq!(expr("xs[i + 1].add(2)"), "xs[(i + 1)].add(2)");
    assert_eq!(expr("-xs[0]"), "(-xs[0])");
    assert_eq!(expr("f()[0][1]"), "f()[0][1]");
}

#[test]
fn struct_literals() {
    assert_eq!(expr("Point { x: 1, y }"), "Point { x: 1, y }");
    assert_eq!(
        expr("Event::Hit { damage: 2 + 3, }"),
        "Event::Hit { damage: (2 + 3) }"
    );
    assert_eq!(expr("Empty {}"), "Empty {  }");
    assert_eq!(expr("Point { x: 1 }.x"), "Point { x: 1 }.x");
}

#[test]
fn no_struct_literals_before_blocks() {
    // `x {` begins the block of the `if`, not a struct literal.
    assert_eq!(expr("if x { 1 } else { 2 }"), "if x { 1 } else { 2 }");
    assert_eq!(
        expr("match p { P { x, .. } => x }"),
        "match p { P { x, .. } => x }"
    );
    assert_eq!(
        expr("if (P { x: 1 }).x == 1 { 2 }"),
        "if ((P { x: 1 }).x == 1) { 2 }"
    );
}

#[test]
fn tuple_fields() {
    assert_eq!(expr("t.0"), "t.0");
    assert_eq!(expr("t.0.1"), "t.0.1");
    assert_eq!(expr("a.b.10.c"), "a.b.10.c");
    assert_eq!(expr("t.1.len()"), "t.1.len()");
    assert_eq!(expr_errors("t.01"), ["expected identifier, found `01`"]);
}

#[test]
fn is_pattern_in_a_condition_leaves_the_brace_to_the_body() {
    assert_eq!(expr("if x is Empty { a }"), "if (x is Empty) { a }");
    assert_eq!(
        expr("while s is Kind::Open { step() }"),
        "while (s is Kind::Open) { step() }"
    );
    // A struct pattern in a condition is parenthesised.
    assert_eq!(
        expr("if p is (Point { x, y }) { x }"),
        "if (p is (Point { x, y })) { x }"
    );
    // Delimiters lift the restriction again.
    assert_eq!(
        expr("if f(p is Point { x }) { a }"),
        "if f((p is Point { x })) { a }"
    );
    assert_eq!(
        expr("if p is Some(Point { x }) { a }"),
        "if (p is Some(Point { x })) { a }"
    );
    assert_eq!(
        expr("if match p { Point { x } => x } { a }"),
        "if match p { Point { x } => x } { a }"
    );
    // Outside a condition the brace still belongs to the pattern.
    assert_eq!(expr("p is Point { x }"), "(p is Point { x })");
}

#[test]
fn jumps_take_record_and_function_type_values() {
    assert_eq!(expr("return @{ a: 1 }"), "(return @{ a: 1 })");
    assert_eq!(expr("break @{ a }"), "(break @{ a })");
    assert_eq!(expr("return fn(u8) -> u8"), "(return fn(u8) -> u8)");
    assert_eq!(expr("0..@{ a: 1 }.a"), "(0..@{ a: 1 }.a)");
}

/// `open` repeated `depth` times, `inner`, then `close` as often.
fn nest(open: &str, inner: &str, close: &str, depth: usize) -> String {
    format!("{}{inner}{}", open.repeat(depth), close.repeat(depth))
}

/// Runs `test` on a thread with room for the deepest nesting the parser
/// accepts in an unoptimised build.
fn with_deep_stack(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(test)
        .expect("spawn")
        .join()
        .expect("test thread");
}

#[test]
fn deep_nesting_is_an_error_not_a_stack_overflow() {
    with_deep_stack(|| {
        let too_deep = ["this code is nested too deeply"];
        for src in [
            nest("(", "1", ")", 100_000),
            nest("[", "1", "]", 100_000),
            nest("{", "1", "}", 100_000),
            nest("-", "1", "", 100_000),
            nest("a = ", "1", "", 100_000),
            nest("|| ", "1", "", 100_000),
            format!("x is {}", nest("Some(", "y", ")", 100_000)),
            format!("x as {}", nest("[", "u8", "]", 100_000)),
            nest("if c { 1 } else ", "{ 2 }", "", 100_000),
            nest("1 + ", "1", "", 100_000),
            nest("x", "", ".f()", 100_000),
            nest("x", "", "?", 100_000),
        ] {
            let errors = expr_errors(&src);
            assert_eq!(errors, too_deep, "for {:.20}...", src);
        }
    });
}

#[test]
fn nesting_and_chains_below_the_limits_are_accepted() {
    with_deep_stack(|| {
        for src in [
            nest("(", "1", ")", 100),
            nest("-", "1", "", 100),
            nest("1 + ", "1", "", 1000),
            nest("x", "", ".f()", 1000),
            nest("if c { 1 } else ", "{ 2 }", "", 1000),
        ] {
            parse_ok(&src, Parser::parse_expr);
        }
    });
}

#[test]
fn else_if_chain_nests_to_the_right() {
    assert_eq!(
        expr("if a { 1 } else if b { 2 } else if let Some(x) = c { x } else { 4 }"),
        "if a { 1 } else if b { 2 } else match c { Some(x) => { x }, _ => { 4 } }"
    );
    let src = "if a { 1 } else if b { 2 } else { 3 }";
    let parsed = parse_ok(src, Parser::parse_expr);
    let xur_ast::ExprKind::If(_, _, Some(els)) = &parsed.kind else {
        panic!("expected an if with an else");
    };
    assert_eq!(els.span, Span::new(16, src.len()));
}

#[test]
fn compound_assignments() {
    assert_eq!(expr("a += 1"), "(a += 1)");
    assert_eq!(expr("a -= b * 2"), "(a -= (b * 2))");
    assert_eq!(expr("a *= 1"), "(a *= 1)");
    assert_eq!(expr("a /= 1"), "(a /= 1)");
    assert_eq!(expr("a %= 1"), "(a %= 1)");
    assert_eq!(expr("a <<= 1"), "(a <<= 1)");
    assert_eq!(expr("a >>= 1 + 2"), "(a >>= (1 + 2))");
    assert_eq!(expr("xs[f()].n += a = b"), "(xs[f()].n += (a = b))");
    // Spaced apart, `<` `<=` are two comparisons.
    assert_eq!(expr_errors("a < <= 1"), ["expected expression, found `<=`"]);
}

#[test]
fn compound_assignment_keeps_one_copy_of_the_place() {
    let parsed = parse_ok("xs[i] += 1", Parser::parse_expr);
    let xur_ast::ExprKind::AssignOp(op, place, _) = &parsed.kind else {
        panic!("expected a compound assignment, got {parsed:?}");
    };
    assert_eq!(op.kind, xur_ast::BinOpKind::Add);
    assert_eq!(op.span, Span::new(6, 8));
    assert_eq!(place.span, Span::new(0, 5));
}

#[test]
fn minus_before_an_integer_literal_is_part_of_the_literal() {
    let literal = |src: &str| match parse_ok(src, Parser::parse_expr).kind {
        xur_ast::ExprKind::Lit(lit) => Some(lit.kind),
        _ => None,
    };
    assert_eq!(literal("-5"), Some(xur_ast::LitKind::Int(-5)));
    assert_eq!(
        literal("-9223372036854775808"),
        Some(xur_ast::LitKind::Int(i128::from(i64::MIN)))
    );
    assert_eq!(
        literal("18446744073709551615"),
        Some(xur_ast::LitKind::Int(i128::from(u64::MAX)))
    );
    assert_eq!(parse_ok("-5", Parser::parse_expr).span, Span::new(0, 2));
    // The sign stays an operator where the literal is not its whole operand.
    assert_eq!(expr("-1.abs()"), "(-1.abs())");
    assert_eq!(expr("-(1)"), "(-(1))");
    assert_eq!(expr("--5"), "(--5)");
    assert_eq!(expr("a - 5"), "(a - 5)");
    assert_eq!(expr("-5 + 1"), "(-5 + 1)");
    assert_eq!(
        expr_errors("-9223372036854775809"),
        ["integer literal is too small"]
    );
}

#[test]
fn minus_between_two_operands_is_subtraction_however_it_is_spaced() {
    let subtraction = |src: &str| match parse_ok(src, Parser::parse_expr).kind {
        xur_ast::ExprKind::Binary(op, _, right) => {
            assert_eq!(op.kind, xur_ast::BinOpKind::Sub, "{src}");
            match right.kind {
                xur_ast::ExprKind::Lit(lit) => lit.kind,
                other => panic!("`{src}` subtracts {other:?}"),
            }
        }
        other => panic!("`{src}` is {other:?}"),
    };
    // The literal subtracted is positive: the `-` is the operator.
    for src in ["a - 1", "a -1", "a-1", "a\n    -1", "xs[2] -1", "f() -1"] {
        assert_eq!(subtraction(src), xur_ast::LitKind::Int(1), "{src}");
    }
    assert_eq!(subtraction("a-1.5"), xur_ast::LitKind::Float("1.5".into()));
    // A second `-` is the sign of the literal subtracted.
    for src in ["a - -1", "a--1", "a - - 1"] {
        assert_eq!(subtraction(src), xur_ast::LitKind::Int(-1), "{src}");
    }
    assert_eq!(expr("a - 1 - 2"), "((a - 1) - 2)");
    assert_eq!(expr("2 * -3"), "(2 * -3)");
}

#[test]
fn a_space_after_the_sign_does_not_change_a_negative_literal() {
    let literal = |src: &str| match parse_ok(src, Parser::parse_expr).kind {
        xur_ast::ExprKind::Lit(lit) => Some(lit.kind),
        _ => None,
    };
    assert_eq!(literal("- 1"), Some(xur_ast::LitKind::Int(-1)));
    assert_eq!(
        literal("- 9223372036854775808"),
        Some(xur_ast::LitKind::Int(i128::from(i64::MIN)))
    );
    // A float keeps its sign as an operator, spaced or not.
    assert_eq!(literal("-1.5"), None);
    assert_eq!(expr("-1.5"), expr("- 1.5"));
}

#[test]
fn a_method_call_binds_tighter_than_the_sign_before_it() {
    // The call is on the positive literal or the variable, and its result
    // is negated.
    for src in ["-1.abs()", "-1 .abs()", "-1.5.abs()", "-x.f()", "-x.field"] {
        let parsed = parse_ok(src, Parser::parse_expr);
        let xur_ast::ExprKind::Unary(xur_ast::UnOp::Neg, operand) = &parsed.kind else {
            panic!("`{src}` is {parsed:?}");
        };
        assert!(
            matches!(
                operand.kind,
                xur_ast::ExprKind::MethodCall(..) | xur_ast::ExprKind::Field(..)
            ),
            "`{src}` negates {operand:?}"
        );
    }
    assert_eq!(expr("(-1).abs()"), "(-1).abs()");
}

#[test]
fn prefix_operators_bind_tighter_than_as_and_is() {
    assert_eq!(expr("-x as u8"), "((-x) as u8)");
    assert_eq!(expr("-1 as u8"), "(-1 as u8)");
    assert_eq!(expr("(-1) as u8"), "((-1) as u8)");
    assert_eq!(expr("!x is Some(_)"), "((!x) is Some(_))");
    assert_eq!(expr("-1.5 is -1.5"), "((-1.5) is -1.5)");
    assert_eq!(expr("~x as u8 as i64"), "(((~x) as u8) as i64)");
    assert_eq!(expr("*p as u8"), "((*p) as u8)");
    assert_eq!(expr("- -x as u8"), "((-(-x)) as u8)");
    // The operand of a prefix operator still takes the other postfix
    // operators.
    assert_eq!(expr("-x.len()"), "(-x.len())");
    assert_eq!(expr("-x.len() as u8"), "((-x.len()) as u8)");
    // `as` and `is` bind tighter than every binary operator.
    assert_eq!(expr("a + b as u8 * c"), "(a + ((b as u8) * c))");
    assert_eq!(expr("a * -b as u8"), "(a * ((-b) as u8))");
    // What follows the type or pattern applies to the converted value.
    assert_eq!(expr("x as i64.abs()"), "(x as i64).abs()");
    assert_eq!(expr("-x as i64.abs()"), "((-x) as i64).abs()");
}
