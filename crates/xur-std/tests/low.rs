//! Edge values in the small modules: `bytes`, `str`, `time`, `decimal`,
//! `process`, `sync`.

mod common;

use common::{error, output, run_within};

#[test]
fn more_zeroed_bytes_than_can_be_allocated_is_an_error() {
    let message = error("use std::bytes;\nfn main() { bytes::zeroed(9223372036854775807); }");
    assert!(message.contains("not enough memory"), "{message}");
}

#[test]
fn the_most_negative_index_clamps_to_the_start() {
    let printed = output(
        "use std::io;\nfn main() { io::println(\"{}\", \"hello\".slice(-9223372036854775807 - 1, 2)); }",
    );
    assert_eq!(printed, "he\n");
}

#[test]
fn a_duration_too_long_to_count_is_an_error() {
    let message =
        error("use std::time;\nfn main() { time::from_secs(10000000000000000000.0).secs(); }");
    assert!(message.contains("too long"), "{message}");
    let message =
        error("use std::time;\nfn main() { time::from_secs(9000000000000000000).nanos(); }");
    assert!(message.contains("too long"), "{message}");
}

#[test]
fn rounding_to_a_negative_number_of_places_is_an_error() {
    let message = error("use std::decimal;\nfn main() { decimal::from_int(5).round_dp(-1); }");
    assert!(message.contains("-1"), "{message}");
}

#[cfg(unix)]
#[test]
fn a_process_another_thread_waits_for_can_be_killed() {
    let printed = run_within(
        20,
        r#"use std::io;
use std::process;
use std::thread;
fn main() -> Result<()> {
    let child = process::spawn("sleep", ["60"])?;
    let waiter = thread::spawn(|| child.wait());
    thread::sleep(200);
    child.kill()?;
    io::println("{}", waiter.join());
    Ok(())
}"#,
    )
    .unwrap();
    assert_eq!(printed, "Ok(-1)\n");
}

#[test]
fn try_recv_answers_while_another_thread_waits_in_recv() {
    let printed = run_within(
        20,
        r#"use std::io;
use std::sync;
use std::thread;
fn main() {
    let (sender, receiver) = sync::channel();
    let waiter = thread::spawn(|| receiver.recv());
    thread::sleep(200);
    io::println("{}", receiver.try_recv());
    sender.send(7).unwrap();
    io::println("{}", waiter.join());
}"#,
    )
    .unwrap();
    assert_eq!(printed, "None\nSome(7)\n");
}

#[test]
fn the_last_of_a_repeated_json_key_wins() {
    let printed = output(
        r#"use std::io;
use std::json;
fn main() -> Result<()> {
    let value = json::parse("{\"a\":1,\"b\":3,\"a\":2}")?;
    io::println("{} {}", value.a, json::stringify(value)?);
    Ok(())
}"#,
    );
    assert_eq!(printed, "2 {\"a\":2,\"b\":3}\n");
}
