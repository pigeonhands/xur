//! Lists carry their element type: written `[T]` checks it, `as [T]`
//! converts.

use super::run;

/// Runs `body` in `main` with `std::io` imported.
fn run_main(body: &str) -> Result<String, String> {
    run(&format!("use std::io;\nfn main() {{ {body} }}"))
}

/// The type of `expr`, as `type_name_val` gives it.
fn type_of(setup: &str, expr: &str) -> Result<String, String> {
    run_main(&format!(
        "{setup} io::println(\"{{}}\", std::any::type_name_val({expr}));"
    ))
    .map(|out| out.trim_end().to_owned())
}

#[test]
fn a_literal_takes_the_type_of_its_items() {
    assert_eq!(type_of("", "[1, 2]"), Ok("[i64]".into()));
    assert_eq!(type_of("", "[\"a\"]"), Ok("[str]".into()));
    assert_eq!(type_of("", "[[1], [2]]"), Ok("[[i64]]".into()));
    // Items of different types make an untyped list.
    assert_eq!(type_of("", "[1, \"a\"]"), Ok("[_]".into()));
    assert_eq!(type_of("", "[1, 2 as u8]"), Ok("[_]".into()));
}

#[test]
fn a_literal_where_a_type_is_written_is_built_as_that_type() {
    assert_eq!(type_of("let xs: [i32] = [1, 2];", "xs"), Ok("[i32]".into()));
    assert_eq!(type_of("let xs: [u8] = [];", "xs"), Ok("[u8]".into()));
    assert_eq!(
        type_of("let g: [[u8]] = [[1], []];", "g"),
        Ok("[[u8]]".into())
    );
    assert_eq!(
        run("fn f() -> [u16] { [1, 2] }
             fn main() { std::io::println(\"{}\", std::any::type_name_val(f())); }"),
        Ok("[u16]\n".into())
    );
    assert_eq!(
        run("fn len(xs: [u8]) -> i64 { xs.len() }
             fn main() { std::io::println(\"{}\", len([1, 2, 3])); }"),
        Ok("3\n".into())
    );
}

#[test]
fn a_literal_rejects_items_not_of_its_written_type() {
    assert_eq!(
        run_main("let xs: [i32] = [\"hello\"];"),
        Err("expected `i32`, found string".into())
    );
    assert_eq!(
        run_main("let xs: [u8] = [1, 300];"),
        Err("expected `u8`, found 300".into())
    );
}

#[test]
fn integer_literals_take_the_width_of_the_first_list_type_written() {
    assert_eq!(
        run("fn len(xs: [u8]) -> i64 { xs.len() }
             fn main() { let xs = [1, 2]; std::io::println(\"{} {}\", len(xs), std::any::type_name_val(xs)); }"),
        Ok("2 [u8]\n".into())
    );
    // Then it's that type.
    assert_eq!(
        run_main("let xs = [1, 2]; let a: [u8] = xs; let b: [i64] = xs;"),
        Err("expected `[i64]`, found `[u8]`".into())
    );
    // Integers that don't fit leave it an `[i64]`.
    assert_eq!(
        run_main("let xs = [1, 300]; let a: [u8] = xs;"),
        Err("expected `[u8]`, found `[i64]`".into())
    );
    // An item added first makes it an `[i64]`.
    assert_eq!(
        run_main("let xs = [1, 2]; xs.push(3); let a: [u8] = xs;"),
        Err("expected `[u8]`, found `[i64]`".into())
    );
    assert_eq!(type_of("", "[1, -2]"), Ok("[i64]".into()));
}

#[test]
fn a_written_list_type_checks_the_element_type() {
    assert_eq!(
        run_main("let xs: [i64] = [1, 2]; let ys: [u8] = xs;"),
        Err("expected `[u8]`, found `[i64]`".into())
    );
    assert_eq!(
        run("fn f(xs: [str]) {} fn main() { let xs = [1]; f(xs); }"),
        Err("expected `[str]`, found `[i64]`".into())
    );
    // `[_]` takes any list.
    assert_eq!(
        run_main("let xs = [1, \"a\"]; let ys: [_] = xs;"),
        Ok("".into())
    );
}

#[test]
fn an_untyped_list_is_rejected_where_a_list_type_is_written() {
    assert_eq!(
        run_main("let xs = [1, \"a\"]; let ys: [i64] = xs;"),
        Err(
            "expected `[i64]`, found an untyped list (its items differ); \
             convert it with `as [i64]`"
                .into()
        )
    );
}

/// As parsed JSON gives: the error says how to convert it, and that works.
#[test]
fn a_list_of_records_converts_to_structs_only_with_as() {
    let program = |hosts: &str| {
        run(&format!(
            "struct Host {{ name: str }}
             fn main() {{
                 let records = std::json::parse(\"[{{\\\"name\\\":\\\"a\\\"}}]\").unwrap();
                 let hosts: [Host] = {hosts};
                 std::io::println(\"{{}}\", hosts[0].name);
             }}"
        ))
    };
    assert_eq!(
        program("records"),
        Err("expected `[Host]`, found `[record]`; convert it with `as [Host]`".into())
    );
    assert_eq!(program("records as [Host]"), Ok("a\n".into()));
}

#[test]
fn an_empty_list_takes_the_first_type_written_for_it() {
    assert_eq!(
        run("fn names() -> [str] { let out = []; out }
             fn main() { std::io::println(\"{}\", std::any::type_name_val(names())); }"),
        Ok("[str]\n".into())
    );
    // Once typed, it stays so.
    assert_eq!(
        run_main("let out = []; let a: [str] = out; let b: [i64] = out;"),
        Err("expected `[i64]`, found `[str]`".into())
    );
}

#[test]
fn as_converts_a_list() {
    assert_eq!(
        type_of("let xs = [1, 300] as [u16];", "xs"),
        Ok("[u16]".into())
    );
    assert_eq!(type_of("let xs = [1, 2] as [u8];", "xs"), Ok("[u8]".into()));
    // An untyped list converts if every item does.
    assert_eq!(
        type_of("let xs = [1, 2 as u8] as [i64];", "xs"),
        Ok("[i64]".into())
    );
    assert_eq!(
        run_main("let xs = [1, 300] as [u8];"),
        Err("expected `u8`, found 300".into())
    );
    assert_eq!(
        run_main("let xs = [1, \"a\"] as [i64];"),
        Err("expected `i64`, found string".into())
    );
    // A copy: the original keeps its type.
    assert_eq!(
        type_of("let xs: [i64] = [1]; let ys = xs as [u8];", "xs"),
        Ok("[i64]".into())
    );
}

#[test]
fn a_native_list_is_typed_from_its_items() {
    assert_eq!(
        run_main("let parts: [str] = \"a,b\".split(\",\"); io::println(\"{}\", parts.len());"),
        Ok("2\n".into())
    );
}

#[cfg(feature = "jit")]
#[test]
fn compiled_code_checks_heap_types() {
    // A compiled function checks its heap parameters as the VM would.
    let src = "
        #[jit(always)]
        fn count(xs: [u8]) -> i64 { xs.len() }
        #[jit(always)]
        fn one(s: str) -> i64 { 1 }
        fn main() {
            std::io::println(\"{} {}\", count([1, 2]), one(\"a\"));
            let xs: [i64] = [1, 2];
            count(xs);
        }";
    assert_eq!(run(src), Err("expected `[u8]`, found `[i64]`".into()));
    let src = "
        #[jit(always)]
        fn one(s: str) -> i64 { 1 }
        fn main() { one([1]); }";
    assert_eq!(run(src), Err("expected `str`, found `[i64]`".into()));
    // And an index assignment checks the item.
    let src = "
        #[jit(always)]
        fn set(xs: [i64], v: str) { xs[0] = v; }
        fn main() { set([1], \"a\"); }";
    assert_eq!(run(src), Err("can't add string to a `[i64]`".into()));
}

#[test]
fn a_typed_list_rejects_items_of_another_type() {
    assert_eq!(
        run_main("let xs = [1]; xs.push(\"a\");"),
        Err("can't add string to a `[i64]`".into())
    );
    assert_eq!(
        run_main("let xs = [1]; xs.insert(0, \"a\");"),
        Err("can't add string to a `[i64]`".into())
    );
    assert_eq!(
        run_main("let xs = [1]; xs.extend([2, \"a\"]);"),
        Err("can't add string to a `[i64]`".into())
    );
    assert_eq!(
        run_main("let xs = [1]; xs[0] = \"a\";"),
        Err("can't add string to a `[i64]`".into())
    );
    assert_eq!(
        run_main("let xs: [u8] = [1]; xs.push(300);"),
        Err("can't add 300 to a `[u8]`".into())
    );
}

#[test]
fn a_typed_list_converts_integers_that_fit() {
    assert_eq!(
        // Both items are `u8`s only if the pushed and stored ints became so.
        type_of(
            "let xs: [u8] = []; xs.push(1); xs.push(1); xs[0] = 2;",
            "[xs[0], xs[1], 3 as u8]"
        ),
        Ok("[u8]".into())
    );
}

#[test]
fn an_empty_list_takes_the_type_of_its_first_item() {
    assert_eq!(
        type_of("let xs = []; xs.push(\"a\");", "xs"),
        Ok("[str]".into())
    );
    assert_eq!(
        run_main("let xs = []; xs.push(\"a\"); xs.push(1);"),
        Err("can't add 1 to a `[str]`".into())
    );
}

#[test]
fn an_untyped_list_takes_anything() {
    assert_eq!(
        run_main("let xs = [1, \"a\"]; xs.push(true); xs[0] = 2.5; io::println(\"{}\", xs);"),
        Ok("[2.5, \"a\", true]\n".into())
    );
}

#[test]
fn a_part_of_a_list_has_its_type() {
    for part in [
        "xs.filter(|x| x > 5)",
        "xs.slice(0, 0)",
        "xs.sort()",
        "xs.dedup()",
    ] {
        assert_eq!(
            run_main(&format!(
                "let xs: [i64] = [1, 2]; let part: [str] = {part};"
            )),
            Err("expected `[str]`, found `[i64]`".into()),
            "{part}"
        );
    }
}

#[test]
fn a_number_stored_in_a_typed_list_takes_its_type() {
    let body = |list: &str, store: &str| {
        run_main(&format!(
            "let xs: {list} = [1, 2]; {store} \
             io::println(\"{{}} {{}}\", xs, std::any::type_of(xs[0]));"
        ))
    };
    for store in ["xs[0] = 7;", "let n: LIST = [7]; xs[0] = n[0];"] {
        for ty in ["i64", "u8"] {
            let list = format!("[{ty}]");
            assert_eq!(
                body(&list, &store.replace("LIST", &list)),
                Ok(format!("[7, 2] {ty}\n")),
                "{store} in {list}"
            );
        }
    }
    assert_eq!(
        body("[u8]", "xs[0] = 256;"),
        Err("can't add 256 to a `[u8]`".into())
    );
    // The value is checked before the index, and the index still is.
    assert_eq!(
        body("[i64]", "xs[9] = \"a\";"),
        Err("can't add string to a `[i64]`".into())
    );
    assert!(body("[i64]", "xs[9] = 7;").is_err());
}

/// `250 as u8 + item` for the `item` of `list` that `setup` makes: 4 while the
/// item is a literal with no type of its own, and 260 once it is an `i64`.
fn added_to_a_u8(setup: &str, item: &str) -> Result<String, String> {
    run_main(&format!(
        "{setup} let byte: u8 = 250; io::println(\"{{}}\", byte + {item});"
    ))
    .map(|out| out.trim_end().to_owned())
}

#[test]
fn integer_literals_in_a_list_are_of_the_type_it_is_given() {
    let i64_item = Ok("260".to_owned());
    // Nothing has decided this one yet.
    assert_eq!(added_to_a_u8("let xs = [1, 10];", "xs[1]"), Ok("4".into()));
    // An item added or stored decides it, for the items it already has too.
    assert_eq!(
        added_to_a_u8("let xs = [1, 10]; xs.push(3);", "xs[1]"),
        i64_item
    );
    assert_eq!(
        added_to_a_u8("let xs = [1, 10]; xs[0] = 3;", "xs[1]"),
        i64_item
    );
    assert_eq!(
        added_to_a_u8("let xs = [1, 10]; xs.extend([3, 4]);", "xs[1]"),
        i64_item
    );
    // The first item of an empty list, and those beside a typed one.
    assert_eq!(
        added_to_a_u8("let xs = []; xs.push(10);", "xs[0]"),
        i64_item
    );
    assert_eq!(
        added_to_a_u8("let n: i64 = 3; let xs = [n, 10];", "xs[1]"),
        i64_item
    );
    // Lists in a list are typed with it.
    assert_eq!(added_to_a_u8("let xs = [[10], [2]];", "xs[0][0]"), i64_item);
    // An untyped list holds what it is given.
    assert_eq!(
        added_to_a_u8("let xs = [10, \"a\"];", "xs[0]"),
        Ok("4".into())
    );
}

#[test]
fn every_item_of_a_list_is_of_one_type() {
    assert_eq!(
        run("fn add(n: _) { let byte: u8 = 250; byte + n }
             fn main() {
                 let xs = [10, 10];
                 xs.push(10);
                 let sum = 0;
                 for x in xs { sum = add(x); }
                 std::io::println(\"{}\", sum);
             }"),
        Ok("260\n".into())
    );
}
