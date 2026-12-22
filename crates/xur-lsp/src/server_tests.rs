//! The server driven as an editor drives it: JSON-RPC requests and
//! notifications in, responses and published diagnostics out, over files in
//! a temporary directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use futures_util::{FutureExt, StreamExt};
use serde_json::Value;
use tower_lsp::jsonrpc::Request;
use tower_lsp::lsp_types::*;
use tower_lsp::{ClientSocket, LspService};
use tower_service::Service;

use crate::Backend;

mod features;
mod positions;
mod use_imports;
mod workspace;

/// A directory of script files that is removed when the test ends.
pub struct Project {
    directory: PathBuf,
}

impl Project {
    /// A new directory holding `files`, given as paths relative to it.
    pub fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let directory = std::env::temp_dir().join(format!(
            "xur-lsp-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let project = Self { directory };
        for (name, text) in files {
            project.write(name, text);
        }
        project
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    pub fn uri(&self, name: &str) -> Url {
        Url::from_file_path(self.path(name)).unwrap()
    }

    pub fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// A running server and what it has published so far.
pub struct TestServer {
    service: LspService<Backend>,
    socket: ClientSocket,
    next_id: i64,
    /// The diagnostics last published for each file.
    pub diagnostics: HashMap<Url, Vec<Diagnostic>>,
    /// Every file diagnostics were published for, in order, repeats
    /// included.
    pub publications: Vec<Url>,
}

impl TestServer {
    /// A server that has been initialized.
    pub async fn start() -> Self {
        let (service, socket) = crate::service();
        let mut server = Self {
            service,
            socket,
            next_id: 0,
            diagnostics: HashMap::new(),
            publications: Vec::new(),
        };
        server
            .request::<request::Initialize>(InitializeParams::default())
            .await;
        server
            .notify::<notification::Initialized>(InitializedParams {})
            .await;
        server
    }

    /// Records one message the server sent to the client.
    fn record(&mut self, message: Request) {
        if message.method() != "textDocument/publishDiagnostics" {
            return;
        }
        let params: PublishDiagnosticsParams =
            serde_json::from_value(message.params().cloned().unwrap()).unwrap();
        self.publications.push(params.uri.clone());
        self.diagnostics.insert(params.uri, params.diagnostics);
    }

    /// Sends `message` and returns the response, recording what the server
    /// publishes while it handles it.
    async fn call(&mut self, message: Request) -> Option<Value> {
        let call = self.service.call(message);
        tokio::pin!(call);
        let response = loop {
            tokio::select! {
                response = &mut call => break response.unwrap(),
                Some(sent) = self.socket.next() => self.record(sent),
            }
        };
        while let Some(Some(sent)) = self.socket.next().now_or_never() {
            self.record(sent);
        }
        response.map(|response| response.into_parts().1.unwrap())
    }

    pub async fn request<R: request::Request>(&mut self, params: R::Params) -> R::Result {
        self.next_id += 1;
        let message = Request::build(R::METHOD)
            .params(serde_json::to_value(params).unwrap())
            .id(self.next_id)
            .finish();
        let result = self.call(message).await.expect("a request is answered");
        serde_json::from_value(result).unwrap()
    }

    pub async fn notify<N: notification::Notification>(&mut self, params: N::Params) {
        let message = Request::build(N::METHOD)
            .params(serde_json::to_value(params).unwrap())
            .finish();
        self.call(message).await;
    }

    /// Records what the server publishes on its own during `duration`.
    pub async fn listen(&mut self, duration: Duration) {
        let sleep = tokio::time::sleep(duration);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = &mut sleep => break,
                Some(sent) = self.socket.next() => self.record(sent),
            }
        }
    }

    /// Opens the file at `path` with the text it has on disk.
    pub async fn open(&mut self, path: &Path) -> Url {
        let uri = Url::from_file_path(path).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        self.open_as(&uri, &text).await;
        uri
    }

    /// Opens `uri` with `text`, whatever is on disk.
    pub async fn open_as(&mut self, uri: &Url, text: &str) {
        self.notify::<notification::DidOpenTextDocument>(DidOpenTextDocumentParams {
            text_document: TextDocumentItem::new(uri.clone(), "xur".into(), 1, text.into()),
        })
        .await;
    }

    /// Replaces the text of the open file `uri`.
    pub async fn change(&mut self, uri: &Url, version: i32, text: &str) {
        self.notify::<notification::DidChangeTextDocument>(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier::new(uri.clone(), version),
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: text.into(),
            }],
        })
        .await;
    }

    pub async fn close(&mut self, uri: &Url) {
        self.notify::<notification::DidCloseTextDocument>(DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier::new(uri.clone()),
        })
        .await;
    }

    /// The messages of the diagnostics `uri` has now.
    pub fn messages(&self, uri: &Url) -> Vec<String> {
        self.diagnostics
            .get(uri)
            .map(|diagnostics| diagnostics.iter().map(|d| d.message.clone()).collect())
            .unwrap_or_default()
    }

    /// The labels offered when completing at `position` of `uri`.
    pub async fn completion_labels(&mut self, uri: &Url, position: Position) -> Vec<String> {
        let response = self
            .request::<request::Completion>(CompletionParams {
                text_document_position: at(uri, position),
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
                context: None,
            })
            .await;
        match response {
            Some(CompletionResponse::Array(items)) => {
                items.into_iter().map(|item| item.label).collect()
            }
            Some(CompletionResponse::List(list)) => {
                list.items.into_iter().map(|item| item.label).collect()
            }
            None => Vec::new(),
        }
    }

    /// Where go-to-definition at `position` of `uri` leads.
    pub async fn definition(&mut self, uri: &Url, position: Position) -> Option<Location> {
        let response = self
            .request::<request::GotoDefinition>(GotoDefinitionParams {
                text_document_position_params: at(uri, position),
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .await;
        match response? {
            GotoDefinitionResponse::Scalar(location) => Some(location),
            GotoDefinitionResponse::Array(locations) => locations.into_iter().next(),
            GotoDefinitionResponse::Link(_) => panic!("the server answers with locations"),
        }
    }

    /// The Markdown shown when hovering at `position` of `uri`, and the
    /// range it is about.
    pub async fn hover(&mut self, uri: &Url, position: Position) -> Option<(String, Range)> {
        let hover = self
            .request::<request::HoverRequest>(HoverParams {
                text_document_position_params: at(uri, position),
                work_done_progress_params: Default::default(),
            })
            .await?;
        let HoverContents::Markup(markup) = hover.contents else {
            panic!("the server answers with Markdown")
        };
        Some((markup.value, hover.range.unwrap()))
    }
}

pub fn at(uri: &Url, position: Position) -> TextDocumentPositionParams {
    TextDocumentPositionParams::new(TextDocumentIdentifier::new(uri.clone()), position)
}

/// The position of the first `needle` in `text`, plus `characters_in`
/// UTF-16 code units, as an editor counts it.
pub fn position_of(text: &str, needle: &str, characters_in: u32) -> Position {
    let offset = text
        .find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not in the text"));
    let before = &text[..offset];
    let line = before.matches('\n').count() as u32;
    let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
    let character = before[line_start..].encode_utf16().count() as u32;
    Position::new(line, character + characters_in)
}

/// The text `range` covers in `text`, with columns in UTF-16 code units.
pub fn text_in(text: &str, range: Range) -> String {
    let offset = |position: Position| {
        let line_start: usize = text
            .split_inclusive('\n')
            .take(position.line as usize)
            .map(str::len)
            .sum();
        let mut units = position.character as usize;
        let mut in_line = 0;
        for ch in text[line_start..].chars() {
            if units == 0 {
                break;
            }
            units -= ch.len_utf16();
            in_line += ch.len_utf8();
        }
        line_start + in_line
    };
    text[offset(range.start)..offset(range.end)].to_owned()
}
