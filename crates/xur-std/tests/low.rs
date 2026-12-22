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

#[test]
fn decimals_add_subtract_multiply_divide_and_compare() {
    let printed = output(
        r#"use std::decimal;
use std::io;
fn main() -> Result<()> {
    let price = decimal::from_str("19.99")?;
    let three = decimal::from_int(3);
    io::println("{} {} {}", price.add(three)?, price.sub(three)?, price.mul(three)?);
    io::println("{} {}", decimal::from_int(1).div(decimal::from_int(8))?, decimal::from_int(7).rem(three)?);
    io::println("{} {} {}", price.neg(), price.cmp(three), three.cmp(price));
    io::println("{} {}", three.cmp(decimal::from_str("3.00")?), decimal::from_int(0).is_zero());
    let huge = decimal::from_str("79228162514264337593543950335")?;
    match huge.add(huge) {
        Ok(sum) => io::println("sum {}", sum),
        Err(decimal::Error::OutOfRange) => io::println("out of range"),
        Err(other) => io::println("other {}", other),
    }
    match huge.mul(huge) {
        Ok(product) => io::println("product {}", product),
        Err(decimal::Error::OutOfRange) => io::println("out of range"),
        Err(other) => io::println("other {}", other),
    }
    match three.div(decimal::from_int(0)) {
        Ok(quotient) => io::println("quotient {}", quotient),
        Err(decimal::Error::DivisionByZero) => io::println("division by zero"),
        Err(other) => io::println("other {}", other),
    }
    match three.rem(decimal::from_int(0)) {
        Ok(remainder) => io::println("remainder {}", remainder),
        Err(decimal::Error::DivisionByZero) => io::println("division by zero"),
        Err(other) => io::println("other {}", other),
    }
    Ok(())
}"#,
    );
    assert_eq!(
        printed,
        "22.99 16.99 59.97\n0.125 1\n-19.99 1 -1\n0 true\nout of range\nout of range\ndivision by zero\ndivision by zero\n"
    );
}

#[test]
fn pushing_a_value_that_is_not_a_byte_is_an_error() {
    for value in ["256", "300", "-1"] {
        let message = error(&format!(
            "use std::bytes;\nfn main() {{ let data = bytes::zeroed(0); data.push({value}); }}"
        ));
        assert!(message.contains("does not fit in `u8`"), "{message}");
    }
    let printed = output(
        "use std::bytes;\nuse std::io;\nfn main() { let data = bytes::zeroed(0); data.push(0); data.push(255); io::println(\"{}\", data.to_hex()); }",
    );
    assert_eq!(printed, "00ff\n");
}
