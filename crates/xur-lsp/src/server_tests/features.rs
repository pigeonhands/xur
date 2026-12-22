//! Completion in expressions, references, document symbols and signature
//! help.

use super::*;

/// A server with `text` open as main.xur, the only file of its project.
async fn open(text: &str) -> (Project, TestServer, Url) {
    let project = Project::new(&[("main.xur", text)]);
    let mut server = TestServer::start().await;
    let main = server.open(&project.path("main.xur")).await;
    (project, server, main)
}

#[tokio::test]
async fn a_path_inside_an_expression_is_completed() {
    let text = "fn show(text: str) {}\nfn main() {\n    show(std::path::\n}\n";
    let (_project, mut server, main) = open(text).await;
    let position = position_of(text, "std::path::", "std::path::".len() as u32);
    let labels = server.completion_labels(&main, position).await;
    assert!(labels.contains(&"join".to_owned()), "{labels:?}");
    assert!(!labels.contains(&"while".to_owned()), "{labels:?}");

    // And with the start of the name typed.
    let text = "fn main() {\n    let parts = [std::path::jo];\n}\n";
    server.change(&main, 2, text).await;
    let position = position_of(text, "jo]", 2);
    let labels = server.completion_labels(&main, position).await;
    assert!(labels.contains(&"join".to_owned()), "{labels:?}");
    assert!(!labels.contains(&"while".to_owned()), "{labels:?}");
}

#[tokio::test]
async fn parameters_and_locals_in_scope_are_completed() {
    let text = "\
fn area(width: i64, scale: f64) -> i64 {
    let height = 2;
    for step in 0..3 {
        let inner = step;
        st
    }
    let later = |factor: i64| fa;
    he
}
fn other() { let elsewhere = 1; }
";
    let (_project, mut server, main) = open(text).await;

    let in_loop = server
        .completion_labels(&main, position_of(text, "        st\n", 10))
        .await;
    for name in ["width", "scale", "height", "step", "inner", "area"] {
        assert!(in_loop.contains(&name.to_owned()), "{name} in {in_loop:?}");
    }
    for name in ["later", "factor", "elsewhere"] {
        assert!(!in_loop.contains(&name.to_owned()), "{name} in {in_loop:?}");
    }

    // After the loop its bindings are gone.
    let after_loop = server
        .completion_labels(&main, position_of(text, "    he\n", 6))
        .await;
    for name in ["width", "height", "later"] {
        assert!(
            after_loop.contains(&name.to_owned()),
            "{name} in {after_loop:?}"
        );
    }
    for name in ["step", "inner", "factor"] {
        assert!(
            !after_loop.contains(&name.to_owned()),
            "{name} in {after_loop:?}"
        );
    }

    // A closure's parameters are in scope in its body.
    let in_closure = server
        .completion_labels(&main, position_of(text, "fa;", 2))
        .await;
    assert!(in_closure.contains(&"factor".to_owned()), "{in_closure:?}");
}

async fn references(
    server: &mut TestServer,
    uri: &Url,
    position: Position,
    include_declaration: bool,
) -> Vec<Range> {
    let locations = server
        .request::<request::References>(ReferenceParams {
            text_document_position: at(uri, position),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: ReferenceContext {
                include_declaration,
            },
        })
        .await
        .unwrap_or_default();
    locations
        .into_iter()
        .map(|location| location.range)
        .collect()
}

#[tokio::test]
async fn references_leave_the_declaration_out_unless_asked() {
    let text =
        "fn twice(n: i64) -> i64 { n + n }\nfn main() { let count = 1; twice(count); twice(2); }\n";
    let (_project, mut server, main) = open(text).await;
    let line = |ranges: &[Range]| -> Vec<(u32, u32)> {
        let mut starts: Vec<_> = ranges
            .iter()
            .map(|range| (range.start.line, range.start.character))
            .collect();
        starts.sort();
        starts
    };

    // A local: its two uses, and its binding only when asked for.
    let on_local = position_of(text, "n + n", 0);
    let uses = references(&mut server, &main, on_local, false).await;
    assert_eq!(line(&uses), [(0, 26), (0, 30)]);
    let all = references(&mut server, &main, on_local, true).await;
    assert_eq!(line(&all), [(0, 9), (0, 26), (0, 30)]);

    // A function: its calls, and its name only when asked for.
    let on_call = position_of(text, "twice(count)", 1);
    let uses = references(&mut server, &main, on_call, false).await;
    assert_eq!(line(&uses), [(1, 27), (1, 41)]);
    let all = references(&mut server, &main, on_call, true).await;
    assert_eq!(line(&all), [(0, 3), (1, 27), (1, 41)]);
}

