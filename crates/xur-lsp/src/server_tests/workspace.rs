//! Several open files: which program each is analysed in, and what a
//! change in one does to the others.

use super::*;

const MATH: &str = "pub fn add(a: i64, b: i64) -> i64 { a + b }\n";
const MAIN: &str = "use ::math;\nfn main() { let n = math::add(1, 2); }\n";

fn math_and_main() -> Project {
    Project::new(&[("main.xur", MAIN), ("math.xur", MATH)])
}

#[tokio::test]
async fn editing_an_imported_file_keeps_the_importers_features() {
    let project = math_and_main();
    let mut server = TestServer::start().await;
    let main = server.open(&project.path("main.xur")).await;
    let math = server.open(&project.path("math.xur")).await;
    server
        .change(
            &math,
            2,
            "// a comment\npub fn add(a: i64, b: i64) -> i64 { a + b }\n",
        )
        .await;

    let location = server
        .definition(&main, position_of(MAIN, "add(1", 1))
        .await
        .expect("the importer still resolves");
    assert_eq!(location.uri, math);
    // The definition is where the edited text has it.
    assert_eq!(location.range.start.line, 1);
}

#[tokio::test]
async fn a_change_in_a_dependency_refreshes_the_importers_diagnostics() {
    let project = math_and_main();
    let mut server = TestServer::start().await;
    let main = server.open(&project.path("main.xur")).await;
    let math = server.open(&project.path("math.xur")).await;
    assert_eq!(server.messages(&main), [""; 0]);

    // The function the importer calls is gone.
    server.change(&math, 2, "pub fn sum() {}\n").await;
    server.listen(Duration::from_millis(600)).await;
    let messages = server.messages(&main);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].contains("add"), "{messages:?}");

    server.change(&math, 3, MATH).await;
    server.listen(Duration::from_millis(600)).await;
    assert_eq!(server.messages(&main), [""; 0]);
}

#[tokio::test]
async fn a_file_is_analysed_under_the_open_entry_that_reaches_it() {
    // `::` in sub/tool.xur is the entry's directory, where shared.xur is.
    let project = Project::new(&[
        (
            "app/start.xur",
            "use self::sub::tool;\nfn main() { tool::run(); }\n",
        ),
        ("app/shared.xur", "pub fn name() -> str { \"x\" }\n"),
        (
            "app/sub/tool.xur",
            "use ::shared;\npub fn run() { shared::name(); }\n",
        ),
    ]);
    let mut server = TestServer::start().await;
    let start = server.open(&project.path("app/start.xur")).await;
    let tool = server.open(&project.path("app/sub/tool.xur")).await;
    assert_eq!(server.messages(&start), [""; 0]);
    assert_eq!(server.messages(&tool), [""; 0]);
    let text = project.read("app/sub/tool.xur");
    let location = server
        .definition(&tool, position_of(&text, "name()", 1))
        .await
        .expect("resolved through the entry's root");
    assert_eq!(location.uri, project.uri("app/shared.xur"));
}

#[tokio::test]
async fn a_nested_file_alone_takes_the_directory_of_main_as_its_root() {
    let project = Project::new(&[
        ("main.xur", "fn main() {}\n"),
        ("shared.xur", "pub fn name() -> str { \"x\" }\n"),
        (
            "sub/deep/tool.xur",
            "use ::shared;\npub fn run() { shared::name(); }\n",
        ),
    ]);
    let mut server = TestServer::start().await;
    let tool = server.open(&project.path("sub/deep/tool.xur")).await;
    assert_eq!(server.messages(&tool), [""; 0]);
}

#[tokio::test]
async fn a_file_with_no_main_above_it_is_its_own_root() {
    let project = Project::new(&[
        ("lib/shared.xur", "pub fn name() -> str { \"x\" }\n"),
        (
            "lib/tool.xur",
            "use ::shared;\npub fn run() { shared::name(); }\n",
        ),
    ]);
    let mut server = TestServer::start().await;
    let tool = server.open(&project.path("lib/tool.xur")).await;
    assert_eq!(server.messages(&tool), [""; 0]);
}

#[tokio::test]
async fn closing_a_file_clears_its_diagnostics() {
    let project = Project::new(&[("main.xur", "fn main() { let n: i64 = \"one\"; }\n")]);
    let mut server = TestServer::start().await;
    let main = server.open(&project.path("main.xur")).await;
    assert_eq!(server.messages(&main).len(), 1);
    server.close(&main).await;
    assert_eq!(server.messages(&main), [""; 0]);
}

