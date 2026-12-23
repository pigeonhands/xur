//! The Xur language server, run by `xur lsp`.
//!
//! The open files are kept in a [`Workspace`], which decides the program
//! each is analysed in. Analysis runs off the async threads, a short pause
//! after the last edit; a request waits for the analysis of the text it
//! was sent against, so its positions mean what the editor meant.
//!
//! [`run`] serves one client over stdin and stdout, which is all the
//! `xur-lsp` binary does:
//!
//! ```no_run
//! fn main() -> anyhow::Result<()> {
//!     xur_lsp::run()
//! }
//! ```
//!
//! The modules a script may use are read from the same registry the
//! interpreter runs with: `xur-std`'s and, with the `stub` feature, the
//! `std::stub` modules of `xur-stub`.

mod completion;
mod diagnostics;
mod goto;
mod hover;
mod inlay;
mod locals;
mod signature_help;
mod state;
mod symbols;
mod use_completion;
mod use_nav;
mod util;
mod workspace;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, ClientSocket, LanguageServer, LspService, Server};

use completion::{completions, line_prefix};
use goto::definition_at;
use state::AnalysisState;
use workspace::Workspace;

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;

/// How long after an edit its analysis starts, unless another edit or a
/// request comes first: typing a word is one analysis, not one per key.
const EDIT_PAUSE: Duration = Duration::from_millis(150);

/// Serves one client over stdin and stdout, until it disconnects.
pub fn run() -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let stdin = tokio::io::stdin();
            let stdout = tokio::io::stdout();
            let (service, socket) = service();
            Server::new(stdin, stdout, socket).serve(service).await;
            Ok(())
        })
}

/// The server, and the socket it sends its notifications to the client on.
fn service() -> (LspService<Backend>, ClientSocket) {
    LspService::new(|client| Backend {
        shared: Arc::new(Shared {
            client,
            workspace: Mutex::new(Workspace::new()),
            analysing: tokio::sync::Mutex::new(()),
        }),
    })
}

struct Backend {
    shared: Arc<Shared>,
}

/// What the request handlers and the analyses started after an edit share.
struct Shared {
    client: Client,
    workspace: Mutex<Workspace>,
    /// Held while the analyses are brought up to date and their
    /// diagnostics published, so that happens for one revision at a time,
    /// in order.
    analysing: tokio::sync::Mutex<()>,
}

impl Shared {
    fn workspace(&self) -> MutexGuard<'_, Workspace> {
        // The workspace is left consistent by every method, whatever
        // panicked while the lock was held.
        self.workspace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Brings the analyses up to date with the open files and publishes
    /// the diagnostics that changed. Returns once they are current.
    async fn analyse(&self) {
        let _analysing = self.analysing.lock().await;
        loop {
            let Some(snapshot) = self.workspace().outdated() else {
                return;
            };
            let analysed = match tokio::task::spawn_blocking(|| snapshot.analyse()).await {
                Ok(analysed) => analysed,
                Err(error) => {
                    let message = format!("analysis failed: {error}");
                    self.client.log_message(MessageType::ERROR, message).await;
                    return;
                }
            };
            let changed = self.workspace().store(analysed);
            for (uri, diagnostics) in changed {
                self.client
                    .publish_diagnostics(uri, diagnostics, None)
                    .await;
            }
        }
    }

    /// The up-to-date analysis of the program the file `uri` is in.
    async fn analysis(&self, uri: &Url) -> Option<Arc<AnalysisState>> {
        self.analyse().await;
        self.workspace().analysis_for(uri)
    }
}

impl Backend {
    /// Completions for the member being typed after `expr.` at `position`,
    /// if that is what is being typed.
    async fn member_completions(
        &self,
        state: &AnalysisState,
        uri: &Url,
        position: Position,
    ) -> Option<Vec<CompletionItem>> {
        let file = state.file(uri)?;
        let offset = state.offset(uri, position)? - file.start;
        let text: &str = &file.src;
        let start = completion::member_start(text, offset)?;
        for patched in completion::member_placeholder_texts(text, start, offset) {
            let speculation = self.shared.workspace().analysis_with(uri, patched)?;
            let uri = uri.clone();
            let items = tokio::task::spawn_blocking(move || {
                let state = speculation.analyse()?;
                let file = state.file(&uri)?;
                completion::member_completions(&state, file.start + start)
            });
            if let Ok(Some(items)) = items.await {
                return Some(items);
            }
        }
        None
    }
}

impl Backend {
    /// Completions for the file-naming `use` path being typed at
    /// `position`, if that is what is being typed: the files and
    /// directories that can come next, then the public items of the
    /// module the path has reached.
    async fn use_completions(
        &self,
        state: &AnalysisState,
        uri: &Url,
        position: Position,
    ) -> Option<Vec<CompletionItem>> {
        let file = state.file(uri)?;
        let cursor = state.offset(uri, position)? - file.start;
        let file_use = use_completion::file_use_before(&file.src[..cursor])?;
        let mut items = use_completion::file_names(state, uri, &file_use);
        if let Some(text) = use_completion::text_importing_the_path(&file.src, &file_use, cursor) {
            let speculation = self.shared.workspace().analysis_with(uri, text)?;
            let uri = uri.clone();
            let module_items = tokio::task::spawn_blocking(move || {
                let state = speculation.analyse()?;
                let statement_start = state.file(&uri)?.start + file_use.statement_start;
                Some(use_completion::items_of_the_path(
                    &state,
                    &uri,
                    statement_start,
                    &file_use,
                ))
            });
            items.extend(module_items.await.ok().flatten().unwrap_or_default());
        }
        Some(items)
    }
}

