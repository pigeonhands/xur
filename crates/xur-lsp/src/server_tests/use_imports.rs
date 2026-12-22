//! `use` paths that name script files: navigation on each segment and
//! completion of the next one.

use super::*;

const HTTP: &str =
    "pub fn get() -> str { \"body\" }\npub struct Reply { code: i64 }\nfn hidden() {}\n";
const MAIN: &str = "\
use ::net::http::get;
use self::math as m;
fn main() { get(); m::add(1, 2); }
";

fn project() -> Project {
    Project::new(&[
        ("main.xur", MAIN),
        (
            "math.xur",
            "pub fn add(a: i64, b: i64) -> i64 { a + b }\nfn secret() {}\n",
        ),
        ("net/http.xur", HTTP),
        ("net/notes.txt", "not a script"),
        ("tools/lib.xur", "pub fn tool() {}\n"),
        (
            "tools/extra.xur",
            "use super::math;\npub fn extra() { math::add(1, 2); }\n",
        ),
    ])
}

#[tokio::test]
async fn definition_on_a_use_path_goes_by_segment() {
    let project = project();
    let mut server = TestServer::start().await;
    let main = server.open(&project.path("main.xur")).await;

    // A directory names nothing to go to.
    let on_directory = position_of(MAIN, "net::http", 1);
    assert_eq!(server.definition(&main, on_directory).await, None);

    // The file segment opens the file.
    let on_file = position_of(MAIN, "http::get", 1);
    let location = server.definition(&main, on_file).await.expect("the file");
    assert_eq!(location.uri, project.uri("net/http.xur"));
    assert_eq!(location.range, Range::default());

    // An item segment goes to the item.
    let on_item = position_of(MAIN, "get;", 1);
    let location = server.definition(&main, on_item).await.expect("the item");
    assert_eq!(location.uri, project.uri("net/http.xur"));
    assert_eq!(text_in(HTTP, location.range), "get");

    // `self::math as m`: the file from its segment and from the new name.
    for needle in ["math as", "m;"] {
        let position = position_of(MAIN, needle, 0);
        let location = server.definition(&main, position).await.expect(needle);
        assert_eq!(location.uri, project.uri("math.xur"), "{needle}");
    }
}

#[tokio::test]
async fn hover_on_a_use_path_describes_the_segment() {
    let project = project();
    let mut server = TestServer::start().await;
    let main = server.open(&project.path("main.xur")).await;
    let (text, range) = server
        .hover(&main, position_of(MAIN, "get;", 1))
        .await
        .expect("a hover");
    assert!(text.contains("get() -> str"), "{text}");
    assert_eq!(text_in(MAIN, range), "get");
    assert_eq!(
        server.hover(&main, position_of(MAIN, "net::http", 1)).await,
        None
    );
}

/// The labels completion offers at the end of `line`, typed as the first
/// line of main.xur.
async fn complete_line(line: &str) -> Vec<String> {
    let project = project();
    let mut server = TestServer::start().await;
    let main = project.uri("main.xur");
    let text = format!("{line}\nfn main() {{}}\n");
    server.open_as(&main, &text).await;
    let position = Position::new(0, line.encode_utf16().count() as u32);
    server.completion_labels(&main, position).await
}

#[tokio::test]
async fn completion_after_a_base_offers_files_and_directories() {
    assert_eq!(
        complete_line("use ::").await,
        ["main", "math", "net", "tools"]
    );
    assert_eq!(
        complete_line("use self::ma").await,
        ["main", "math", "net", "tools"]
    );
    // Only scripts and directories.
    assert_eq!(complete_line("use ::net::").await, ["http"]);
    assert_eq!(complete_line("pub use ::{math, net::").await, ["http"]);
}

#[tokio::test]
async fn completion_after_a_file_offers_its_public_items() {
    assert_eq!(complete_line("use ::net::http::").await, ["Reply", "get"]);
    assert_eq!(complete_line("use ::math::{a").await, ["add"]);
    // A directory with a `lib.xur`: its files, then its module's items.
    assert_eq!(
        complete_line("use ::tools::").await,
        ["extra", "lib", "tool"]
    );
}

#[tokio::test]
async fn completion_after_super_starts_above_the_file() {
    let project = project();
    let mut server = TestServer::start().await;
    let main = server.open(&project.path("main.xur")).await;
    assert_eq!(server.messages(&main), [""; 0]);
    let extra = project.uri("tools/extra.xur");
    let text = "use super::\npub fn extra() {}\n";
    server.open_as(&extra, text).await;
    let labels = server.completion_labels(&extra, Position::new(0, 11)).await;
    assert_eq!(labels, ["main", "math", "net", "tools"]);
}

#[tokio::test]
async fn a_scope_path_in_a_use_completes_as_before() {
    let labels = complete_line("use std::io::").await;
    assert!(labels.contains(&"println".to_owned()), "{labels:?}");
}

#[tokio::test]
async fn a_dot_after_a_module_offers_its_public_items() {
    let project = project();
    let mut server = TestServer::start().await;
    let main = project.uri("main.xur");
    let text = "use ::math;\nfn main() { math. }\n";
    server.open_as(&main, text).await;
    let labels = server
        .completion_labels(&main, position_of(text, "math. ", 5))
        .await;
    assert_eq!(labels, ["add"]);
}
