//! Positions on lines with characters outside ASCII: an editor counts a
//! column in UTF-16 code units, the compiler a byte offset.

use super::*;

/// `é` takes two bytes and one UTF-16 unit; `𝒳` four bytes and two units.
const ACCENTS: &str = "\
fn target() -> i64 { 1 }
fn main() {
    let s = \"é𝒳é\"; let n = target();
    let after = \"𝒳\"; std::io::println(s);
}
";

#[tokio::test]
async fn completion_after_non_ascii_text_reads_the_right_prefix() {
    let project = Project::new(&[("main.xur", ACCENTS)]);
    let mut server = TestServer::start().await;
    let uri = server.open(&project.path("main.xur")).await;
    // Just after `std::io::`: a column that is no byte offset of the line.
    let position = position_of(ACCENTS, "std::io::println", "std::io::".len() as u32);
    let labels = server.completion_labels(&uri, position).await;
    assert!(labels.contains(&"println".to_owned()), "{labels:?}");
    assert!(!labels.contains(&"fn".to_owned()), "{labels:?}");
}

#[tokio::test]
async fn definition_and_hover_count_columns_in_utf16() {
    let project = Project::new(&[("main.xur", ACCENTS)]);
    let mut server = TestServer::start().await;
    let uri = server.open(&project.path("main.xur")).await;

    let position = position_of(ACCENTS, "target();", 2);
    let location = server
        .definition(&uri, position)
        .await
        .expect("a definition");
    assert_eq!(text_in(ACCENTS, location.range), "target");

    let (_, range) = server.hover(&uri, position).await.expect("a hover");
    assert_eq!(text_in(ACCENTS, range), "target");
}

#[tokio::test]
async fn diagnostics_are_placed_in_utf16_columns() {
    let text = "fn main() {\n    let s = \"𝒳𝒳\"; let n: i64 = \"one\";\n}\n";
    let project = Project::new(&[("main.xur", text)]);
    let mut server = TestServer::start().await;
    let uri = server.open(&project.path("main.xur")).await;
    let diagnostics = &server.diagnostics[&uri];
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(text_in(text, diagnostics[0].range), "\"one\"");
}