#[tokio::test]
async fn document_symbols_outline_the_file() {
    let text = "\
const LIMIT: i64 = 3;
struct Point { x: i64, y: i64 }
enum Shape { Dot, Line(Point, Point) }
impl Point {
    fn origin() -> Point { Point { x: 0, y: 0 } }
}
fn main() {}
";
    let (_project, mut server, main) = open(text).await;
    let response = server
        .request::<request::DocumentSymbolRequest>(DocumentSymbolParams {
            text_document: TextDocumentIdentifier::new(main),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .await;
    let Some(DocumentSymbolResponse::Nested(symbols)) = response else {
        panic!("{response:?}")
    };
    let outline: Vec<(String, SymbolKind, Vec<String>)> = symbols
        .iter()
        .map(|symbol| {
            let children = symbol.children.iter().flatten();
            let children = children.map(|child| child.name.clone()).collect();
            (symbol.name.clone(), symbol.kind, children)
        })
        .collect();
    let names = |names: &[&str]| {
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        outline,
        [
            ("LIMIT".to_owned(), SymbolKind::CONSTANT, names(&[])),
            ("Point".to_owned(), SymbolKind::STRUCT, names(&["x", "y"])),
            (
                "Shape".to_owned(),
                SymbolKind::ENUM,
                names(&["Dot", "Line"])
            ),
            (
                "impl Point".to_owned(),
                SymbolKind::OBJECT,
                names(&["origin"])
            ),
            ("main".to_owned(), SymbolKind::FUNCTION, names(&[])),
        ]
    );
    // A symbol selects its name and spans its item.
    assert_eq!(text_in(text, symbols[1].selection_range), "Point");
    assert_eq!(
        text_in(text, symbols[1].range),
        "struct Point { x: i64, y: i64 }"
    );
}

async fn signature(
    server: &mut TestServer,
    uri: &Url,
    position: Position,
) -> Option<(String, Vec<String>, u32)> {
    let help = server
        .request::<request::SignatureHelpRequest>(SignatureHelpParams {
            context: None,
            text_document_position_params: at(uri, position),
            work_done_progress_params: Default::default(),
        })
        .await?;
    let signature = help.signatures.into_iter().next()?;
    let parameters = signature.parameters.unwrap_or_default().into_iter();
    let parameters = parameters
        .map(|parameter| match parameter.label {
            ParameterLabel::Simple(label) => label,
            ParameterLabel::LabelOffsets(_) => panic!("parameters are labelled by text"),
        })
        .collect();
    Some((signature.label, parameters, help.active_parameter?))
}

#[tokio::test]
async fn signature_help_shows_the_call_being_written() {
    let text = "\
fn add(first: i64, second: i64) -> i64 { first + second }
fn main() {
    add(1, add(2, 3));
    \"a,b\".split(\",\");
}
";
    let (_project, mut server, main) = open(text).await;
    let add = (
        "fn add(first: i64, second: i64) -> i64".to_owned(),
        vec!["first: i64".to_owned(), "second: i64".to_owned()],
    );

    let first = signature(&mut server, &main, position_of(text, "add(1", 4)).await;
    assert_eq!(first, Some((add.0.clone(), add.1.clone(), 0)));
    // In the inner call, its second argument; after it, the outer's.
    let inner = signature(&mut server, &main, position_of(text, "3));", 0)).await;
    assert_eq!(inner, Some((add.0.clone(), add.1.clone(), 1)));
    let outer = signature(&mut server, &main, position_of(text, "3));", 2)).await;
    assert_eq!(outer, Some((add.0.clone(), add.1.clone(), 1)));

    let method = signature(&mut server, &main, position_of(text, "split(", 6)).await;
    let (label, parameters, active) = method.expect("a method's signature");
    assert!(label.starts_with("fn str.split("), "{label}");
    assert_eq!((parameters.len(), active), (1, 0));

    // Outside any call there is nothing to show.
    assert_eq!(
        signature(&mut server, &main, position_of(text, "fn main", 0)).await,
        None
    );
}

#[tokio::test]
async fn signature_help_works_while_the_call_is_unfinished() {
    let text =
        "fn add(first: i64, second: i64) -> i64 { first + second }\nfn main() {\n    add(1, \n}\n";
    let (_project, mut server, main) = open(text).await;
    let help = signature(&mut server, &main, position_of(text, "add(1, ", 7)).await;
    let (label, _, active) = help.expect("the signature of the call being typed");
    assert_eq!(label, "fn add(first: i64, second: i64) -> i64");
    assert_eq!(active, 1);
}
