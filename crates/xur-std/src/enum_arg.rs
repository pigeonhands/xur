//! Parameters that take a value of an enum or, as a string, the name of one.
//!
//! Each such parameter is a `one_of!` union of the enum and `String`; the
//! string form is looked up in a table of the names the parameter accepts.

use xur_runtime::RuntimeError;

/// The value `given` names in `names`, or an error that says what was given
/// and lists every name `what` (such as "module kind") can be given as.
pub(crate) fn named_value<T: Copy>(
    what: &str,
    given: &str,
    names: &[(&str, T)],
) -> Result<T, RuntimeError> {
    if let Some((_, value)) = names.iter().find(|(name, _)| *name == given) {
        return Ok(*value);
    }
    let valid: Vec<String> = names.iter().map(|(name, _)| format!("{name:?}")).collect();
    Err(RuntimeError::new(format!(
        "unknown {what} {given:?}: expected one of {}",
        valid.join(", ")
    )))
}

#[cfg(test)]
mod tests {
    use super::named_value;

    #[test]
    fn an_unknown_name_lists_the_names_there_are() {
        let names = [("one", 1), ("two", 2)];
        assert_eq!(named_value("count", "two", &names).unwrap(), 2);
        let error = named_value("count", "three", &names).unwrap_err();
        assert_eq!(
            error.message(),
            "unknown count \"three\": expected one of \"one\", \"two\""
        );
    }
}
