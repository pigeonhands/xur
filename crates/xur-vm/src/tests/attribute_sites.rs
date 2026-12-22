//! Registered attributes are checked against what they are written on.

use std::sync::Arc;

use xur_resolve::Program;
use xur_span::MemoryFileLoader;

fn errors(src: &str) -> Vec<String> {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (_, diags) = Program::load(
        std::path::Path::new("main.xur"),
        Box::new(loader),
        Box::new(registry),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    diags.into_iter().map(|diag| diag.message).collect()
}

#[test]
fn an_attribute_goes_only_where_it_is_registered_for() {
    assert_eq!(
        errors("#![disable_jit]\n#[jit(always)]\nfn main() {}"),
        [""; 0]
    );
    assert_eq!(
        errors("#[jit(always)]\nstruct S { x: i64 }\nfn main() {}"),
        ["`#[jit]` cannot be put on a struct"]
    );
    assert_eq!(
        errors("#[jit(always)]\nenum E { A }\nstruct S { #[jit(always)] x: i64 }\nfn main() {}"),
        [
            "`#[jit]` cannot be put on an enum",
            "`#[jit]` cannot be put on a field"
        ]
    );
    assert_eq!(
        errors("#![jit(always)]\nfn main() {}"),
        ["`#![jit]` cannot be put on a module"]
    );
    assert_eq!(
        errors("#[disable_jit]\nfn main() {}"),
        ["`#[disable_jit]` cannot be put on a function"]
    );
    // Attributes nothing registered are still left alone on items.
    assert_eq!(errors("#[made_up]\nstruct S;\nfn main() {}"), [""; 0]);
}
