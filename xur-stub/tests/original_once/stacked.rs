//! Two hooks on one managed method: each pair of kinds, called, and removed
//! in either order.

use super::{ASSEMBLY, Frontend, Shape, TYPE, load};

/// A kind of hook a script makes on a method.
#[derive(Clone, Copy)]
enum Kind {
    /// `hook`, whose callback lets the call run.
    Hook,
    /// `hook_as`, the same with the signature declared.
    HookAs,
    /// `hook_args`, which adds 1 to the last argument.
    HookArgs,
    /// `hook`, whose callback runs the original and adds 1000 to what it
    /// returns.
    Call,
}

const KINDS: [Kind; 4] = [Kind::Hook, Kind::HookAs, Kind::HookArgs, Kind::Call];

/// One method whose arguments are in registers, and one with arguments on
/// the stack, whose original Mono calls through its invoke and CoreCLR can't
/// call from a callback.
const SHAPES: [&str; 2] = ["Short", "Seventeen"];

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Hook => "hook",
            Kind::HookAs => "hook_as",
            Kind::HookArgs => "hook_args",
            Kind::Call => "call",
        }
    }

    /// The script that makes this hook on `shape`, counting its calls in the
    /// cell `seen`.
    fn script(self, frontend: &Frontend, shape: &Shape, seen: &str) -> String {
        let count = format!("{seen}.set({seen}.get() + 1);");
        let arity = shape.parameters.len();
        let names: Vec<String> = (0..arity).map(|index| format!("a{index}")).collect();
        let all = names.join(", ");
        let code = format!("code(\"{}\")", shape.name);
        match self {
            Kind::Hook => format!("{code}.hook(|{all}| {{ {count} None }})"),
            Kind::HookAs => {
                let first = match shape.name {
                    "Short" => frontend.object,
                    _ => "i32",
                };
                let rest = ", i32".repeat(arity - 1);
                format!(
                    "{code}.hook_as::<fn({first}{rest}) -> i32>(|{all}| {{ {count} None }}).unwrap()"
                )
            }
            Kind::HookArgs => {
                let kept = names[..arity - 1].join(", ");
                let last = &names[arity - 1];
                format!("{code}.hook_args(|{all}| {{ {count} ({kept}, {last} + 1) }})")
            }
            Kind::Call => format!(
                "{code}.hook(|call: hooking::Call| {{ {count} Some(call.original_unchanged() + 1000) }})"
            ),
        }
    }

    /// What this hook adds to what `shape`'s method returns.
    fn adds(self, frontend: &Frontend, shape: &Shape) -> usize {
        match self {
            Kind::Hook | Kind::HookAs => 0,
            // An argument counts times its position.
            Kind::HookArgs => shape.parameters.len(),
            // The callback that can't call the original fails, and the
            // method runs after it.
            Kind::Call if frontend.module == "coreclr" && shape.name == "Seventeen" => 0,
            Kind::Call => 1000,
        }
    }
}

/// One process for each method and the hook beneath.
pub fn names() -> impl Iterator<Item = String> {
    SHAPES
        .into_iter()
        .flat_map(|shape| KINDS.map(|beneath| format!("stacked_{shape}_{}", beneath.name())))
}

pub fn run_in_this_process(frontend: &Frontend, name: &str) {
    let (shape, beneath) = SHAPES
        .into_iter()
        .flat_map(|shape| KINDS.map(|beneath| (shape, beneath)))
        .find(|(shape, beneath)| name == format!("stacked_{shape}_{}", beneath.name()))
        .unwrap();
    let shape = Shape::named(shape);
    for above in KINDS {
        println!("{name} under {}", above.name());
        let vm = load(&script(frontend, shape, beneath, above));
        if let Err(error) = vm.run_fn("main").expect("no such function") {
            panic!("{name} under {}: {}", above.name(), error.message());
        }
    }
}

fn script(frontend: &Frontend, shape: &Shape, beneath: Kind, above: Kind) -> String {
    let Frontend { module, code, .. } = frontend;
    let name = shape.name;
    let plain = shape.sum();
    let one = plain + beneath.adds(frontend, shape) as f64;
    let both = one + above.adds(frontend, shape) as f64;
    // An exception passes a callback that runs the original by.
    let make_beneath = beneath.script(frontend, shape, "low");
    let make_above = above.script(frontend, shape, "high");
    format!(
        r#"
use std::assert;
use std::cell;
use std::stub::hooking;
use std::stub::{module};

fn ops(name: str) -> {module}::MethodPtr {{
    {module}::attach().unwrap().method("{ASSEMBLY}", "{TYPE}", name).unwrap()
}}

fn code(name: str) -> {module}::MethodPtr {{ ops(name){code} }}

fn main() {{
    let low = cell::new(0);
    let high = cell::new(0);
    // One call, and whether each hook ran once for it, or not at all, and
    // the method once.
    let check = |when: str, result: f64, lows: i64, highs: i64| {{
        low.set(0);
        high.set(0);
        ops("Forget").call();
        let before = ops("Runs").call();
        assert::is_eq((when, ops("Call{name}").call_float()), (when, result));
        assert::is_eq((when, low.get(), high.get()), (when, lows, highs));
        assert::is_eq((when, ops("Runs").call() - before), (when, 1));
    }};
    let check_all = |when: str, result: f64, lows: i64, highs: i64| {{
        check(when, result, lows, highs);
        ops("SetFail").call(1);
        check(when, -1.0, lows, highs);
        assert::is_eq((when, ops("CaughtIsLast").call()), (when, 1));
        ops("SetFail").call(0);
    }};
    check_all("unhooked", {plain:?}, 0, 0);
    let beneath = {make_beneath};
    check_all("one hook", {one:?}, 1, 0);
    let above = {make_above};
    check_all("two hooks", {both:?}, 1, 1);

    // The one beneath can't go first, and stays as it was.
    match beneath.remove() {{
        Err(hooking::HookError::RemoveFailed(why)) => assert::is_true(why.contains("changed by something else")),
        Err(other) => assert::fail(other),
        Ok(_) => assert::fail("the hook beneath was removed"),
    }}
    assert::is_true(beneath.is_applied().unwrap());
    check_all("still two hooks", {both:?}, 1, 1);
    above.remove().unwrap();
    check_all("the first hook again", {one:?}, 1, 0);

    // On again, and off in order.
    above.apply().unwrap();
    check_all("two hooks again", {both:?}, 1, 1);
    above.remove().unwrap();
    beneath.remove().unwrap();
    check_all("unhooked again", {plain:?}, 0, 0);
}}
"#
    )
}
