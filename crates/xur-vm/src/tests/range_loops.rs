//! `for` over a range of integers.

use super::run;

#[test]
fn a_range_loop_visits_each_integer_once() {
    let src = r#"
        fn main() {
            let seen = [];
            for i in 3..6 { seen.push(i); }
            for i in 5..2 { seen.push(i); }
            for i in -2..=0 { seen.push(i); }
            for i in 9223372036854775806..9223372036854775807 { seen.push(i); }
            for i in 9223372036854775806..=9223372036854775807 { seen.push(i); }
            std::io::println("{}", seen);
        }"#;
    assert_eq!(
        run(src).unwrap(),
        "[3, 4, 5, -2, -1, 0, 9223372036854775806, 9223372036854775806, 9223372036854775807]\n"
    );
}

#[test]
fn threads_sharing_a_range_iterator_each_get_different_integers() {
    let iter = std::sync::Arc::new(xur_runtime::ValueIter::ints(0, 20_000));
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let iter = std::sync::Arc::clone(&iter);
            std::thread::spawn(move || std::iter::from_fn(|| iter.next().unwrap()).count())
        })
        .collect();
    let taken: usize = workers.into_iter().map(|w| w.join().unwrap()).sum();
    assert_eq!(taken, 20_000);
}