#[tower_lsp::async_trait]
impl LanguageServer for Backend {
    async fn initialize(&self, _params: InitializeParams) -> Result<InitializeResult> {
        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::FULL,
                )),
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(vec![".".into(), ":".into()]),
                    ..Default::default()
                }),
                definition_provider: Some(OneOf::Left(true)),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                inlay_hint_provider: Some(OneOf::Left(true)),
                references_provider: Some(OneOf::Left(true)),
                document_symbol_provider: Some(OneOf::Left(true)),
                signature_help_provider: Some(SignatureHelpOptions {
                    trigger_characters: Some(vec!["(".into(), ",".into()]),
                    ..Default::default()
                }),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "xur".into(),
                version: Some(env!("CARGO_PKG_VERSION").into()),
            }),
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        self.shared
            .client
            .log_message(MessageType::INFO, "xur language server ready")
            .await;
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let document = params.text_document;
        self.shared.workspace().open(document.uri, document.text);
        self.shared.analyse().await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let Some(change) = params.content_changes.into_iter().next_back() else {
            return;
        };
        let revision = {
            let mut workspace = self.shared.workspace();
            workspace.change(&params.text_document.uri, change.text);
            workspace.revision()
        };
        let shared = Arc::clone(&self.shared);
        tokio::spawn(async move {
            tokio::time::sleep(EDIT_PAUSE).await;
            // A later edit starts its own; a request has done it already.
            if shared.workspace().revision() == revision {
                shared.analyse().await;
            }
        });
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        self.shared.workspace().saved(&params.text_document.uri);
        self.shared.analyse().await;
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        self.shared.workspace().close(&params.text_document.uri);
        self.shared.analyse().await;
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;
        let Some(state) = self.shared.analysis(uri).await else {
            return Ok(None);
        };
        let Some(offset) = state.offset(uri, position) else {
            return Ok(None);
        };
        let location = match use_nav::definition_at(&state, offset) {
            Some(on_use_path) => on_use_path,
            None => definition_at(&state, offset),
        };
        Ok(location.map(GotoDefinitionResponse::Scalar))
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;
        let Some(state) = self.shared.analysis(uri).await else {
            return Ok(None);
        };
        let Some(offset) = state.offset(uri, position) else {
            return Ok(None);
        };
        Ok(hover::hover_at(&state, offset).map(|(value, span)| Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }),
            range: Some(state.range(span)),
        }))
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let uri = &params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        let Some(state) = self.shared.analysis(uri).await else {
            return Ok(None);
        };
        let Some(offset) = state.offset(uri, position) else {
            return Ok(None);
        };
        Ok(goto::references(
            &state,
            offset,
            params.context.include_declaration,
        ))
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let uri = &params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        let Some(state) = self.shared.analysis(uri).await else {
            return Ok(None);
        };
        if let Some(items) = self.use_completions(&state, uri, position).await {
            return Ok(Some(CompletionResponse::Array(items)));
        }
        if let Some(items) = self.member_completions(&state, uri, position).await {
            return Ok(Some(CompletionResponse::Array(items)));
        }
        let offset = state.offset(uri, position);
        let prefix = state
            .file(uri)
            .zip(offset)
            .map(|(file, offset)| line_prefix(file, offset));
        let items = completions(&state, uri, prefix, offset);
        Ok(Some(CompletionResponse::Array(items)))
    }

    async fn inlay_hint(&self, params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        let uri = &params.text_document.uri;
        let Some(state) = self.shared.analysis(uri).await else {
            return Ok(None);
        };
        Ok(inlay::inlay_hints(&state, uri))
    }

    async fn document_symbol(
        &self,
        params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        let uri = &params.text_document.uri;
        let Some(state) = self.shared.analysis(uri).await else {
            return Ok(None);
        };
        Ok(symbols::document_symbols(&state, uri).map(DocumentSymbolResponse::Nested))
    }

    async fn signature_help(&self, params: SignatureHelpParams) -> Result<Option<SignatureHelp>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;
        let Some(state) = self.shared.analysis(uri).await else {
            return Ok(None);
        };
        let Some((file, offset)) = state.file(uri).zip(state.offset(uri, position)) else {
            return Ok(None);
        };
        let cursor = offset - file.start;
        let Some(call) = signature_help::call_site_before(&file.src[..cursor]) else {
            return Ok(None);
        };
        let callee_end = file.start + call.callee_end;
        let help = signature_help::signature_at(&state, callee_end, call.active_parameter);
        if help.is_some() {
            return Ok(help);
        }
        // An unfinished call may not parse: close it, as a statement if
        // that is not enough.
        for closing in [")", ");"] {
            let text = format!("{}{closing}{}", &file.src[..cursor], &file.src[cursor..]);
            let Some(speculation) = self.shared.workspace().analysis_with(uri, text) else {
                break;
            };
            let uri = uri.clone();
            let help = tokio::task::spawn_blocking(move || {
                let state = speculation.analyse()?;
                let callee_end = state.file(&uri)?.start + call.callee_end;
                signature_help::signature_at(&state, callee_end, call.active_parameter)
            });
            if let Ok(Some(help)) = help.await {
                return Ok(Some(help));
            }
        }
        Ok(None)
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod man_pages;
#[cfg(test)]
mod server_tests;
#[cfg(test)]
mod tests;
