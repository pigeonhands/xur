//! Several hooks on one function, of every kind a script makes: each made
//! over the one before, called, and removed.

use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::stub::native_hook::test_scripts::{load, run_main_text};

type Eight = extern "C" fn(i64, i64, i64, i64, i64, i64, i64, i64) -> i64;

/// Eight arguments, so that some are on the stack in both conventions.
#[inline(never)]
extern "C" fn eight(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64) -> i64 {
    black_box(a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g + 8 * h)
}

/// What the detours that are addresses run in turn: the originals of the
/// hook beneath and of the one above.
static ORIGINALS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// How often each has run.
static RUNS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

extern "C" fn set_original(which: usize, original: usize) {
    ORIGINALS[which].store(original, Ordering::SeqCst);
}

extern "C" fn take_runs(which: usize) -> usize {
    RUNS[which].swap(0, Ordering::SeqCst)
}

#[allow(clippy::too_many_arguments)]
extern "C" fn detour<const WHICH: usize>(
    a: i64,
    b: i64,
    c: i64,
    d: i64,
    e: i64,
    f: i64,
    g: i64,
    h: i64,
) -> i64 {
    RUNS[WHICH].fetch_add(1, Ordering::SeqCst);
    let original = ORIGINALS[WHICH].load(Ordering::SeqCst);
    // SAFETY: the original of a hook on `eight`, or on a hook of it.
    let original: Eight = unsafe { std::mem::transmute(original) };
    original(a, b, c, d, e, f, g, h) + 1000
}

const EIGHT: &str = "fn(i64, i64, i64, i64, i64, i64, i64, i64) -> i64";

