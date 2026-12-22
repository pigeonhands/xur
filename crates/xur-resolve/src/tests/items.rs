use super::resolve_src;

#[test]
fn prelude_and_examples_declare_without_errors() {
    resolve_src("").assert_no_errors();
    resolve_src(include_str!("../../../../example/lang/math.xur")).assert_no_errors();
}

#[test]
fn duplicate_items() {
    assert_eq!(
        resolve_src("fn a() {}\nfn a() {}").errors,
        ["the name `a` is defined multiple times"]
    );
    assert_eq!(
        resolve_src("struct S;\nenum S { A }").errors,
        ["the name `S` is defined multiple times"]
    );
    assert_eq!(
        resolve_src("enum E { A, A }").errors,
        ["the name `A` is defined multiple times"]
    );
}

#[test]
fn types_and_values_have_separate_namespaces() {
    resolve_src("struct S { x: u32 }\nfn S() {}").assert_no_errors();
    assert_eq!(
        resolve_src("struct S(u32);\nfn S() {}").errors,
        ["the name `S` is defined multiple times"],
        "a tuple struct also names its constructor"
    );
}

#[test]
fn import_conflicting_with_an_item() {
    assert_eq!(
        resolve_src("use std::io;\nfn io() {}").errors,
        ["the name `io` is defined multiple times"]
    );
}

/// The values of the variants of the enum `E` in `src`, in order.
fn variant_values(src: &str) -> (Vec<Option<i64>>, Vec<String>) {
    let resolved = resolve_src(src);
    let resolutions = resolved.program.resolutions();
    let items = crate::ItemIndex::new(&resolved.program);
    let mut variants: Vec<_> = resolutions
        .defs
        .iter()
        .filter(|(def, data)| {
            matches!(data.kind, crate::DefKind::Variant)
                && resolutions.def_path(*def).starts_with("E::")
        })
        .map(|(def, _)| def)
        .collect();
    variants.sort();
    let values = variants
        .iter()
        .map(|def| {
            let value = resolutions.repr_values.get(def).copied();
            // The item index reports the same value, not one of its own.
            assert_eq!(items.repr_value(*def), value);
            value
        })
        .collect();
    (values, resolved.errors)
}

#[test]
fn repr_enum_variants_count_on_from_the_value_before() {
    assert_eq!(
        variant_values("#[repr(u8)] enum E { A, B, C = 10, D, F = (1 + 1) * 3, G = 1 << 7 }"),
        (
            vec![Some(0), Some(1), Some(10), Some(11), Some(6), Some(128)],
            vec![]
        )
    );
    assert_eq!(
        variant_values("#[repr(i8)] enum E { A = -128, B, C = -(2 - 4) | 0x10 }"),
        (vec![Some(-128), Some(-127), Some(18)], vec![])
    );
    assert_eq!(
        variant_values("enum E { A, B }"),
        (vec![None, None], vec![])
    );
}

#[test]
fn repr_enum_values_must_fit_be_distinct_and_be_integers() {
    let does_not_fit =
        |value: &str, ty: &str| format!("the value `{value}` does not fit this `{ty}` enum");
    assert_eq!(
        variant_values("#[repr(u8)] enum E { A = 300, B, C = 255, D }"),
        (
            vec![None, None, Some(255), None],
            vec![does_not_fit("300", "u8"), does_not_fit("256", "u8")]
        )
    );
    assert_eq!(
        variant_values("#[repr(u16)] enum E { A = -1 }"),
        (vec![None], vec![does_not_fit("-1", "u16")])
    );
    // The last value of the widest type has nothing after it.
    assert_eq!(
        variant_values("#[repr(i64)] enum E { A = 9223372036854775807 }"),
        (vec![Some(i64::MAX)], vec![])
    );
    assert_eq!(
        variant_values("#[repr(i64)] enum E { A = 9223372036854775807, B }"),
        (
            vec![Some(i64::MAX), None],
            vec![does_not_fit("9223372036854775808", "i64")]
        )
    );
    assert_eq!(
        variant_values("#[repr(u8)] enum E { A = 1, B = 0, C }"),
        (
            vec![Some(1), Some(0), None],
            vec!["the value `1` is given to two variants".to_owned()]
        )
    );
    let not_an_integer = "a variant's value must be an integer".to_owned();
    assert_eq!(
        variant_values("const N = 2;\n#[repr(u8)] enum E { A = N, B = \"b\", C = 1 < 2 }").1,
        vec![not_an_integer; 3]
    );
    assert_eq!(
        variant_values("#[repr(u8)] enum E { A = 1 / 0, B = 1 << 200, C = 1 % 0 }").1,
        [
            "this value divides by zero",
            "this value is too large to compute",
            "this value divides by zero"
        ]
    );
}

#[test]
fn only_repr_enums_give_variants_values() {
    assert_eq!(
        variant_values("enum E { A = 1, B }"),
        (
            vec![None, None],
            vec!["a variant has a value only in a `#[repr(..)]` enum".to_owned()]
        )
    );
}

#[test]
fn names_in_a_variants_value_are_resolved() {
    assert_eq!(
        resolve_src("#[repr(u8)] enum E { A = nope + 1 }").errors,
        [
            "a variant's value must be an integer",
            "cannot find value `nope` in this scope"
        ]
    );
}

#[test]
fn every_primitive_type_is_found_by_its_name() {
    use crate::PrimTy;
    use xur_span::Symbol;
    let all: Vec<_> = PrimTy::all().collect();
    assert_eq!(all.len(), 6 + 10 + 2);
    for ty in all {
        assert_eq!(PrimTy::from_name(Symbol::intern(ty.name())), Some(ty));
    }
    for other in ["i7", "string", "Str", "", "list"] {
        assert_eq!(PrimTy::from_name(Symbol::intern(other)), None, "{other}");
    }
}