#[tokio::test]
async fn a_closed_dependency_is_read_from_disk_again() {
    let project = math_and_main();
    let mut server = TestServer::start().await;
    let main = server.open(&project.path("main.xur")).await;
    let math = server.open(&project.path("math.xur")).await;
    server.change(&math, 2, "pub fn sum() {}\n").await;
    server.listen(Duration::from_millis(600)).await;
    assert_eq!(server.messages(&main).len(), 1);
    // Closed without saving: the file on disk still has `add`.
    server.close(&math).await;
    assert_eq!(server.messages(&main), [""; 0]);
}

#[tokio::test]
async fn diagnostics_are_published_under_the_uri_the_editor_opened() {
    let text = "fn one() {}\nfn main() { one(); let n: i64 = \"one\"; }\n";
    let project = Project::new(&[("main.xur", text)]);
    let mut server = TestServer::start().await;
    // The same file, spelled with an escape an editor is free to use.
    let plain = project.uri("main.xur");
    let spelled = Url::parse(&plain.as_str().replace("main.xur", "m%61in.xur")).unwrap();
    assert_ne!(spelled, plain);
    server.open_as(&spelled, text).await;
    assert_eq!(server.publications, std::slice::from_ref(&spelled));
    assert_eq!(server.messages(&spelled).len(), 1);
    let location = server
        .definition(&spelled, position_of(text, "one();", 1))
        .await
        .expect("`one` is defined");
    assert_eq!(location.uri, spelled);
}

#[tokio::test]
async fn mistakes_found_when_lowering_are_diagnosed() {
    let text = "struct P { a: i64, b: i64 }\nfn unused() { let p = P { a: 1 }; }\nfn main() {}\n";
    let project = Project::new(&[("main.xur", text)]);
    let mut server = TestServer::start().await;
    let main = server.open(&project.path("main.xur")).await;
    assert_eq!(server.messages(&main), ["missing field(s) `b`"]);
}

#[tokio::test]
async fn a_change_is_analysed_without_a_request_after_a_pause() {
    let project = Project::new(&[("main.xur", "fn main() {}\n")]);
    let mut server = TestServer::start().await;
    let main = server.open(&project.path("main.xur")).await;
    // A burst of edits, as typing is: one analysis, of the last text.
    for (version, text) in [
        "fn main() { let n: i64 = \"a\"; }\n",
        "fn main() { let n: i64 = 1.5; }\n",
    ]
    .iter()
    .enumerate()
    {
        server.change(&main, version as i32 + 2, text).await;
    }
    let published_before = server.publications.len();
    server.listen(Duration::from_millis(600)).await;
    assert_eq!(server.publications.len(), published_before + 1);
    let messages = server.messages(&main);
    assert!(messages[0].contains("f64"), "{messages:?}");
}

#[test]
fn an_analysis_older_than_the_one_stored_is_dropped() {
    let project = Project::new(&[("main.xur", "fn main() {}\n")]);
    let main = project.uri("main.xur");
    let mut workspace = crate::workspace::Workspace::new();
    workspace.open(main.clone(), "fn main() { let n: i64 = \"old\"; }\n".into());
    let older = workspace.outdated().expect("an open file to analyse");
    workspace.change(&main, "fn main() {}\n".into());
    let newer = workspace.outdated().expect("a change to analyse");

    // The analyses finish in the other order.
    assert_eq!(workspace.store(newer.analyse()), []);
    assert_eq!(workspace.store(older.analyse()), []);
    let analysis = workspace.analysis_for(&main).unwrap();
    assert_eq!(analysis.diagnostics().len(), 0);
    assert_eq!(workspace.root_of(&main), Some(project.path("main.xur")));
}

#[test]
fn of_two_open_files_the_importer_is_the_root() {
    let project = math_and_main();
    let (main, math) = (project.uri("main.xur"), project.uri("math.xur"));
    let mut workspace = crate::workspace::Workspace::new();
    // Opened first, the imported file is a root until its importer opens.
    workspace.open(math.clone(), MATH.into());
    let analysed = workspace.outdated().unwrap().analyse();
    workspace.store(analysed);
    assert_eq!(workspace.root_of(&math), Some(project.path("math.xur")));
    workspace.open(main.clone(), MAIN.into());
    let analysed = workspace.outdated().unwrap().analyse();
    workspace.store(analysed);
    assert_eq!(workspace.root_of(&math), Some(project.path("main.xur")));
    // And is one again when the importer closes.
    workspace.close(&main);
    let analysed = workspace.outdated().unwrap().analyse();
    workspace.store(analysed);
    assert_eq!(workspace.root_of(&math), Some(project.path("math.xur")));
}
