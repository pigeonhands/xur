//! The Xur language server, run by `xur lsp`.

mod completion;
mod diagnostics;
mod goto;
mod hints;
mod hover;
mod util;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, LanguageServer, LspService, Server};

use xur_ast::visit::Visitor;
use xur_ast::{Expr, ExprKind, NodeId};
use xur_bytecode::ItemIndex;
use xur_resolve::{DefKind, Program, Res};
use xur_runtime::Registry;
use xur_span::{OverlayFileLoader, Span};

use completion::{completions, line_prefix};
use diagnostics::group_diagnostics;
use goto::definition_at;
use hints::{
    HintCollector, InferredTy, LetBinding, build_param_name_map, infer_expr_type,
    infer_iter_element_type, infer_match_arm_type, method_at_offset, method_hover,
};
use util::*;

pub fn run() -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let stdin = tokio::io::stdin();
            let stdout = tokio::io::stdout();
            let (service, socket) = LspService::new(|client| Backend {
                client,
                documents: Mutex::new(HashMap::new()),
                state: Mutex::new(None),
            });
            Server::new(stdin, stdout, socket).serve(service).await;
            Ok(())
        })
}

struct Backend {
    client: Client,
    documents: Mutex<HashMap<Url, String>>,
    state: Mutex<Option<AnalysisState>>,
}

struct AnalysisState {
    program: Program,
    registry: Arc<Registry>,
    items: ItemIndex,
    diagnosed_uris: HashSet<Url>,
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

        let loader = Box::new(OverlayFileLoader::new(overrides));
        let registry = Arc::new(xur_std::registry());
        let natives = Box::new(Arc::clone(&registry));

