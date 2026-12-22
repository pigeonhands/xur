//! A list whose lock was held by a thread that panicked is still usable.

use xur_runtime::Value;

use super::repl_vm;
use crate::interp::Interp;

#[test]
fn a_list_pattern_reads_a_list_whose_lock_is_poisoned() {
    let list = Value::list(vec![Value::int(7)]);
    let Value::List(items) = &list else {
        unreachable!("`Value::list` builds a list")
    };
    let held = std::sync::Arc::clone(items);
    let panicked = std::thread::spawn(move || {
        let _guard = held.lock().unwrap();
        panic!("poison the list's lock");
    })
    .join();
    assert!(panicked.is_err());
    assert!(items.is_poisoned());

    let vm = repl_vm();
    let interp = Interp::new(&vm.shared);
    assert!(interp.is_list(&list, 1, false));
    assert!(matches!(interp.project(&list, 0), Ok(Value::Int(_))));
}
