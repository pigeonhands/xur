//! The StS2 trainer's map forecast (`example/sts2/ahead.xur` and
//! `unknown.xur`), run without the game.

use std::path::Path;
use std::sync::Arc;

use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;

use crate::make_registry;

fn run(function: &str) -> Value {
    let registry = make_registry();
    let loader = MemoryFileLoader::new([
        ("sts2/main.xur", include_str!("sts2_map.xur")),
        (
            "sts2/ahead.xur",
            include_str!("../../example/sts2/ahead.xur"),
        ),
        (
            "sts2/unknown.xur",
            include_str!("../../example/sts2/unknown.xur"),
        ),
    ]);
    let (program, diags) = Program::load(
        Path::new("sts2/main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diags.iter().map(|d| &d.message).collect();
    assert!(diags.is_empty(), "{messages:#?}");
    let vm = xur_vm::Vm::new(program, registry, Box::new(std::io::sink()));
    match vm.run_fn(function) {
        Some(Ok(value)) => value,
        Some(Err(error)) => panic!("{}", error.message()),
        None => panic!("no function {function}"),
    }
}

// The sequences are what the game's own `UnknownMapPointOdds.Roll` returned for
// the same seeds and rules: 1 fight, 2 elite, 4 treasure, 5 shop, 6 event.
const EXPECTED: &[&str] = &[
    "plain 0: 6 6 6 1 6 1 1 5 6 5 6 6 5 1 6 6 1 5 1 1 4 6 6 1",
    "plain 1: 6 1 6 1 6 1 4 5 6 6 6 1 6 6 1 6 5 6 4 1 1 6 1 5",
    "plain 2: 6 6 6 1 6 6 1 4 6 1 6 5 4 1 6 6 6 4 5 1 6 6 4 1",
    "shop blocked 0: 6 6 6 1 6 1 1 6 6 5 6 6 6 1 6 6 1 5 1 1 4 6 6 1",
    "shop blocked 1: 6 1 6 1 6 1 4 5 6 6 6 1 6 6 1 6 6 6 4 1 1 5 1 6",
    "shop blocked 2: 6 6 6 1 6 6 1 4 6 1 6 6 4 1 6 5 6 4 6 1 6 6 4 1",
    "juzu 0: 6 6 6 6 6 5 4 6 6 6 6 6 6 6 6 6 4 6 5 5 6 6 6 6",
    "juzu 1: 6 6 6 4 6 4 5 6 6 6 6 6 6 6 4 6 6 6 6 5 4 6 6 6",
    "juzu 2: 6 6 6 6 6 6 4 5 6 6 6 6 6 4 6 6 6 6 6 5 6 6 6 5",
    "deadly 0: 6 6 6 1 6 1 1 4 6 5 6 6 4 1 5 6 1 2 1 1 4 2 5 1",
    "deadly 1: 6 1 6 1 6 1 4 5 5 6 6 1 6 6 1 4 2 6 2 1 1 2 1 2",
    "deadly 2: 6 6 6 1 6 6 1 4 6 1 6 5 2 1 5 2 4 2 2 1 6 6 2 1",
    "straight: 0=fight#0 1=elite#0 2=fight#1 3=chest#0 4=fight#2",
    "limit: 0=fight#0 1=elite#0 3=chest#0",
    "fork: 0=fight#0 1=fight#1 3=fight#1/fight#2",
    "? are fights: 0=fight#0 1=fight#1 2=fight#2",
    "? are events: 0=event#0 1=fight#0 2=event#1 3=fight#1",
    "events only: 0=event#0 1=fight#0 2=event#1 3=fight#1",
    "ancient: 1=event#1",
    "dowsing: 0=fight#0 1=fight#1 2=chest#0 3=fight#2",
    "shop: 0=shop#0 2=fight#0",
    "after a shop room: 2=event#0",
    "in a shop now: 0=event#0 2=fight#0",
    "before shops: 0=event#0",
];

#[test]
fn forecast_matches_the_game_and_every_path() {
    let Value::Str(text) = run("main") else {
        panic!("main returns a string");
    };
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines, EXPECTED);
}

// The walk joins paths that met the same rooms, so a full act is a matter of
// milliseconds, not of every path through it (over a million here).
#[test]
fn a_full_map_is_walked_joining_paths() {
    let start = std::time::Instant::now();
    let Value::Int(rooms) = run("walk_full_map") else {
        panic!("walk_full_map returns a count");
    };
    eprintln!("walked in {:?}", start.elapsed());
    assert!(rooms.to_i128() > 50, "{rooms:?}");
}