        match Program::load(&root, loader, natives, Some(xur_std::PRELUDE)) {
            Ok((program, diags)) => {
                let grouped = group_diagnostics(&program.krate.source_map, &diags);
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

                let items = ItemIndex::new(&program);
                *self.state.lock().unwrap() = Some(AnalysisState {
                    program,
                    registry,
                    items,
                    diagnosed_uris: new_uris,
                });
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
        let program = &state.program;
        let sm = &program.krate.source_map;
        let resolutions = program.resolutions();

        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;

        let Some(offset) = uri_position_to_offset(sm, uri, pos) else {
            return Ok(None);
        };

        // Try resolved names first (paths, patterns).
        if let Some(name) = name_at_offset(program, offset)
            && let Some(&res) = resolutions.res.get(&name.id)
        {
            let description = hover::describe(res, resolutions, &state.items, &state.registry, sm);
            let mut value = format!("```xur\n{description}\n```");
            // Reflected types/variants carry facet `///` docs; render them as
            // Markdown prose below the signature fence.
            if let Some(doc) = hover::doc_for(res, resolutions, &state.registry) {
                value.push_str("\n\n");
                value.push_str(&doc);
            }
            let (_, range) = span_to_range(sm, name.span);
            return Ok(Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }),
                range: Some(range),
            }));
        }

        // Fall back to method calls (dispatched at runtime, not in the name map).
        if let Some(mc) = method_at_offset(program, &state.items, &state.registry, offset)
            && let Some(ty) = &mc.receiver_ty
            && let Some(sig) = method_hover(
                ty,
                &mc.method_name,
                resolutions,
                &state.items,
                &state.registry,
                sm,
            )
        {
            let (_, range) = span_to_range(sm, mc.method_span);
            return Ok(Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: format!("```xur\n{sig}\n```"),
                }),
                range: Some(range),
            }));
        }

        Ok(None)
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
        let state = self.state.lock().unwrap();
        let Some(state) = state.as_ref() else {
            return Ok(None);
        };
        let program = &state.program;

        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;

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
        let program = &state.program;
        let sm = &program.krate.source_map;
        let resolutions = program.resolutions();

        let uri = &params.text_document.uri;
        let Some(file) = find_file_by_uri(sm, uri) else {
            return Ok(None);
        };
        let file_start = file.start;
        let file_end = file.end();
        let in_file = |span: Span| span.start >= file_start && span.start < file_end;

        let lang = program.lang_items();
        let param_names = build_param_name_map(program);
        let mut hints = Vec::new();

        for module in &program.krate.modules {
            let mut collector = HintCollector::new();
            collector.visit_module(module.ast);

            for (callee_id, args) in collector.calls {
                let Some(&res) = resolutions.res.get(&callee_id) else {
                    continue;
                };
                let names: Vec<String> = match res {
                    Res::Def(DefKind::Fn, def_id) => match param_names.get(&def_id) {
                        Some(idents) => idents.iter().map(|id| id.name.to_string()).collect(),
                        None => continue,
                    },
                    Res::Def(DefKind::NativeFn(id), _) => {
                        state.registry.function(id).param_names.clone()
                    }
                    _ => continue,
                };
                for (i, arg_span) in args.iter().enumerate() {
                    if !in_file(*arg_span) {
                        continue;
                    }
                    if let Some(name) = names.get(i) {
                        if name == "_" || name.is_empty() {
                            continue;
                        }
                        let pos = file.line_col(arg_span.start);
                        hints.push(InlayHint {
                            position: Position::new(pos.line - 1, pos.col - 1),
                            label: InlayHintLabel::String(format!("{name}: ")),
                            kind: Some(InlayHintKind::PARAMETER),
                            padding_left: None,
                            padding_right: None,
                            text_edits: None,
                            tooltip: None,
                            data: None,
                        });
                    }
                }
            }

            let mut local_types: HashMap<NodeId, InferredTy> = HashMap::new();
            let mut local_inits: HashMap<NodeId, &Expr> = HashMap::new();

            for binding in &collector.lets {
                if let Some(id) = binding.binding_id {
                    local_inits.insert(id, binding.init);
                }
            }

            // Merge let and for-loop bindings so they are processed in source
            // order.  This ensures a for-loop variable (e.g. `ch`) is in
            // local_types before let bindings inside its body are inferred.
            enum Binding<'a> {
                Let(&'a LetBinding<'a>),
                For(usize, Option<NodeId>, &'a Expr),
            }
            let mut bindings: Vec<(usize, Binding<'_>)> = Vec::new();
            for b in &collector.lets {
                bindings.push((b.pat_end, Binding::Let(b)));
            }
            for &(pat_end, binding_id, iter) in &collector.for_loops {
                bindings.push((pat_end, Binding::For(pat_end, binding_id, iter)));
            }
            bindings.sort_by_key(|(pos, _)| *pos);

            for (_, binding) in &bindings {
                match binding {
                    Binding::Let(binding) => {
                        if let Some(ann) = binding.ty {
                            if let Some(id) = binding.binding_id {
                                local_types.insert(id, InferredTy::from_ast(ann, resolutions));
                            }
                        } else if let Some(ty) = infer_expr_type(
                            binding.init,
                            resolutions,
                            &state.items,
                            &state.registry,
                            &local_types,
                        ) {
                            if let Some(id) = binding.binding_id {
                                local_types.insert(id, ty.clone());
                            }
                            if !matches!(ty, InferredTy::Infer | InferredTy::Module)
                                && in_file(Span {
                                    start: binding.pat_end,
                                    end: binding.pat_end,
                                })
                            {
                                let pos = file.line_col(binding.pat_end);
                                let label = format!(": {}", ty.display(resolutions));
                                hints.push(InlayHint {
                                    position: Position::new(pos.line - 1, pos.col - 1),
                                    label: InlayHintLabel::String(label),
                                    kind: Some(InlayHintKind::TYPE),
                                    padding_left: None,
                                    padding_right: None,
                                    text_edits: None,
                                    tooltip: None,
                                    data: None,
                                });
                            }
                        }
                    }
                    Binding::For(pat_end, binding_id, iter) => {
                        let effective_iter = if let ExprKind::Path(path) = &iter.kind
                            && let Some(Res::Local(node_id)) = resolutions.res.get(&path.id)
                            && let Some(init) = local_inits.get(node_id)
                        {
                            init
                        } else {
                            iter
                        };
                        if let Some(ty) = infer_iter_element_type(
                            effective_iter,
                            resolutions,
                            &state.items,
                            &state.registry,
                            &local_types,
                        ) {
                            if let Some(id) = binding_id {
                                local_types.insert(*id, ty.clone());
                            }
                            if !matches!(ty, InferredTy::Infer | InferredTy::Module)
                                && in_file(Span {
                                    start: *pat_end,
                                    end: *pat_end,
                                })
                            {
                                let pos = file.line_col(*pat_end);
                                let label = format!(": {}", ty.display(resolutions));
                                hints.push(InlayHint {
                                    position: Position::new(pos.line - 1, pos.col - 1),
                                    label: InlayHintLabel::String(label),
                                    kind: Some(InlayHintKind::TYPE),
                                    padding_left: None,
                                    padding_right: None,
                                    text_edits: None,
                                    tooltip: None,
                                    data: None,
                                });
                            }
                        }
                    }
                }
            }

            for (scrutinee_end, scrutinee) in &collector.matches {
                if !in_file(Span {
                    start: *scrutinee_end,
                    end: *scrutinee_end,
                }) {
                    continue;
                }
                if let Some(ty) = infer_expr_type(
                    scrutinee,
                    resolutions,
                    &state.items,
                    &state.registry,
                    &local_types,
                ) && !matches!(ty, InferredTy::Infer | InferredTy::Module)
                {
                    let pos = file.line_col(*scrutinee_end);
                    let label = format!(": {}", ty.display(resolutions));
                    hints.push(InlayHint {
                        position: Position::new(pos.line - 1, pos.col - 1),
                        label: InlayHintLabel::String(label),
                        kind: Some(InlayHintKind::TYPE),
                        padding_left: Some(true),
                        padding_right: None,
                        text_edits: None,
                        tooltip: None,
                        data: None,
                    });
                }
            }

            for &(pat_end, binding_id, scrutinee, variant_path_id) in &collector.match_arms {
                if !in_file(Span {
                    start: pat_end,
                    end: pat_end,
                }) {
                    continue;
                }
                let variant_def = match resolutions.res.get(&variant_path_id) {
                    Some(Res::Def(DefKind::Variant, def)) => *def,
                    _ => continue,
                };
                let ty = infer_match_arm_type(
                    scrutinee,
                    variant_def,
                    &lang,
                    resolutions,
                    &state.items,
                    &state.registry,
                    &local_types,
                );
                if let Some(ty) = ty {
                    local_types.insert(binding_id, ty.clone());
                    if !matches!(ty, InferredTy::Infer) {
                        let pos = file.line_col(pat_end);
                        let label = format!(": {}", ty.display(resolutions));
                        hints.push(InlayHint {
                            position: Position::new(pos.line - 1, pos.col - 1),
                            label: InlayHintLabel::String(label),
                            kind: Some(InlayHintKind::TYPE),
                            padding_left: None,
                            padding_right: None,
                            text_edits: None,
                            tooltip: None,
                            data: None,
                        });
                    }
                }
            }

            for (span_end, method_start, receiver) in &collector.chains {
                if !in_file(Span {
                    start: *span_end,
                    end: *span_end,
                }) {
                    continue;
                }
                let receiver_end_line = file.line_col(*span_end).line;
                let method_line = file.line_col(*method_start).line;
                if receiver_end_line == method_line {
                    continue;
                }
                if let Some(ty) = infer_expr_type(
                    receiver,
                    resolutions,
                    &state.items,
                    &state.registry,
                    &local_types,
                ) && !matches!(ty, InferredTy::Infer | InferredTy::Module)
                {
                    let pos = file.line_col(*span_end);
                    let label = format!(" {}", ty.display(resolutions));
                    hints.push(InlayHint {
                        position: Position::new(pos.line - 1, pos.col - 1),
                        label: InlayHintLabel::String(label),
                        kind: Some(InlayHintKind::TYPE),
                        padding_left: None,
                        padding_right: None,
                        text_edits: None,
                        tooltip: None,
                        data: None,
                    });
                }
            }
        }

        Ok(Some(hints))
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
