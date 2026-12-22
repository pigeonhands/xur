//! Compiled code: casts, fields, indexing, collections, closures and loops.

use super::*;

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_int_casts() {
    // An `as` between integer widths compiles to a checked native conversion:
    // narrowing (`i64 as i32`), a narrow→widen round trip (`(n as u8) as i64`),
    // and casts inside a loop. In-range values round-trip exactly.
    let src = "
        #[jit(always)]
        fn narrow(n: i64) -> i32 { n as i32 }
        #[jit(always)]
        fn roundtrip(n: i64) -> i64 { (n as u8) as i64 }
        #[jit(always)]
        fn sum_bytes(n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n {
                total = total + ((i % 256) as u8) as i64;
                i = i + 1;
            }
            total
        }
        fn main() {
            std::io::println(\"{} {} {}\", narrow(300), roundtrip(70), sum_bytes(10));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("300 70 45\n".into())); // sum 0..9 = 45
    assert!(
        any_compiled(&vm),
        "the cast functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_cast_out_of_range_matches_interpreter() {
    // An out-of-range `as` raises the interpreter's exact error from native
    // code — including the distinct `isize`/`usize` type names.
    let cast = |decorate: &str, val: &str, ty: &str| {
        format!(
            "{decorate} fn f() -> {ty} {{ let n: i64 = {val}; n as {ty} }}
             fn main() {{ std::io::println(\"{{}}\", f()); }}"
        )
    };
    for (val, ty) in [
        ("300", "u8"),
        ("256", "u8"),
        ("0 - 1", "u64"),
        ("0 - 1", "usize"),
        ("0 - 200", "i8"),
    ] {
        let jit = run(&cast("#[jit(always)]", val, ty));
        assert!(jit.is_err(), "{val} as {ty} should raise");
        assert_eq!(jit, run(&cast("", val, ty)), "{val} as {ty}");
    }

    // A `u64` source larger than `i64::MAX` (built by arithmetic, since the
    // literal wouldn't fit): the i128 range check is what catches it — a 64-bit
    // check would wrap it to a negative and wrongly accept the cast.
    let huge = |decorate: &str, ty: &str| {
        format!(
            "{decorate} fn f() -> {ty} {{
                 let big: u64 = 9223372036854775807 as u64; let n: u64 = big + big; n as {ty}
             }}
             fn main() {{ std::io::println(\"{{}}\", f()); }}"
        )
    };
    for ty in ["i64", "u8"] {
        let jit = run(&huge("#[jit(always)]", ty));
        assert!(jit.is_err(), "huge u64 as {ty} should raise");
        assert_eq!(jit, run(&huge("", ty)), "huge u64 as {ty}");
    }
}

#[cfg(feature = "jit")]
#[test]
fn jit_int_to_float_cast_falls_back() {
    // `n as f64` is not a converter in xur — it raises. The JIT must bail on it
    // (not compile a bogus conversion) and let the interpreter produce the error.
    let jit = "#[jit(always)] fn f(n: i64) -> f64 { n as f64 }
        fn main() { std::io::println(\"{}\", f(5)); }";
    let interp = "fn f(n: i64) -> f64 { n as f64 }
        fn main() { std::io::println(\"{}\", f(5)); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_heap_operators() {
    // Binary operators on heap operands dispatch to the VM: string `+`
    // (an owned heap result), a chain through a method, and comparisons
    // (a native bool result).
    let src = "
        #[jit(always)]
        fn cat(a: str, b: str) -> str { a + b }
        #[jit(always)]
        fn cat_len(a: str, b: str) -> i64 { (a + b).len() }
        #[jit(always)]
        fn less(a: str, b: str) -> bool { a < b }
        fn main() {
            std::io::println(\"{} {} {}\", cat(\"foo\", \"bar\"), cat_len(\"foo\", \"bar\"), less(\"apple\", \"banana\"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("foobar 6 true\n".into()));
    assert!(
        any_compiled(&vm),
        "the heap-operator functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_comparison_compares_contents_not_pointers() {
    // Regression: a heap `==`/`<` in a branch condition (`if a == b`) must
    // compare the string *contents*, not the operand register pointers. The two
    // arguments here are distinct heap objects with equal content, so a pointer
    // comparison would wrongly return false.
    let src = "#[jit(always)]
        fn eq(a: str, b: str) -> bool { if a == b { true } else { false } }
        fn main() {
            let built = \"a\".to_upper().to_lower() + \"b\"; // a distinct \"ab\"
            std::io::println(\"{} {}\", eq(\"ab\", built), eq(\"hi\", \"bye\"));
        }";
    assert_eq!(run(src), Ok("true false\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_binary_raise_matches_interpreter() {
    // An unsupported heap operator (`str - str`) dispatches to the VM, which
    // raises its exact error; the JIT must surface it identically.
    let jit = "#[jit(always)] fn f(a: str, b: str) -> str { a - b }
        fn main() { std::io::println(\"{}\", f(\"x\", \"y\")); }";
    let interp = "fn f(a: str, b: str) -> str { a - b }
        fn main() { std::io::println(\"{}\", f(\"x\", \"y\")); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_field_reads() {
    // A field read dispatches to `Interp::field`: a numeric field is a native
    // result, a string field an owned heap result (and can chain into a method).
    let src = "
        struct Point { x: i64 y: i64 }
        struct Named { label: str n: i64 }
        #[jit(always)]
        fn sum(p: Point) -> i64 { p.x + p.y }
        #[jit(always)]
        fn label(nm: Named) -> str { nm.label }
        #[jit(always)]
        fn label_len(nm: Named) -> i64 { nm.label.len() }
        fn main() {
            let p = Point { x: 10, y: 32 };
            let nm = Named { label: \"hello\", n: 7 };
            std::io::println(\"{} {} {}\", sum(p), label(nm), label_len(nm));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("42 hello 5\n".into()));
    assert!(
        any_compiled(&vm),
        "the field-reading functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_field_read_in_a_loop() {
    // A heap field read every iteration reuses one spill slot (the owned clone's
    // store drops the previous value); the final live value drops on return.
    let src = "
        struct Named { label: str n: i64 }
        #[jit(always)]
        fn total(nm: Named, k: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < k {
                let s = nm.label;
                total = total + s.len();
                i = i + 1;
            }
            total
        }
        fn main() {
            let nm = Named { label: \"abcd\", n: 0 };
            std::io::println(\"{}\", total(nm, 1000));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("4000\n".into())); // 1000 * len("abcd")
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_index_reads() {
    // An index read (by a native integer) dispatches to the VM's `index`: a
    // `[i64]` element is a native result, a `[str]` element an owned heap
    // result. (A range-slice index drags in an unsupported `Range` construction,
    // so those functions still fall back — not exercised here.)
    let src = "
        #[jit(always)]
        fn nth(xs: [i64], i: i64) -> i64 { xs[i] }
        #[jit(always)]
        fn word(xs: [str], i: i64) -> str { xs[i] }
        fn main() {
            let xs = [10, 20, 30];
            let ws = [\"a\", \"bb\", \"ccc\"];
            std::io::println(\"{} {} {}\", nth(xs, 0), nth(xs, 2), word(ws, 1));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("10 30 bb\n".into()));
    assert!(
        any_compiled(&vm),
        "the index-reading functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_index_out_of_range_matches_interpreter() {
    // An out-of-range index dispatches to the VM, which raises its exact error.
    let jit = "#[jit(always)] fn nth(xs: [i64], i: i64) -> i64 { xs[i] }
        fn main() { let xs = [1, 2]; std::io::println(\"{}\", nth(xs, 9)); }";
    let interp = "fn nth(xs: [i64], i: i64) -> i64 { xs[i] }
        fn main() { let xs = [1, 2]; std::io::println(\"{}\", nth(xs, 9)); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_index_heap_element_in_a_loop() {
    // A heap element (a `[str]` element) read every iteration reuses one spill
    // slot; the store drops the previous value and the final one drops on
    // return.
    let src = "#[jit(always)]
        fn count(xs: [str], k: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < k {
                let piece = xs[0];
                total = total + piece.len();
                i = i + 1;
            }
            total
        }
        fn main() { let xs = [\"abcd\", \"e\"]; std::io::println(\"{}\", count(xs, 1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("4000\n".into())); // 1000 * len("abcd")
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_index_assignment() {
    // `xs[i] = v` dispatches to the VM's `set_index`; the list mutates through
    // its shared `Arc`, so the change is visible to the caller afterwards.
    let src = "
        #[jit(always)]
        fn setit(xs: [i64], i: i64, v: i64) { xs[i] = v }
        fn main() {
            let xs = [1, 2, 3];
            setit(xs, 1, 99);
            std::io::println(\"{} {} {}\", xs[0], xs[1], xs[2]);
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("1 99 3\n".into()));
    assert!(
        any_compiled(&vm),
        "the index-assigning function should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_index_assignment_out_of_range_matches_interpreter() {
    // An out-of-range assignment dispatches to the VM, which raises its error.
    let jit = "#[jit(always)] fn setit(xs: [i64], i: i64, v: i64) { xs[i] = v }
        fn main() { let xs = [1, 2]; setit(xs, 9, 0); }";
    let interp = "fn setit(xs: [i64], i: i64, v: i64) { xs[i] = v }
        fn main() { let xs = [1, 2]; setit(xs, 9, 0); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_collection_literals() {
    // List/tuple/map literals build an owned heap value from marshalled item
    // cells (a nested heap element — a `[str]` — included), dispatched to the
    // VM's constructors.
    let src = "
        #[jit(always)]
        fn mklist(a: i64, b: i64) -> [i64] { [a, b, a + b] }
        #[jit(always)]
        fn mkwords() -> [str] { [\"x\", \"y\"] }
        #[jit(always)]
        fn mkmap(v: i64) -> map { let m = #{ \"a\": v }; m } // single entry: stable display
        #[jit(always)]
        fn mkempty() -> [i64] { [] }
        fn main() {
            std::io::println(\"{} {} {} {}\", mklist(3, 4), mkwords(), mkmap(1), mkempty());
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("[3, 4, 7] [\"x\", \"y\"] #{\"a\": 1} []\n".into()));
    assert!(
        any_compiled(&vm),
        "the literal-building functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_map_literal_bad_key_matches_interpreter() {
    // A map literal with an unhashable (float) key raises; the VM builds it, so
    // the JIT must surface the exact same error.
    let jit = "#[jit(always)] fn f() -> map { let m = #{ 1.5: 1 }; m }
        fn main() { std::io::println(\"{}\", f()); }";
    let interp = "fn f() -> map { let m = #{ 1.5: 1 }; m }
        fn main() { std::io::println(\"{}\", f()); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_list_literal_in_a_loop() {
    // A list literal built every iteration reuses one spill slot; the store
    // drops the previous list and the final one drops on return.
    let src = "#[jit(always)]
        fn total(k: i64) -> i64 {
            let sum = 0;
            let i = 0;
            while i < k {
                let xs = [i, i + 1, i + 2];
                sum = sum + xs.len();
                i = i + 1;
            }
            sum
        }
        fn main() { std::io::println(\"{}\", total(1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("3000\n".into())); // 1000 * len == 3
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_field_assignment() {
    // `base.field = value` dispatches to `set_field` and stores the updated
    // struct into the dst's slot. For an in-place mutation of a struct *param*
    // (dst == base), the param is promoted to a slot clone-initialised at entry
    // — so the function mutates its own by-value copy and the caller's struct is
    // unchanged, exactly as in the interpreter. A string field value is a heap
    // value marshalled across.
    let src = "
        struct Point { x: i64 y: i64 }
        struct Named { label: str n: i64 }
        #[jit(always)]
        fn bump(p: Point) -> i64 { p.x = p.x + 100; p.x + p.y }
        #[jit(always)]
        fn relabel(nm: Named) -> str { nm.label = \"new\"; nm.label }
        fn main() {
            let p = Point { x: 1, y: 2 };
            let r = bump(p);
            let nm = Named { label: \"old\", n: 5 };
            // `p.x` is still 1: `bump` mutated its own copy (structs are by-value).
            std::io::println(\"{} {} {}\", r, p.x, relabel(nm));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("103 1 new\n".into()));
    assert!(
        any_compiled(&vm),
        "the field-assigning functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_field_assignment_in_a_loop() {
    // Repeatedly reassigning a struct field reuses the promoted param's one
    // slot: each `set_field` store drops the previous struct, the final one
    // drops on return.
    let src = "
        struct Acc { total: i64 }
        #[jit(always)]
        fn run(a: Acc, k: i64) -> i64 {
            let i = 0;
            while i < k {
                a.total = a.total + i;
                i = i + 1;
            }
            a.total
        }
        fn main() { let a = Acc { total: 0 }; std::io::println(\"{}\", run(a, 1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("499500\n".into())); // sum 0..1000
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_bytes_literals() {
    // A bytes literal is an owned heap value built by emitting its bytes as
    // immediate stores into a stack buffer the VM copies out (including
    // non-printable bytes and the empty literal).
    let src = "
        #[jit(always)]
        fn lit() -> bytes { b\"hi\" }
        #[jit(always)]
        fn blen() -> i64 { b\"abc\\x00\\xff\".len() }
        #[jit(always)]
        fn empty() -> bytes { b\"\" }
        fn main() {
            std::io::println(\"{} {} {}\", lit(), blen(), empty());
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("b\"hi\" 5 b\"\"\n".into()));
    assert!(
        any_compiled(&vm),
        "the bytes-literal functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_collection_loops() {
    // A `for x in <collection>` (not an integer range) builds a heap iterator
    // into an owned slot; each `Next` advances it, binding the item (native or
    // heap). Covers a native item (sum of ints), a heap item (string concat),
    // an unused heap item (char count), and a native item from bytes.
    let src = "
        #[jit(always)]
        fn sum(xs: [i64]) -> i64 { let t = 0; for x in xs { t = t + x; } t }
        #[jit(always)]
        fn joined(xs: [str]) -> str { let o = \"\"; for s in xs { o = o + s; } o }
        #[jit(always)]
        fn nchars(s: str) -> i64 { let n = 0; for _c in s { n = n + 1; } n }
        #[jit(always)]
        fn sumb(b: bytes) -> i64 { let t = 0; for x in b { t = t + x; } t }
        fn main() {
            std::io::println(\"{} {} {} {}\",
                sum([1, 2, 3, 4, 5]), joined([\"a\", \"b\", \"c\"]),
                nchars(\"hello\"), sumb(b\"\\x01\\x02\\x03\"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("15 abc 5 6\n".into()));
    assert!(
        any_compiled(&vm),
        "the collection-loop functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_nested_collection_loops() {
    // Two iterators live at once (an outer and an inner), each in its own slot.
    let src = "#[jit(always)]
        fn pairs(xs: [i64], ys: [i64]) -> i64 {
            let total = 0;
            for x in xs {
                for y in ys {
                    total = total + x * y;
                }
            }
            total
        }
        fn main() { std::io::println(\"{}\", pairs([1, 2, 3], [10, 20])); }";
    // (1+2+3) * (10+20) = 6 * 30 = 180.
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("180\n".into()));
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_collection_loop_non_iterable_matches_interpreter() {
    // Iterating a non-iterable raises the same error as the interpreter. The
    // attribute stays on the first line so the sources share line numbers.
    let jit = "#[jit(always)] fn f(n: i64) -> i64 { let t = 0; for x in n { t = t + x; } t }
        fn main() { std::io::println(\"{}\", f(5)); }";
    let interp = "fn f(n: i64) -> i64 { let t = 0; for x in n { t = t + x; } t }
        fn main() { std::io::println(\"{}\", f(5)); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_dynamic_calls() {
    // A dynamic call `callee(args)` — the callee is a fn value (a parameter) or
    // a local closure. The caller stays JIT'd; the callee runs via the VM's
    // `call_value`. Covers a native result, a nested call, a local closure, and
    // a heap result.
    let src = "
        #[jit(always)]
        fn apply(f: fn(i64) -> i64, x: i64) -> i64 { f(x) }
        #[jit(always)]
        fn twice(f: fn(i64) -> i64, x: i64) -> i64 { f(f(x)) }
        #[jit(always)]
        fn local() -> i64 { let g = |x| x + 10; g(5) }
        #[jit(always)]
        fn tag(f: fn(str) -> str, s: str) -> str { f(s) }
        fn inc(n: i64) -> i64 { n + 1 }
        fn shout(s: str) -> str { s + \"!\" }
        fn main() {
            std::io::println(\"{} {} {} {}\",
                apply(inc, 41), twice(inc, 10), local(), tag(shout, \"hi\"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("42 12 15 hi!\n".into()));
    assert!(
        any_compiled(&vm),
        "the dynamic-call functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_dynamic_call_raise_matches_interpreter() {
    // When the callee raises (here a runtime divide-by-zero), the dynamic-call
    // trampoline propagates the error exactly as the interpreter does. The
    // attribute stays on the first line so the two sources share line numbers.
    let jit = "#[jit(always)] fn apply(f: fn(i64) -> i64, x: i64) -> i64 { f(x) }
        fn boom(n: i64) -> i64 { n / (n - n) }
        fn main() { std::io::println(\"{}\", apply(boom, 1)); }";
    let interp = "fn apply(f: fn(i64) -> i64, x: i64) -> i64 { f(x) }
        fn boom(n: i64) -> i64 { n / (n - n) }
        fn main() { std::io::println(\"{}\", apply(boom, 1)); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_dynamic_call_in_a_loop() {
    // A fn value called every iteration; the native i64 result accumulates.
    let src = "#[jit(always)]
        fn sum_apply(f: fn(i64) -> i64, n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n {
                total = total + f(i);
                i = i + 1;
            }
            total
        }
        fn dbl(n: i64) -> i64 { n * 2 }
        fn main() { std::io::println(\"{}\", sum_apply(dbl, 1000)); }";
    // sum of 2*i for i in 0..1000 = 2 * (999*1000/2) = 999000.
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("999000\n".into()));
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_range_slices() {
    // A range used as a slice bound (`s[a..b]`) builds a `Value::range` into an
    // owned slot; the existing `Index` helper slices. Covers a string, a list,
    // open-ended and inclusive bounds, and dynamic (register) bounds.
    let src = "
        #[jit(always)]
        fn s_mid(s: str) -> str { s[1..3] }
        #[jit(always)]
        fn l_from(xs: [i64]) -> [i64] { xs[2..] }
        #[jit(always)]
        fn l_incl(xs: [i64]) -> [i64] { xs[1..=3] }
        #[jit(always)]
        fn l_dyn(xs: [i64], a: i64, b: i64) -> [i64] { xs[a..b] }
        fn main() {
            std::io::println(\"{} {} {} {}\",
                s_mid(\"hello\"),
                l_from([10, 20, 30, 40, 50]),
                l_incl([10, 20, 30, 40, 50]),
                l_dyn([10, 20, 30, 40, 50], 1, 4));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(
        out,
        Ok("el [30, 40, 50] [20, 30, 40] [20, 30, 40]\n".into())
    );
    assert!(
        any_compiled(&vm),
        "the range-slice functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_range_slice_out_of_range_matches_interpreter() {
    // An out-of-range slice raises the same error as the interpreter (the bound
    // check lives in `ops::index`/`slice`, which both paths call).
    let jit = "#[jit(always)]
        fn f(xs: [i64]) -> [i64] { xs[1..9] }
        fn main() { std::io::println(\"{}\", f([1, 2, 3])); }";
    let interp = "fn f(xs: [i64]) -> [i64] { xs[1..9] }
        fn main() { std::io::println(\"{}\", f([1, 2, 3])); }";
    assert_eq!(run(jit), run(interp));
    assert!(run(jit).is_err());
}

#[cfg(feature = "jit")]
#[test]
fn jit_range_slice_in_a_loop() {
    // A slice built every iteration reuses one range slot and one list slot;
    // each store drops the previous value and the last drops on return.
    let src = "#[jit(always)]
        fn sum_tails(xs: [i64], n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n {
                total = total + xs[1..3].len();
                i = i + 1;
            }
            total
        }
        fn main() { std::io::println(\"{}\", sum_tails([10, 20, 30, 40], 1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("2000\n".into())); // 1000 * 2
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_closures() {
    // A closure is an owned heap value: its captures are marshalled as
    // trampoline cells and the VM builds a `Value::closure` from the current
    // function's `closures[idx]`. Passed to a method (here `filter`), the body
    // runs interpreted — but building the closure stays native.
    let src = "
        #[jit(always)]
        fn evens(xs: [i64]) -> [i64] { xs.filter(|x| x % 2 == 0) }
        #[jit(always)]
        fn above(xs: [i64], t: i64) -> [i64] { xs.filter(|x| x > t) }
        fn main() {
            std::io::println(\"{}\", evens([1, 2, 3, 4, 5, 6]));
            std::io::println(\"{}\", above([1, 5, 2, 9, 3], 3));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("[2, 4, 6]\n[5, 9]\n".into()));
    assert!(
        any_compiled(&vm),
        "the closure-building functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_closure_built_in_a_loop() {
    // A closure built every iteration reuses one spill slot; the store drops the
    // previous value and the final one drops on return. The capture (`hi`)
    // changes each iteration, so each closure sees its own captured value.
    let src = "#[jit(always)]
        fn count_below(xs: [i64], k: i64) -> i64 {
            let total = 0;
            let hi = 0;
            while hi < k {
                total = total + xs.filter(|x| x < hi).len();
                hi = hi + 1;
            }
            total
        }
        fn main() { std::io::println(\"{}\", count_below([0, 1, 2], 3)); }";
    // hi=0 → 0 below; hi=1 → {0}=1; hi=2 → {0,1}=2. Total 3.
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("3\n".into()));
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_bytes_literal_in_a_loop() {
    // A bytes literal built every iteration reuses one spill slot; the store
    // drops the previous value and the final one drops on return.
    let src = "#[jit(always)]
        fn total(k: i64) -> i64 {
            let sum = 0;
            let i = 0;
            while i < k {
                let b = b\"abcd\";
                sum = sum + b.len();
                i = i + 1;
            }
            sum
        }
        fn main() { std::io::println(\"{}\", total(1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("4000\n".into())); // 1000 * 4
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_concat_in_a_loop() {
    // An owned heap value produced by `+` every iteration reuses one spill slot,
    // so the store must drop the previous value (no leak / double free), and the
    // final live value is dropped on return.
    let src = "#[jit(always)]
        fn repeat_len(s: str, n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n {
                let joined = s + \"!\";
                total = total + joined.len();
                i = i + 1;
            }
            total
        }
        fn main() { std::io::println(\"{}\", repeat_len(\"hi\", 1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("3000\n".into())); // 1000 * len("hi!")
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_method_raise_matches_interpreter() {
    // `Int::abs` dispatches through the method trampoline (it isn't an inline
    // intrinsic because it raises on `i64::MIN`). A normal value computes
    // natively; `i64::MIN` must raise with the interpreter's exact error.
    let ok = "#[jit(always)] fn f(n: i64) -> i64 { n.abs() } fn main() { std::io::println(\"{}\", f(0 - 5)); }";
    assert_eq!(run(ok), Ok("5\n".into()));

    let min = "#[jit(always)]
        fn f(n: i64) -> i64 { n.abs() }
        fn main() { std::io::println(\"{}\", f(-9223372036854775807 - 1)); }";
    let jit_err = run(min).unwrap_err();
    // The same source, interpreted, must raise the identical message.
    let interp = "fn f(n: i64) -> i64 { n.abs() }
        fn main() { std::io::println(\"{}\", f(-9223372036854775807 - 1)); }";
    assert_eq!(Err(jit_err), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_float_to_int_matches_rust_as() {
    // `to_int` is Rust `x as i64`: truncate toward zero, saturate out of range,
    // NaN -> 0 (Cranelift `fcvt_to_sint_sat`).
    let prog = |v: &str| {
        format!(
            "#[jit(always)] fn f(x: f64) -> i64 {{ x.to_int() }} \
             fn main() {{ std::io::println(\"{{}}\", f({v})); }}"
        )
    };
    assert_eq!(run(&prog("3.9")), Ok("3\n".into()));
    assert_eq!(run(&prog("-3.9")), Ok("-3\n".into()));
    // 1e20 > i64::MAX, so `to_int` saturates (xur has no exponent literals).
    assert_eq!(
        run(&prog("100000000000000000000.0")),
        Ok(format!("{}\n", i64::MAX))
    );
    assert_eq!(
        run(&prog("0.0 - 100000000000000000000.0")),
        Ok(format!("{}\n", i64::MIN))
    );
    let nan = "#[jit(always)] fn f(x: f64) -> i64 { x.to_int() } \
               fn main() { let z = 0.0; std::io::println(\"{}\", f(z / z)); }";
    assert_eq!(run(nan), Ok("0\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_float_round_is_half_away_from_zero() {
    // Matches the `Float::round` builtin (Rust `f64::round`), NOT Cranelift's
    // `nearest` (which rounds half to even: 2.5 -> 2).
    let prog = |v: &str| {
        format!(
            "#[jit(always)] fn f(x: f64) -> f64 {{ x.round() }} \
             fn main() {{ std::io::println(\"{{}}\", f({v})); }}"
        )
    };
    assert_eq!(run(&prog("2.5")), Ok("3\n".into()));
    assert_eq!(run(&prog("3.5")), Ok("4\n".into()));
    assert_eq!(run(&prog("-2.5")), Ok("-3\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_int_abs_compiles_via_trampoline_and_is_correct() {
    // `Int::abs` isn't a kernel intrinsic (it raises on overflow), but it still
    // compiles through the general method trampoline, which dispatches to the VM
    // (so the VM handles the `i64::MIN` raise). The compiled result must match
    // the interpreter.
    let src = "
        #[jit(always)]
        fn f(n: i64) -> i64 { n.abs() }
        fn main() { let neg = 0 - 5; std::io::println(\"{}\", f(neg)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("5\n".into()));
    assert!(
        compiled_fn(&vm, "f"),
        "n.abs() compiles via the method trampoline"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_float_remainder() {
    // Float `%` compiles to a helper (no native frem). The result takes the
    // sign of the dividend (Rust `%`), and `% 0.0` is NaN — not a raise, unlike
    // integer `% 0`.
    let prog = |a: &str, b: &str| {
        format!(
            "#[jit(always)] fn f(a: f64, b: f64) -> f64 {{ a % b }} \
             fn main() {{ std::io::println(\"{{}}\", f({a}, {b})); }}"
        )
    };
    let (out, vm) = run_and_vm(&prog("5.5", "2.0"));
    assert_eq!(out, Ok("1.5\n".into()));
    assert_eq!(run(&prog("0.0 - 5.5", "2.0")), Ok("-1.5\n".into()));
    assert!(run(&prog("5.5", "0.0")).is_ok()); // NaN, not an error
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_compiled_for_range_loop() {
    // `for i in 0..n` folds the heap iterator into a native counter.
    let src = "
        #[jit(always)]
        fn sum(n: i64) -> i64 {
            let s = 0;
            for i in 0..n { s = s + i; }
            s
        }
        fn main() { std::io::println(\"{}\", sum(100)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("4950\n".into())); // 0 + 1 + ... + 99
    assert!(any_compiled(&vm), "sum should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_for_range_inclusive_and_empty() {
    // Inclusive `0..=n` yields n too; empty and reversed ranges yield nothing.
    let incl = "#[jit(always)] fn f(n: i64) -> i64 { let s = 0; for i in 0..=n { s = s + i; } s } \
                fn main() { std::io::println(\"{}\", f(5)); }";
    assert_eq!(run(incl), Ok("15\n".into())); // 0+1+2+3+4+5
    let empty = "#[jit(always)] fn f() -> i64 { let s = 0; for i in 5..5 { s = s + i; } s } \
                 fn main() { std::io::println(\"{}\", f()); }";
    assert_eq!(run(empty), Ok("0\n".into()));
    let reversed = "#[jit(always)] fn f() -> i64 { let s = 0; for i in 5..3 { s = s + i; } s } \
                    fn main() { std::io::println(\"{}\", f()); }";
    assert_eq!(run(reversed), Ok("0\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_for_range_with_break_and_continue() {
    // `break`/`continue` are plain jumps, so they compile inside a native loop.
    let src = "
        #[jit(always)]
        fn f(n: i64) -> i64 {
            let s = 0;
            for i in 0..n {
                if i == 3 { continue; }
                if i == 7 { break; }
                s = s + i;
            }
            s
        }
        fn main() { std::io::println(\"{}\", f(100)); }";
    assert_eq!(run(src), Ok("18\n".into())); // 0+1+2 + 4+5+6 (skip 3, stop at 7)
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_narrow_int_arithmetic() {
    // u32 multiply wraps at 2^32, matching the interpreter.
    let src = "
        #[jit(always)]
        fn f(a: u32, b: u32) -> u32 { a * b }
        fn main() { std::io::println(\"{}\", f(100000, 100000)); }";
    // 100000 * 100000 = 10_000_000_000 -> wraps mod 2^32 = 1410065408
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("1410065408\n".into()));
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_narrow_signed_vs_unsigned() {
    // u8 comparison is unsigned: 200 > 100.
    let gt = "#[jit(always)] fn f(a: u8, b: u8) -> i64 { if a > b { 1 } else { 0 } } \
              fn main() { std::io::println(\"{}\", f(200, 100)); }";
    assert_eq!(run(gt), Ok("1\n".into()));
    // i8 `>>` is arithmetic (sign-extends): -8 >> 1 = -4.
    let sar = "#[jit(always)] fn f(x: i8, n: i8) -> i8 { x >> n } \
               fn main() { std::io::println(\"{}\", f(-8, 1)); }";
    assert_eq!(run(sar), Ok("-4\n".into()));
    // u8 `>>` is logical: 200 >> 1 = 100.
    let shr = "#[jit(always)] fn f(x: u8, n: u8) -> u8 { x >> n } \
               fn main() { std::io::println(\"{}\", f(200, 1)); }";
    assert_eq!(run(shr), Ok("100\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_usize_round_trips() {
    let src = "
        #[jit(always)]
        fn f(n: usize, m: usize) -> usize { n + m }
        fn main() { std::io::println(\"{}\", f(41, 1)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("42\n".into()));
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_bool_returning_function_boxes_a_bool() {
    // A `-> bool` function must box its result as `Value::Bool`, not an int, so
    // the caller can use it as a condition. (Regression: the JIT held a bool as
    // a 0/1 i64 and used to box it as an integer, which broke `if is_prime(n)`.)
    let src = "
        #[jit(always)]
        fn is_even(n: i64) -> bool { n % 2 == 0 }
        fn main() {
            let s = \"\";
            let i = 0;
            while i < 4 { s = s + (if is_even(i) { \"e\" } else { \"o\" }); i = i + 1; }
            std::io::println(\"{}\", s);
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("eoeo\n".into()));
    assert!(
        any_compiled(&vm),
        "is_even should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_adaptive_compiles_a_hot_unannotated_function() {
    // No `#[jit]` attribute: calling it many times (past the hotness threshold)
    // should auto-compile it, so it lands in this VM's compiled-code table.
    let src = "
        fn hot(n: i64) -> i64 { n * n + 1 }
        fn main() {
            let acc = 0;
            let i = 0;
            while i < 500 { acc = acc + hot(i); i = i + 1; }
            std::io::println(\"{}\", acc);
        }";
    // sum i*i+1 for i in 0..499 = 41541750 + 500
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("41542250\n".into()));
    assert!(
        any_compiled(&vm),
        "a function called 500x with no #[jit] should auto-compile and run native"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_f32_arithmetic() {
    // All-f32 arithmetic (a float literal would be f64, mixing types and
    // falling back, so the body uses only the f32 parameters).
    let src = "
        #[jit(always)]
        fn f(a: f32, b: f32) -> f32 { a * b + a }
        fn main() { std::io::println(\"{}\", f(2.0, 3.0)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("8\n".into())); // 2*3 + 2
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_narrow_int_divide_by_zero_raises() {
    // The zero-divisor guard works at narrow width too.
    let src = "#[jit(always)] fn f(a: u8, b: u8) -> u8 { a / b } \
               fn main() { std::io::println(\"{}\", f(10, 0)); }";
    assert_eq!(run(src), Err("attempt to divide by zero".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_for_over_a_list_falls_back() {
    // Iterating a list isn't a native integer range, so the function isn't
    // compiled; it interprets and still computes correctly.
    let src = "
        #[jit(always)]
        fn f() -> i64 { let s = 0; for x in [10, 20, 30] { s = s + x; } s }
        fn main() { std::io::println(\"{}\", f()); }";
    assert_eq!(run(src), Ok("60\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_deep_recursion_raises_instead_of_crashing() {
    // Infinite recursion in a compiled function must hit the depth guard and
    // raise, not overflow the real stack. Run on a program-sized stack (as a
    // real `xur` run would) so the guard, not the OS, is what stops it.
    let handle = std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK_SIZE)
        .spawn(|| {
            let src = "
                #[jit(always)]
                fn boom(n: i64) -> i64 { boom(n + 1) }
                fn main() { std::io::println(\"{}\", boom(0)); }";
            run(src)
        })
        .unwrap();
    let result = handle.join().unwrap();
    assert!(
        matches!(&result, Err(e) if e.contains("nested more than")),
        "expected a depth-limit error, got {result:?}"
    );
}