/// Each kind of hook, by the script that makes it; `SEEN` is the cell it
/// counts its calls in and `WHICH` its place. With what it adds to the
/// result.
fn kinds() -> [(&'static str, String, i64); 5] {
    [
        (
            "address",
            format!(
                "{{ let hook = hooking::create(target, if WHICH == 0 {{ {} }} else {{ {} }}).unwrap(); \
                 set_original.call(WHICH, hook.original().unwrap()); hook }}",
                detour::<0> as *const () as usize, detour::<1> as *const () as usize
            ),
            1000,
        ),
        (
            "registers",
            "hooking::create(target, |a: i64, b: i64| { SEEN.set(SEEN.get() + 1); None }).unwrap()"
                .to_owned(),
            0,
        ),
        (
            "declared",
            format!(
                "hooking::create_as::<{EIGHT}>(target, |a, b, c, d, e, f, g, h| \
                 {{ SEEN.set(SEEN.get() + h); None }}).unwrap()"
            ),
            0,
        ),
        (
            "declared, in registers",
            "hooking::create_as::<fn(i64, i64) -> i64>(target, |a, b| \
             { SEEN.set(SEEN.get() + a); None }).unwrap()"
                .to_owned(),
            0,
        ),
        (
            "call",
            format!(
                "hooking::create_as::<{EIGHT}>(target, |call: hooking::Call| \
                 {{ SEEN.set(SEEN.get() + 1); Some(call.original_unchanged() + 1000) }}).unwrap()"
            ),
            1000,
        ),
    ]
}

#[test]
fn hooks_of_every_kind_stack_and_the_last_one_comes_off_first() {
    let target = eight as *const () as usize;
    let mut pairs = String::new();
    for (beneath, make_beneath, beneath_adds) in kinds() {
        for (above, make_above, above_adds) in kinds() {
            let make_beneath = make_beneath.replace("SEEN", "low").replace("WHICH", "0");
            let make_above = make_above.replace("SEEN", "high").replace("WHICH", "1");
            let one = 36 + beneath_adds;
            let both = one + above_adds;
            pairs.push_str(&format!(
                r#"
    let pair = "{above} over {beneath}";
    check(pair, 36, 0, 0);
    let beneath = {make_beneath};
    beneath.apply().unwrap();
    check(pair, {one}, 1, 0);
    let above = {make_above};
    check(pair, {one}, 1, 0);
    above.apply().unwrap();
    check(pair, {both}, 1, 1);
    match beneath.remove() {{
        Err(hooking::HookError::RemoveFailed(why)) => assert::is_true(why.contains("changed by something else")),
        Err(other) => assert::fail(other),
        Ok(_) => assert::fail(pair),
    }}
    assert::is_true(beneath.is_applied().unwrap());
    check(pair, {both}, 1, 1);
    above.remove().unwrap();
    check(pair, {one}, 1, 0);
    above.apply().unwrap();
    check(pair, {both}, 1, 1);
    above.remove().unwrap();
    beneath.remove().unwrap();
    check(pair, 36, 0, 0);
"#
            ));
        }
    }
    let vm = load(&format!(
        r#"
use std::assert;
use std::cell;
use std::native;
use std::stub::hooking;

fn main() -> str {{
    let target = {target};
    let call = native::bind_at::<{EIGHT}>(target);
    let set_original = native::bind_at::<fn(usize, usize)>({set_original});
    let take_runs = native::bind_at::<fn(usize) -> usize>({take_runs});
    let low = cell::new(0);
    let high = cell::new(0);
    // One call, and how often the hook beneath and the one above ran.
    let check = |pair: str, result: i64, lows: i64, highs: i64| {{
        low.set(0);
        high.set(0);
        assert::is_eq((pair, call.call(1, 1, 1, 1, 1, 1, 1, 1)), (pair, result));
        assert::is_eq((pair, low.get() + take_runs.call(0), high.get() + take_runs.call(1)), (pair, lows, highs));
    }};
    {pairs}
    "done"
}}
"#,
        set_original = set_original as *const () as usize,
        take_runs = take_runs as *const () as usize,
    ));
    assert_eq!(run_main_text(&vm), "done");
}

#[inline(never)]
extern "C" fn negated(value: i64) -> i64 {
    black_box(-value)
}

#[inline(never)]
extern "C" fn negated_again(value: i64) -> i64 {
    black_box(black_box(-value))
}

extern "C" fn plus_one(value: i64) -> i64 {
    value + 1
}

extern "C" fn plus_two(value: i64) -> i64 {
    value + 2
}

#[test]
fn hooks_on_one_slot_stack_and_the_last_one_comes_off_first() {
    let slot = Box::leak(Box::new(negated as *const () as usize));
    let vm = load(&format!(
        r#"
use std::assert;
use std::stub::hooking;

fn holds(hook: hooking::Hook) -> _ {{ hook.original().unwrap() }}

fn main() -> str {{
    let beneath = hooking::pointer_slot({slot}, {one}).unwrap();
    // Made before the one beneath is applied, it is for the function the
    // slot held then.
    let early = hooking::pointer_slot({slot}, {two}).unwrap();
    beneath.apply().unwrap();
    match early.apply() {{
        Err(hooking::HookError::ApplyFailed(_)) => (),
        Err(other) => assert::fail(other),
        Ok(_) => assert::fail("a slot was changed that holds another function"),
    }}
    let above = hooking::pointer_slot({slot}, {two}).unwrap();
    assert::is_eq(holds(beneath), {negated});
    assert::is_eq(holds(above), {one});
    above.apply().unwrap();
    match beneath.remove() {{
        Err(hooking::HookError::RemoveFailed(_)) => (),
        Err(other) => assert::fail(other),
        Ok(_) => assert::fail("the hook beneath was removed"),
    }}
    above.remove().unwrap();
    beneath.remove().unwrap();
    "done"
}}
"#,
        slot = std::ptr::from_ref(slot) as usize,
        one = plus_one as *const () as usize,
        two = plus_two as *const () as usize,
        negated = negated as *const () as usize,
    ));
    assert_eq!(run_main_text(&vm), "done");
    assert_eq!(*slot, negated as *const () as usize);
}

/// A hook is made from the code it finds, and is not applied to other code.
#[test]
fn a_hook_made_before_another_was_applied_is_refused() {
    let target = negated as *const () as usize;
    let vm = load(&format!(
        r#"
use std::assert;
use std::native;
use std::stub::hooking;

fn main() -> str {{
    let call = native::bind_at::<fn(i64) -> i64>({target});
    let first = hooking::create({target}, |value: i64| if value > 5 {{ Some(1) }} else {{ None }}).unwrap();
    let second = hooking::create({target}, |value: i64| if value > 7 {{ Some(2) }} else {{ None }}).unwrap();
    first.apply().unwrap();
    assert::is_eq(call.call(6), 1);
    assert::is_true(second.apply().is_err());
    assert::is_false(second.is_applied().unwrap());
    assert::is_eq((call.call(8), call.call(6), call.call(5)), (1, 1, -5));
    first.remove().unwrap();
    assert::is_eq(call.call(8), -8);
    second.apply().unwrap();
    assert::is_eq((call.call(8), call.call(6)), (2, -6));
    second.remove().unwrap();
    assert::is_eq(call.call(8), -8);
    "done"
}}
"#
    ));
    assert_eq!(run_main_text(&vm), "done");
}

#[test]
fn a_hook_is_not_put_back_without_the_one_it_was_made_over() {
    let target = negated_again as *const () as usize;
    let vm = load(&format!(
        r#"
use std::assert;
use std::native;
use std::stub::hooking;

fn main() -> str {{
    let call = native::bind_at::<fn(i64) -> i64>({target});
    let beneath = hooking::create({target}, |value: i64| Some(1)).unwrap();
    beneath.apply().unwrap();
    let above = hooking::create({target}, |value: i64| None).unwrap();
    above.apply().unwrap();
    above.remove().unwrap();
    beneath.remove().unwrap();
    assert::is_eq(call.call(8), -8);
    assert::is_true(above.apply().is_err());
    assert::is_eq(call.call(8), -8);
    beneath.apply().unwrap();
    above.apply().unwrap();
    assert::is_eq(call.call(8), 1);
    above.remove().unwrap();
    beneath.remove().unwrap();
    assert::is_eq(call.call(8), -8);
    "done"
}}
"#
    ));
    assert_eq!(run_main_text(&vm), "done");
}
