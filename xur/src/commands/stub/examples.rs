//! The example scripts that come with the stub: `xur stub examples`, and
//! `xur stub launch --example`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};

/// A script for the stub to run.
struct Example {
    name: String,
    /// The `.xur` file, or for a directory its `main.xur`.
    script: PathBuf,
}

/// Prints the name of each example and what it says it is.
pub(super) fn print() -> Result<()> {
    let directory = directory()?;
    let examples = examples_in(&directory)?;
    let width = examples.iter().map(|example| example.name.len()).max();
    for Example { name, script } in &examples {
        let summary = summary(&std::fs::read_to_string(script)?);
        println!("{name:width$}  {summary}", width = width.unwrap_or(0));
    }
    eprintln!("\nin {}", directory.display());
    Ok(())
}

/// The script of the example `name`.
pub(super) fn script(name: &str) -> Result<PathBuf> {
    let examples = examples_in(&directory()?)?;
    let names: Vec<_> = examples
        .iter()
        .map(|example| example.name.clone())
        .collect();
    examples
        .into_iter()
        .find(|example| example.name == name)
        .map(|example| example.script)
        .ok_or_else(|| anyhow!("no example `{name}`; there are: {}", names.join(", ")))
}

/// Where the examples are: installed with `xur`, beside it (the Windows
/// download), or in the source tree it was built in.
fn directory() -> Result<PathBuf> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let beside = executable.parent().context("xur has no directory")?;
    let places = [
        beside.join("../share/xur/example"),
        beside.join("example"),
        beside.join("../../xur-stub/example"),
    ];
    for place in &places {
        if place.join("hello.xur").is_file() {
            return Ok(place.canonicalize()?);
        }
    }
    let looked: Vec<_> = places
        .iter()
        .map(|place| format!("  {}", place.display()))
        .collect();
    bail!(
        "the examples are not installed; looked in:\n{}",
        looked.join("\n")
    )
}

/// The examples in `directory`, by name: its scripts, and its directories
/// that have a `main.xur`.
fn examples_in(directory: &Path) -> Result<Vec<Example>> {
    let entries =
        std::fs::read_dir(directory).with_context(|| format!("reading {}", directory.display()))?;
    let mut examples: Vec<_> = entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let script = if path.is_dir() {
                path.join("main.xur")
            } else {
                path.clone()
            };
            let is_script = script.extension().is_some_and(|end| end == "xur") && script.is_file();
            is_script.then(|| Example {
                name: path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into(),
                script,
            })
        })
        .collect();
    examples.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(examples)
}

/// The first sentence of the comment `source` starts with.
fn summary(source: &str) -> String {
    let lines: Vec<_> = source
        .lines()
        .map_while(|line| line.strip_prefix("//"))
        .map(str::trim)
        .take_while(|line| !line.is_empty())
        .collect();
    let text = lines.join(" ");
    let end = text.find(". ").or(text.strip_suffix('.').map(str::len));
    text[..end.unwrap_or(text.len())].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_example_is_summed_up_by_its_first_sentence() {
        assert_eq!(
            summary("// A mod for\n// a game (.NET 9). More.\n\nfn f() {}"),
            "A mod for a game (.NET 9)"
        );
        assert_eq!(summary("// One line.\n//\n// Usage"), "One line");
        assert_eq!(summary("fn f() {}"), "");
    }

    #[test]
    fn every_example_of_the_source_tree_says_what_it_is() {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../xur-stub/example");
        let examples = examples_in(&directory).unwrap();
        assert!(examples.iter().any(|example| example.name == "sts2"));
        assert!(examples.iter().any(|example| example.name == "hello"));
        for Example { name, script } in examples {
            let summary = summary(&std::fs::read_to_string(script).unwrap());
            assert!(!summary.is_empty(), "{name}");
        }
    }
}
