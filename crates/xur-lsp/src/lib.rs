//! The Xur language server, run by `xur lsp`.

mod completion;
mod diagnostics;
mod goto;
mod hover;
mod inlay;
mod state;
mod util;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, LanguageServer, LspService, Server};

use xur_resolve::{ParseCache, Program};
use xur_span::OverlayFileLoader;

use completion::{completions, line_prefix};
use diagnostics::group_diagnostics;
use goto::definition_at;
use state::AnalysisState;
use util::*;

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
fn service() -> (LspService<Backend>, tower_lsp::ClientSocket) {
    LspService::new(|client| Backend {
        client,
        documents: Mutex::new(HashMap::new()),
        state: Mutex::new(None),
    })
}

struct Backend {
    client: Client,
    documents: Mutex<HashMap<Url, String>>,
    state: Mutex<Option<AnalysisState>>,
}

impl Backend {
    async fn recompile(&self, changed_uri: &Url) {
        let root = self.find_root(changed_uri);
        let Some(root) = root else { return };

        let overrides: HashMap<PathBuf, String> = {
            let docs = self.documents.lock().unwrap();
            docs.iter()
                .filter_map(|(uri, src)| Some((uri_to_path(uri)?, src.clone())))
                .collect()
        };

        match load(&root, overrides) {
            Ok((program, mut diags, registry)) => {
                let mut state = AnalysisState::new(program, registry);
                diags.extend(state.type_diagnostics());
                let grouped = group_diagnostics(&state.program.krate.source_map, &diags);
                let mut new_uris = HashSet::new();

                for (uri, file_diags) in &grouped {
                    new_uris.insert(uri.clone());
                    self.client
                        .publish_diagnostics(uri.clone(), file_diags.clone(), None)
                        .await;
                }

                let prev = self.state.lock().unwrap().take();
                if let Some(prev) = prev {
                    for uri in &prev.diagnosed_uris {
                        if !new_uris.contains(uri) {
                            self.client
                                .publish_diagnostics(uri.clone(), Vec::new(), None)
                                .await;
                        }
                    }
                }

                state.diagnosed_uris = new_uris;
                *self.state.lock().unwrap() = Some(state);
            }
            Err(e) => {
                let diag = Diagnostic {
                    message: format!("failed to load: {e}"),
                    severity: Some(DiagnosticSeverity::ERROR),
                    ..Default::default()
                };
                self.client
                    .publish_diagnostics(changed_uri.clone(), vec![diag], None)
                    .await;
            }
        }
    }

    fn find_root(&self, changed_uri: &Url) -> Option<PathBuf> {
        uri_to_path(changed_uri)
    }

    /// An analysis of the open files with `uri` reading `text` instead.
    fn analyze_with(&self, uri: &Url, text: String) -> Option<AnalysisState> {
        let root = self.find_root(uri)?;
        let mut overrides: HashMap<PathBuf, String> = {
            let docs = self.documents.lock().unwrap();
            docs.iter()
                .filter_map(|(uri, src)| Some((uri_to_path(uri)?, src.clone())))
                .collect()
        };
        overrides.insert(uri_to_path(uri)?, text);
        let (program, _, registry) = load(&root, overrides).ok()?;
        Some(AnalysisState::new(program, registry))
    }

    /// Completions for the member being typed after `expr.` at `pos`, if
    /// that is what is being typed.
    fn member_completions(&self, uri: &Url, pos: Position) -> Option<Vec<CompletionItem>> {
        let src = self.documents.lock().unwrap().get(uri)?.clone();
        let offset = text_offset(&src, pos)?;
        completion::complete_member(&src, offset, uri, |text| self.analyze_with(uri, text))
    }
}

/// Loads and resolves the program rooted at `root`, reading the files in
/// `overrides` from there rather than from disk.
fn load(
    root: &std::path::Path,
    overrides: HashMap<PathBuf, String>,
) -> std::io::Result<(Program, Vec<xur_errors::Diag>, Arc<xur_runtime::Registry>)> {
    let loader = Box::new(OverlayFileLoader::new(overrides));
    let registry = Arc::new(crate::state::registry());
    let natives = Box::new(Arc::clone(&registry));
    // The prelude is the same on every reload: parse it once.
    static PARSED_PRELUDE: LazyLock<ParseCache> = LazyLock::new(ParseCache::new);
    let (program, diags) = Program::load_with_cache(
        root,
        loader,
        natives,
        Some(xur_std::PRELUDE),
        &PARSED_PRELUDE,
    )?;
    Ok((program, diags, registry))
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
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "xur".into(),
                version: Some(env!("CARGO_PKG_VERSION").into()),
            }),
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        self.client
            .log_message(MessageType::INFO, "xur language server ready")
            .await;
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let uri = params.text_document.uri.clone();
        self.documents
            .lock()
            .unwrap()
            .insert(uri.clone(), params.text_document.text);
        self.recompile(&uri).await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri.clone();
        if let Some(change) = params.content_changes.into_iter().last() {
            self.documents
                .lock()
                .unwrap()
                .insert(uri.clone(), change.text);
        }
        self.recompile(&uri).await;
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        self.recompile(&params.text_document.uri).await;
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        self.documents
            .lock()
            .unwrap()
            .remove(&params.text_document.uri);
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let state = self.state.lock().unwrap();
        let Some(state) = state.as_ref() else {
            return Ok(None);
        };
        let program = &state.program;
        let sm = &program.krate.source_map;

        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;

        let Some(offset) = uri_position_to_offset(sm, uri, pos) else {
            return Ok(None);
        };
        Ok(definition_at(program, offset).map(GotoDefinitionResponse::Scalar))
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let state = self.state.lock().unwrap();
        let Some(state) = state.as_ref() else {
            return Ok(None);
        };
        let sm = &state.program.krate.source_map;
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let Some(offset) = uri_position_to_offset(sm, uri, pos) else {
            return Ok(None);
        };
        Ok(hover::hover_at(state, offset).map(|(value, span)| Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }),
            range: Some(span_to_range(sm, span).1),
        }))
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let state = self.state.lock().unwrap();
        let Some(state) = state.as_ref() else {
            return Ok(None);
        };
        let program = &state.program;
        let sm = &program.krate.source_map;

        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;

        let Some(offset) = uri_position_to_offset(sm, uri, pos) else {
            return Ok(None);
        };
        Ok(goto::references(
            program,
            offset,
            params.context.include_declaration,
        ))
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;
        if let Some(items) = self.member_completions(uri, pos) {
            return Ok(Some(CompletionResponse::Array(items)));
        }

        let state = self.state.lock().unwrap();
        let Some(state) = state.as_ref() else {
            return Ok(None);
        };
        let program = &state.program;

        let prefix = {
            let docs = self.documents.lock().unwrap();
            docs.get(uri).and_then(|src| line_prefix(src, pos))
        };

        let items = completions(program, uri, prefix.as_deref());
        Ok(Some(CompletionResponse::Array(items)))
    }

    async fn inlay_hint(&self, params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        let state = self.state.lock().unwrap();
        let Some(state) = state.as_ref() else {
            return Ok(None);
        };
        Ok(inlay::inlay_hints(state, &params.text_document.uri))
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod server_tests;
#[cfg(test)]
mod tests;
