//! Lists and maps that contain themselves can be shown and compared.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::run;

/// Runs `body` in `main` with `std::io` imported, failing the test if the
/// program hasn't finished in a few seconds.
fn run_main(body: &str) -> Result<String, String> {
    let source = format!("use std::io;\nfn main() {{ {body} }}");
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(run(&source));
    });
    receiver
        .recv_timeout(Duration::from_secs(20))
        .expect("the program finished")
}

#[test]
fn a_list_that_contains_itself_is_shown_with_a_marker() {
    assert_eq!(
        run_main(r#"let xs = [1, "a"]; xs.push(xs); io::println("{}", xs);"#),
        Ok("[1, \"a\", [...]]\n".into())
    );
}

#[test]
fn a_map_that_contains_itself_is_shown_with_a_marker() {
    assert_eq!(
        run_main(r#"let m = #{}; m.insert("me", m); io::println("{}", m);"#),
        Ok("#{\"me\": #{...}}\n".into())
    );
}

#[test]
fn a_list_shown_twice_in_one_value_is_not_a_cycle() {
    assert_eq!(
        run_main(r#"let xs = [1]; io::println("{}", (xs, xs));"#),
        Ok("([1], [1])\n".into())
    );
}

#[test]
fn lists_that_contain_themselves_compare() {
    assert_eq!(
        run_main(
            r#"let xs = [1, "a"]; xs.push(xs);
               let ys = [1, "a"]; ys.push(ys);
               io::println("{} {}", xs == ys, xs == [1, "a", 2]);"#
        ),
        Ok("true false\n".into())
    );
}
