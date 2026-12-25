use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::Notification as LspNotification;
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, PublishDiagnostics,
};
use lsp_types::request::Request as LspRequest;
use lsp_types::request::{Completion, HoverRequest, SignatureHelpRequest};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionItemLabelDetails, CompletionOptions,
    CompletionParams, CompletionResponse, CompletionTextEdit, Diagnostic, DiagnosticSeverity,
    DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams, Hover,
    HoverContents, HoverParams, HoverProviderCapability, InitializeParams, MarkupContent,
    MarkupKind, ParameterInformation, ParameterLabel, Position, PublishDiagnosticsParams, Range,
    ServerCapabilities, SignatureHelp, SignatureHelpOptions, SignatureHelpParams,
    SignatureInformation, TextDocumentSyncCapability, TextDocumentSyncKind, TextEdit, Uri,
};
use que::infer::{
    infer_with_builtins_typed_lsp, infer_with_builtins_typed_lsp_all, EffectFlags, InferErrorScope,
    TypedExpression,
};
use que::lsp_native_core as native_core;
use que::parser::Expression;
use que::types::{Type, TypeEnv};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const ANALYSIS_DELAY_MS: u64 = 500;
const SERVER_NAME: &str = "Calque language server";

/// An editor-only escape hatch for generated, experimental, or library source
/// that should retain Calque highlighting without language-server analysis.
/// The compiler sees this as an ordinary comment.
fn uses_syntax_only_directive(text: &str) -> bool {
    text.lines().any(|line| line.trim() == "; use-syntax-only!")
}

fn server_build_info() -> String {
    format!("{}+{}", env!("CARGO_PKG_VERSION"), env!("CALQUE_BUILD_ID"))
}

#[derive(Clone, Debug)]
struct DocAnalysis {
    text: String,
    syntax_only: bool,
    diagnostics: Vec<Diagnostic>,
    symbol_types: HashMap<String, String>,
    let_binding_types: HashMap<String, String>,
    let_binding_effects: HashMap<String, EffectFlags>,
    let_binding_external_impure: HashMap<String, bool>,
    user_bound_symbols: HashSet<String>,
    form_scoped_symbols: Vec<FormScopedAnalysis>,
}

impl DocAnalysis {
    fn syntax_only(text: &str) -> Self {
        Self {
            text: text.to_string(),
            syntax_only: true,
            diagnostics: Vec::new(),
            symbol_types: HashMap::new(),
            let_binding_types: HashMap::new(),
            let_binding_effects: HashMap::new(),
            let_binding_external_impure: HashMap::new(),
            user_bound_symbols: HashSet::new(),
            form_scoped_symbols: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
struct FormScopedAnalysis {
    range: Range,
    symbol_types: HashMap<String, String>,
    symbol_occurrence_types: HashMap<String, Vec<String>>,
    let_binding_types: HashMap<String, String>,
    let_binding_effects: HashMap<String, EffectFlags>,
    let_binding_external_impure: HashMap<String, bool>,
}

struct LspCore {
    std_defs: Vec<Expression>,
    base_env: TypeEnv,
    base_next_id: u64,
    global_signatures: HashMap<String, String>,
    global_effects: HashMap<String, EffectFlags>,
    std_fallback_names: HashSet<String>,
}

struct PendingChange {
    version: i32,
    text: String,
    due_at: Instant,
}

#[derive(Clone, Debug)]
struct CachedProjectConfig {
    modified_at: Option<SystemTime>,
    loaded: que::project::LoadedProjectConfig,
}

#[derive(Clone, Debug)]
struct CachedProjectDefs {
    config_modified_at: Option<SystemTime>,
    resolved_dep_paths: Vec<PathBuf>,
    dep_modified_ats: Vec<Option<SystemTime>>,
    defs: Vec<Expression>,
}

struct ServerState {
    connection: Connection,
    documents: HashMap<Uri, DocAnalysis>,
    core: RefCell<Option<LspCore>>,
    pending_changes: HashMap<Uri, PendingChange>,
    project_config_cache: RefCell<HashMap<PathBuf, CachedProjectConfig>>,
    project_defs_cache: RefCell<HashMap<PathBuf, CachedProjectDefs>>,
}

#[derive(Debug, Deserialize)]
struct GetSignatureParams {
    uri: Uri,
    symbol: String,
    position: Option<Position>,
}

#[derive(Debug, Serialize)]
struct GetSignatureResult {
    signature: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GetSignatureTextParams {
    text: String,
    symbol: String,
    position: Option<Position>,
}

#[derive(Debug, Deserialize)]
struct AnalyzeTextParams {
    text: String,
}

#[derive(Debug, Deserialize)]
struct HoverTextParams {
    text: String,
    position: Position,
}

#[derive(Debug, Deserialize)]
struct CompletionsTextParams {
    text: String,
    position: Position,
}

#[derive(Debug, Serialize)]
struct ServerInfoResult {
    name: &'static str,
    version: String,
}

fn main() {
    if std::env::args().skip(1).any(|arg| arg == "--version") {
        println!("quelsp {}", server_build_info());
        return;
    }

    if let Err(err) = run() {
        eprintln!("quelsp error: {}", err);
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let (connection, io_threads) = Connection::stdio();

    let server_capabilities = ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        completion_provider: Some(CompletionOptions {
            resolve_provider: Some(false),
            trigger_characters: Some(vec![
                "/".to_string(),
                "!".to_string(),
                "?".to_string(),
                "-".to_string(),
                "+".to_string(),
                "*".to_string(),
                ".".to_string(),
            ]),
            ..CompletionOptions::default()
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec![" ".to_string(), "(".to_string()]),
            retrigger_characters: Some(vec![" ".to_string()]),
            ..SignatureHelpOptions::default()
        }),
        ..ServerCapabilities::default()
    };

    // `Connection::initialize` wraps this value as the LSP result's
    // `capabilities` field. Passing an entire InitializeResult here would make
    // capabilities nested, preventing clients from discovering hover support.
    let init_value = serde_json::to_value(server_capabilities)
        .map_err(|e| format!("serialize server capabilities: {}", e))?;
    let _init_params: InitializeParams = serde_json::from_value(
        connection
            .initialize(init_value)
            .map_err(|e| format!("initialize failed: {}", e))?,
    )
    .map_err(|e| format!("parse initialize params: {}", e))?;

    let mut state = ServerState {
        connection,
        documents: HashMap::new(),
        core: RefCell::new(None),
        pending_changes: HashMap::new(),
        project_config_cache: RefCell::new(HashMap::new()),
        project_defs_cache: RefCell::new(HashMap::new()),
    };

    loop {
        state.flush_due_changes()?;

        if state.has_pending_changes() {
            if let Ok(msg) = state.connection.receiver.try_recv() {
                if state.handle_message(msg)? {
                    break;
                }
                continue;
            }

            let sleep_for = state
                .time_until_next_pending()
                .unwrap_or_else(|| Duration::from_millis(1))
                .min(Duration::from_millis(10));
            std::thread::sleep(sleep_for);
            continue;
        }

        let Ok(msg) = state.connection.receiver.recv() else {
            break;
        };
        if state.handle_message(msg)? {
            break;
        }
    }

    io_threads
        .join()
        .map_err(|e| format!("failed to join io threads: {}", e))?;
    Ok(())
}

fn build_lsp_core() -> LspCore {
    build_lsp_core_from_std_defs(load_std_definitions())
}

fn build_lsp_core_from_std_defs(std_defs: Vec<Expression>) -> LspCore {
    let (base_env, base_next_id, global_signatures, global_effects) =
        build_base_environment(&std_defs);
    let mut std_fallback_names = collect_std_top_level_let_names(&std_defs);
    std_fallback_names.extend(global_signatures.keys().cloned());
    LspCore {
        std_defs,
        base_env,
        base_next_id,
        global_signatures,
        global_effects,
        std_fallback_names,
    }
}

impl ServerState {
    fn analyze_text_for_doc_path(&self, text: &str, doc_path: Option<&Path>) -> DocAnalysis {
        if uses_syntax_only_directive(text) {
            return DocAnalysis::syntax_only(text);
        }
        let project_defs = match self.load_project_analysis_definitions_for_doc_path(doc_path) {
            Ok(defs) => defs,
            Err(message) => {
                return DocAnalysis {
                    text: text.to_string(),
                    syntax_only: false,
                    diagnostics: make_error_diagnostic(text, message, None, None),
                    symbol_types: HashMap::new(),
                    let_binding_types: HashMap::new(),
                    let_binding_effects: HashMap::new(),
                    let_binding_external_impure: HashMap::new(),
                    user_bound_symbols: HashSet::new(),
                    form_scoped_symbols: Vec::new(),
                };
            }
        };
        self.with_core(|core| {
            analyze_document_text_safe(
                text,
                &project_defs,
                &core.std_defs,
                &core.base_env,
                core.base_next_id,
                &core.global_signatures,
                &core.global_effects,
                &core.std_fallback_names,
            )
        })
    }

    fn handle_message(&mut self, msg: Message) -> Result<bool, String> {
        match msg {
            Message::Request(req) => {
                if self
                    .connection
                    .handle_shutdown(&req)
                    .map_err(|e| format!("shutdown handling failed: {}", e))?
                {
                    return Ok(true);
                }
                self.handle_request(req)?;
                Ok(false)
            }
            Message::Notification(notif) => {
                self.handle_notification(notif)?;
                Ok(false)
            }
            Message::Response(_) => Ok(false),
        }
    }

    fn has_pending_changes(&self) -> bool {
        !self.pending_changes.is_empty()
    }

    fn time_until_next_pending(&self) -> Option<Duration> {
        let now = Instant::now();
        self.pending_changes
            .values()
            .map(|change| {
                if change.due_at > now {
                    change.due_at.duration_since(now)
                } else {
                    Duration::from_millis(0)
                }
            })
            .min()
    }

    fn flush_due_changes(&mut self) -> Result<(), String> {
        let now = Instant::now();
        let due_uris: Vec<Uri> = self
            .pending_changes
            .iter()
            .filter_map(|(uri, change)| {
                if change.due_at <= now {
                    Some(uri.clone())
                } else {
                    None
                }
            })
            .collect();

        for uri in due_uris {
            let Some(change) = self.pending_changes.remove(&uri) else {
                continue;
            };
            let doc_path = document_path_from_uri(&uri);
            let analysis = self.analyze_text_for_doc_path(&change.text, doc_path.as_deref());
            self.publish_diagnostics(uri.clone(), Some(change.version), &analysis.diagnostics)?;
            self.documents.insert(uri, analysis);
        }
        Ok(())
    }

    fn with_core<R>(&self, f: impl FnOnce(&LspCore) -> R) -> R {
        if self.core.borrow().is_none() {
            *self.core.borrow_mut() = Some(build_lsp_core());
        }
        let core = self.core.borrow();
        f(core.as_ref().expect("lsp core must be initialized"))
    }

    fn handle_request(&mut self, req: Request) -> Result<(), String> {
        match req.method.as_str() {
            HoverRequest::METHOD => {
                let params: HoverParams = parse_params(req.params)?;
                let result = self.hover_for_document(&params);
                self.reply_ok(req.id, result)
            }
            Completion::METHOD => {
                let params: CompletionParams = parse_params(req.params)?;
                let items = self.completion_items_for_document(&params);
                self.reply_ok(req.id, Some(CompletionResponse::Array(items)))
            }
            SignatureHelpRequest::METHOD => {
                let params: SignatureHelpParams = parse_params(req.params)?;
                let result = self.signature_help_for_document(&params);
                self.reply_ok(req.id, result)
            }
            "que/getSignature" => {
                let params: GetSignatureParams = parse_params(req.params)?;
                let signature =
                    self.signature_for_symbol(&params.uri, &params.symbol, params.position);
                self.reply_ok(req.id, Some(GetSignatureResult { signature }))
            }
            "que/getSignatureText" => {
                let params: GetSignatureTextParams = parse_params(req.params)?;
                let signature =
                    self.signature_for_text(&params.text, &params.symbol, params.position);
                self.reply_ok(req.id, Some(GetSignatureResult { signature }))
            }
            "que/analyzeText" => {
                let params: AnalyzeTextParams = parse_params(req.params)?;
                let diagnostics = self.analyze_text(&params.text);
                self.reply_ok(req.id, Some(diagnostics))
            }
            "que/hoverText" => {
                let params: HoverTextParams = parse_params(req.params)?;
                let hover = self.hover_for_text(&params.text, params.position);
                self.reply_ok(req.id, hover)
            }
            "que/completionsText" => {
                let params: CompletionsTextParams = parse_params(req.params)?;
                let items = self.completion_items_for_text(&params.text, params.position);
                self.reply_ok(req.id, Some(CompletionResponse::Array(items)))
            }
            "que/serverInfo" => self.reply_ok(
                req.id,
                Some(ServerInfoResult {
                    name: SERVER_NAME,
                    version: server_build_info(),
                }),
            ),
            _ => self.reply_ok::<Value>(req.id, None),
        }
    }

    fn handle_notification(&mut self, notif: Notification) -> Result<(), String> {
        match notif.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let params: DidOpenTextDocumentParams = parse_params(notif.params)?;
                let uri = params.text_document.uri;
                self.pending_changes.remove(&uri);
                let doc_path = document_path_from_uri(&uri);
                let analysis =
                    self.analyze_text_for_doc_path(&params.text_document.text, doc_path.as_deref());
                self.publish_diagnostics(
                    uri.clone(),
                    Some(params.text_document.version),
                    &analysis.diagnostics,
                )?;
                self.documents.insert(uri, analysis);
                Ok(())
            }
            DidChangeTextDocument::METHOD => {
                let params: DidChangeTextDocumentParams = parse_params(notif.params)?;
                let Some(last_change) = params.content_changes.last() else {
                    return Ok(());
                };

                let uri = params.text_document.uri;
                if let Some(doc) = self.documents.get_mut(&uri) {
                    doc.text = last_change.text.clone();
                } else {
                    self.documents.insert(
                        uri.clone(),
                        DocAnalysis {
                            text: last_change.text.clone(),
                            syntax_only: false,
                            diagnostics: Vec::new(),
                            symbol_types: HashMap::new(),
                            let_binding_types: HashMap::new(),
                            let_binding_effects: HashMap::new(),
                            let_binding_external_impure: HashMap::new(),
                            user_bound_symbols: HashSet::new(),
                            form_scoped_symbols: Vec::new(),
                        },
                    );
                }
                self.pending_changes.insert(
                    uri,
                    PendingChange {
                        version: params.text_document.version,
                        text: last_change.text.clone(),
                        due_at: Instant::now() + Duration::from_millis(ANALYSIS_DELAY_MS),
                    },
                );
                Ok(())
            }
            DidCloseTextDocument::METHOD => {
                let params: DidCloseTextDocumentParams = parse_params(notif.params)?;
                self.documents.remove(&params.text_document.uri);
                self.pending_changes.remove(&params.text_document.uri);
                self.publish_diagnostics(params.text_document.uri, None, &[])?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn publish_diagnostics(
        &self,
        uri: Uri,
        version: Option<i32>,
        diagnostics: &[Diagnostic],
    ) -> Result<(), String> {
        let params = PublishDiagnosticsParams {
            uri,
            version,
            diagnostics: diagnostics.to_vec(),
        };
        let notif = Notification::new(PublishDiagnostics::METHOD.to_string(), params);
        self.connection
            .sender
            .send(Message::Notification(notif))
            .map_err(|e| format!("send diagnostics failed: {}", e))
    }

    fn reply_ok<T: serde::Serialize>(
        &self,
        id: RequestId,
        result: Option<T>,
    ) -> Result<(), String> {
        let value = serde_json::to_value(result)
            .map_err(|e| format!("serialize response payload failed: {}", e))?;
        let response = Response::new_ok(id, value);
        self.connection
            .sender
            .send(Message::Response(response))
            .map_err(|e| format!("send response failed: {}", e))
    }

    fn hover_for_document(&self, params: &HoverParams) -> Option<Hover> {
        let uri = &params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;
        let doc = self.documents.get(uri)?;
        self.hover_for_analyzed_doc(doc, position)
    }

    fn hover_for_text(&self, text: &str, position: Position) -> Option<Hover> {
        let analysis = self.analyze_text_for_doc_path(text, None);
        self.hover_for_analyzed_doc(&analysis, position)
    }

    fn hover_for_analyzed_doc(&self, doc: &DocAnalysis, position: Position) -> Option<Hover> {
        if doc.syntax_only {
            return None;
        }
        if let Some((literal_type, literal_range)) = literal_type_at_position(&doc.text, position) {
            let value = format!(
                "```que\n{}\n```",
                format_literal_hover(&doc.text, literal_range, &literal_type)
            );
            return Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }),
                range: Some(literal_range),
            });
        }

        let (symbol, symbol_range) = symbol_at_position(&doc.text, position)?;
        if is_let_binding_name_at_position(&doc.text, symbol_range, &symbol) {
            let declaration_type = self
                .occurrence_signature_at(doc, &symbol, symbol_range, position)
                .or_else(|| {
                    self.form_let_signatures_at(doc, position)
                        .and_then(|m| m.get(&symbol).cloned())
                })
                .or_else(|| doc.let_binding_types.get(&symbol).cloned())
                .or_else(|| self.global_signature(&symbol))?;
            let declaration_type = normalize_signature(&declaration_type);
            let declaration_effect = self
                .form_let_effects_at(doc, position)
                .and_then(|m| m.get(&symbol).copied())
                .or_else(|| doc.let_binding_effects.get(&symbol).copied())
                .or_else(|| self.with_core(|core| core.global_effects.get(&symbol).copied()))
                .or_else(|| native_core::known_symbol_effect(&symbol));
            let declaration_external_impure = self
                .form_let_external_impurity_at(doc, position)
                .and_then(|m| m.get(&symbol).copied())
                .or_else(|| doc.let_binding_external_impure.get(&symbol).copied());
            let effect_text = if declaration_type.contains("->") {
                declaration_effect.and_then(|eff| {
                    native_core::format_effect_flags_for_symbol(
                        &symbol,
                        eff,
                        declaration_external_impure,
                    )
                })
            } else {
                None
            };
            let value = if let Some(effect) = effect_text {
                format!(
                    "```que\n{} : {}\n```\n`effects: {}`",
                    symbol, declaration_type, effect
                )
            } else {
                format!("```que\n{} : {}\n```", symbol, declaration_type)
            };

            return Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value,
                }),
                range: Some(symbol_range),
            });
        }

        let occurrence_sig = self.occurrence_signature_at(doc, &symbol, symbol_range, position);
        let scoped_sig = self
            .form_signatures_at(doc, position)
            .and_then(|symbols| symbols.get(&symbol))
            .cloned();
        let doc_sig = doc.symbol_types.get(&symbol).cloned();
        let global_sig = self.global_signature(&symbol);
        let enum_variant_sig = native_core::enum_variant_type_in_source(&doc.text, &symbol);
        let source_constructor_call_sig = enum_variant_sig.as_ref().and_then(|_| {
            self.inferred_enum_constructor_call_signature(
                &doc.text,
                &symbol,
                to_core_range(symbol_range),
            )
        });
        let std_fallback_sig = if doc.user_bound_symbols.contains(&symbol) {
            None
        } else {
            self.infer_standalone_std_symbol_signature(&symbol)
        };
        let type_info = source_constructor_call_sig
            .or_else(|| {
                if doc.user_bound_symbols.contains(&symbol) {
                    occurrence_sig.or(scoped_sig).or(doc_sig).or(global_sig)
                } else if is_standalone_symbol_expr_at_range(&doc.text, symbol_range, &symbol) {
                    std_fallback_sig.or(global_sig).or(scoped_sig).or(doc_sig)
                } else {
                    occurrence_sig
                        .or(scoped_sig)
                        .or(doc_sig)
                        .or(global_sig)
                        .or(std_fallback_sig)
                }
            })
            .or(enum_variant_sig)?;
        let type_info = normalize_signature(&type_info);
        let symbol_effect = self
            .form_let_effects_at(doc, position)
            .and_then(|m| m.get(&symbol).copied())
            .or_else(|| doc.let_binding_effects.get(&symbol).copied())
            .or_else(|| self.with_core(|core| core.global_effects.get(&symbol).copied()))
            .or_else(|| native_core::known_symbol_effect(&symbol));
        let symbol_external_impure = self
            .form_let_external_impurity_at(doc, position)
            .and_then(|m| m.get(&symbol).copied())
            .or_else(|| doc.let_binding_external_impure.get(&symbol).copied());
        let effect_text = if type_info.contains("->") {
            symbol_effect.and_then(|eff| {
                native_core::format_effect_flags_for_symbol(&symbol, eff, symbol_external_impure)
            })
        } else {
            None
        };
        let value = if let Some(effect) = effect_text {
            format!(
                "```que\n{} : {}\n```\n`effects: {}`",
                symbol, type_info, effect
            )
        } else {
            format!("```que\n{} : {}\n```", symbol, type_info)
        };

        Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }),
            range: Some(symbol_range),
        })
    }

    fn completion_items_for_document(&self, params: &CompletionParams) -> Vec<CompletionItem> {
        let uri = &params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        if self
            .documents
            .get(uri)
            .is_some_and(|document| document.syntax_only)
        {
            return Vec::new();
        }
        let mut items = Vec::new();
        let prefix = self
            .documents
            .get(uri)
            .and_then(|doc| completion_prefix_and_range(&doc.text, position));

        for keyword in [
            "sig",
            "requires",
            "ensures",
            "old",
            "loop",
            "set!",
            "capacity!",
            "pop!",
            "pop-val!",
            "length",
            "block",
            "unless",
            "when",
            "when-not",
            "and",
            "not",
            "%",
            "%.",
            "car",
            "cdr",
            "cons",
            "get",
            "fst",
            "snd",
            "lambda",
            "if",
            "let",
            "letrec",
            "letmacro",
            "mut",
            "do",
            "as",
            "quote",
            "qq",
            "uq",
            "uqs",
            "gensym",
            "macroexpand",
            "macroexpand-1",
            "while",
        ] {
            let insert_text = match keyword {
                "mut" => Some(format!("{} ", keyword)),
                _ => None,
            };
            items.push(CompletionItem {
                label: keyword.to_string(),
                kind: Some(CompletionItemKind::KEYWORD),
                insert_text,
                ..CompletionItem::default()
            });
        }
        extend_literal_completion_items(&mut items);

        if let Some(doc) = self.documents.get(uri) {
            self.extend_completion_items_for_analysis(doc, position, &mut items);
        } else {
            self.extend_global_fallback_completion_items(&mut items);
        }

        items.sort_by(|a, b| a.label.cmp(&b.label));
        items.dedup_by(|a, b| a.label == b.label);
        if let Some((prefix, replace_range)) = prefix {
            items.retain(|item| completion_matches_prefix(&item.label, &prefix));
            apply_completion_replace_range(&mut items, replace_range);
        }
        items
    }

    fn completion_items_for_text(&self, text: &str, position: Position) -> Vec<CompletionItem> {
        let analysis = self.analyze_text_for_doc_path(text, None);
        if analysis.syntax_only {
            return Vec::new();
        }
        let mut items = Vec::new();
        let prefix = completion_prefix_and_range(text, position);
        for keyword in [
            "sig",
            "requires",
            "ensures",
            "old",
            "loop",
            "set!",
            "capacity!",
            "pop!",
            "pop-val!",
            "length",
            "block",
            "unless",
            "when",
            "when-not",
            "and",
            "not",
            "%",
            "%.",
            "car",
            "cdr",
            "cons",
            "get",
            "fst",
            "snd",
            "lambda",
            "if",
            "let",
            "letrec",
            "letmacro",
            "mut",
            "do",
            "as",
            "quote",
            "qq",
            "uq",
            "uqs",
            "gensym",
            "macroexpand",
            "macroexpand-1",
            "while",
        ] {
            let insert_text = match keyword {
                "mut" => Some(format!("{} ", keyword)),
                _ => None,
            };
            items.push(CompletionItem {
                label: keyword.to_string(),
                kind: Some(CompletionItemKind::KEYWORD),
                insert_text,
                ..CompletionItem::default()
            });
        }
        extend_literal_completion_items(&mut items);
        self.extend_completion_items_for_analysis(&analysis, position, &mut items);

        items.sort_by(|a, b| a.label.cmp(&b.label));
        items.dedup_by(|a, b| a.label == b.label);
        if let Some((prefix, replace_range)) = prefix {
            items.retain(|item| completion_matches_prefix(&item.label, &prefix));
            apply_completion_replace_range(&mut items, replace_range);
        }
        items
    }

    fn signature_help_for_document(&self, params: &SignatureHelpParams) -> Option<SignatureHelp> {
        let uri = &params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;
        let doc = self.documents.get(uri)?;
        let (symbol, active_parameter) = application_signature_context(&doc.text, position)?;
        let signature = self.resolve_signature_for_doc(doc, &symbol, Some(position))?;
        let signature = normalize_signature(&signature);
        if !signature.contains("->") {
            return None;
        }
        let (label, parameters) = signature_label_and_parameters(&symbol, &signature);
        let active_parameter = active_parameter.min(parameters.len().saturating_sub(1)) as u32;
        Some(SignatureHelp {
            signatures: vec![SignatureInformation {
                label,
                documentation: None,
                parameters: Some(parameters),
                active_parameter: Some(active_parameter),
            }],
            active_signature: Some(0),
            active_parameter: Some(active_parameter),
        })
    }

    fn extend_completion_items_for_analysis(
        &self,
        doc: &DocAnalysis,
        position: Position,
        items: &mut Vec<CompletionItem>,
    ) {
        let mut inferred_signatures: HashMap<String, String> = HashMap::new();

        for (name, signature) in &doc.symbol_types {
            if should_hide_completion_symbol(name) {
                continue;
            }
            let should_override =
                doc.user_bound_symbols.contains(name) || self.global_signature(name).is_none();
            if should_override {
                inferred_signatures.insert(name.clone(), signature.clone());
            }
        }

        for (name, signature) in
            native_core::payload_enum_constructor_signatures_in_source(&doc.text)
        {
            inferred_signatures.entry(name).or_insert(signature);
        }

        if let Some(form_signatures) = self.form_signatures_at(doc, position) {
            for (name, signature) in form_signatures {
                if should_hide_completion_symbol(name) {
                    continue;
                }
                inferred_signatures.insert(name.clone(), signature.clone());
            }
        }

        for (name, signature) in &inferred_signatures {
            let detail = normalize_signature(signature);
            items.push(CompletionItem {
                label: name.clone(),
                detail: Some(detail.clone()),
                label_details: Some(CompletionItemLabelDetails {
                    detail: None,
                    description: Some(detail),
                }),
                kind: Some(kind_for_signature(signature)),
                ..CompletionItem::default()
            });
        }

        for name in &doc.user_bound_symbols {
            if should_hide_completion_symbol(name) {
                continue;
            }
            if inferred_signatures.contains_key(name) {
                continue;
            }
            items.push(CompletionItem {
                label: name.clone(),
                kind: Some(CompletionItemKind::VARIABLE),
                ..CompletionItem::default()
            });
        }

        // Local bindings supplement the language/library environment; they do
        // not replace it.  Always include global symbols so adding `(let xs
        // ...)` cannot make functions such as `map` disappear from completion.
        self.extend_global_fallback_completion_items(items);
    }

    fn extend_global_fallback_completion_items(&self, items: &mut Vec<CompletionItem>) {
        self.with_core(|core| {
            for name in &core.std_fallback_names {
                if should_hide_completion_symbol(name) {
                    continue;
                }
                let detail = core.global_signatures.get(name).cloned();
                let kind = detail
                    .as_ref()
                    .map(|sig| kind_for_signature(sig))
                    .unwrap_or(CompletionItemKind::FUNCTION);
                items.push(CompletionItem {
                    label: name.clone(),
                    detail: detail.as_ref().map(|sig| normalize_signature(sig)),
                    label_details: detail.as_ref().map(|sig| CompletionItemLabelDetails {
                        detail: None,
                        description: Some(normalize_signature(sig)),
                    }),
                    kind: Some(kind),
                    ..CompletionItem::default()
                });
            }
        });
    }

    fn signature_for_symbol(
        &self,
        uri: &Uri,
        symbol: &str,
        position: Option<Position>,
    ) -> Option<String> {
        if let Some(doc) = self.documents.get(uri) {
            if doc.syntax_only {
                return None;
            }
            return self
                .resolve_signature_for_doc(doc, symbol, position)
                .map(|s| normalize_signature(&s));
        }
        self.global_signature(symbol)
            .map(|s| normalize_signature(&s))
    }

    fn signature_for_text(
        &self,
        text: &str,
        symbol: &str,
        position: Option<Position>,
    ) -> Option<String> {
        let analysis = self.analyze_text_for_doc_path(text, None);
        if analysis.syntax_only {
            return None;
        }
        self.resolve_signature_for_doc(&analysis, symbol, position)
            .map(|s| normalize_signature(&s))
    }

    fn resolve_signature_for_doc(
        &self,
        doc: &DocAnalysis,
        symbol: &str,
        position: Option<Position>,
    ) -> Option<String> {
        if doc.syntax_only {
            return None;
        }
        let scoped_sig = position
            .and_then(|pos| self.form_signatures_at(doc, pos))
            .and_then(|symbols| symbols.get(symbol))
            .cloned();
        let doc_sig = doc.symbol_types.get(symbol).cloned();
        let global_sig = self.global_signature(symbol);
        let std_fallback_sig = if doc.user_bound_symbols.contains(symbol) {
            None
        } else {
            self.infer_standalone_std_symbol_signature(symbol)
        };

        if doc.user_bound_symbols.contains(symbol) {
            scoped_sig.or(doc_sig).or(global_sig)
        } else {
            global_sig.or(scoped_sig).or(doc_sig).or(std_fallback_sig)
        }
    }

    fn global_signature(&self, symbol: &str) -> Option<String> {
        self.with_core(|core| core.global_signatures.get(symbol).cloned())
    }

    fn infer_standalone_std_symbol_signature(&self, symbol: &str) -> Option<String> {
        self.with_core(|core| {
            if !core.std_fallback_names.contains(symbol) {
                return None;
            }
            let program = que::parser::merge_std_and_program(symbol, core.std_defs.clone()).ok()?;
            let (typ, _typed) = que::infer::infer_with_builtins_typed(
                &program,
                (core.base_env.clone(), core.base_next_id),
            )
            .ok()?;
            Some(normalize_signature(&typ.to_string()))
        })
    }

    fn inferred_enum_constructor_call_signature(
        &self,
        text: &str,
        symbol: &str,
        range: native_core::CoreRange,
    ) -> Option<String> {
        let (start, end) = native_core::direct_call_byte_range_at_range(text, symbol, range)?;
        let call = text.get(start..end)?;
        let probe_source = format!("{text}\n{call}");
        self.with_core(|core| {
            let program =
                que::parser::merge_std_and_program(&probe_source, core.std_defs.clone()).ok()?;
            let (result, _) = que::infer::infer_with_builtins_typed(
                &program,
                (core.base_env.clone(), core.base_next_id),
            )
            .ok()?;
            let Type::Enum(enum_type) = result else {
                return None;
            };
            let variant = enum_type.variant(symbol)?;
            let mut parts = variant
                .fields
                .into_iter()
                .map(|field| field.typ.to_string())
                .collect::<Vec<_>>();
            parts.push(Type::Enum(enum_type).to_string());
            Some(normalize_signature(&parts.join(" -> ")))
        })
    }

    fn analyze_text(&self, text: &str) -> Vec<Diagnostic> {
        self.analyze_text_for_doc_path(text, None).diagnostics
    }

    fn form_signatures_at<'a>(
        &'a self,
        doc: &'a DocAnalysis,
        position: Position,
    ) -> Option<&'a HashMap<String, String>> {
        doc.form_scoped_symbols
            .iter()
            .find(|form| range_contains_position(&form.range, position))
            .map(|form| &form.symbol_types)
    }

    fn occurrence_signature_at(
        &self,
        doc: &DocAnalysis,
        symbol: &str,
        symbol_range: Range,
        position: Position,
    ) -> Option<String> {
        let form = doc
            .form_scoped_symbols
            .iter()
            .find(|form| range_contains_position(&form.range, position))?;
        let occurrences = form.symbol_occurrence_types.get(symbol)?;
        let index = native_core::symbol_occurrence_index_in_range(
            &doc.text,
            symbol,
            to_core_range(symbol_range),
            to_core_range(form.range),
            occurrences.len(),
        )?;
        occurrences.get(index).cloned()
    }

    fn form_let_signatures_at<'a>(
        &'a self,
        doc: &'a DocAnalysis,
        position: Position,
    ) -> Option<&'a HashMap<String, String>> {
        doc.form_scoped_symbols
            .iter()
            .find(|form| range_contains_position(&form.range, position))
            .map(|form| &form.let_binding_types)
    }

    fn form_let_effects_at<'a>(
        &'a self,
        doc: &'a DocAnalysis,
        position: Position,
    ) -> Option<&'a HashMap<String, EffectFlags>> {
        doc.form_scoped_symbols
            .iter()
            .find(|form| range_contains_position(&form.range, position))
            .map(|form| &form.let_binding_effects)
    }

    fn form_let_external_impurity_at<'a>(
        &'a self,
        doc: &'a DocAnalysis,
        position: Position,
    ) -> Option<&'a HashMap<String, bool>> {
        doc.form_scoped_symbols
            .iter()
            .find(|form| range_contains_position(&form.range, position))
            .map(|form| &form.let_binding_external_impure)
    }

    fn load_project_analysis_definitions_for_doc_path(
        &self,
        doc_path: Option<&Path>,
    ) -> Result<Vec<Expression>, String> {
        let Some(path) = doc_path else {
            return Ok(Vec::new());
        };
        let start_dir = if path.is_dir() {
            path.to_path_buf()
        } else {
            path.parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        };
        let Some(config_path) = find_project_config_path(&start_dir) else {
            return Ok(Vec::new());
        };
        let loaded = self.load_project_config_cached(&config_path)?;
        let mut defs = self.load_project_defs_cached(&loaded)?;
        append_project_entry_definitions_for_test_doc(&mut defs, &loaded, path)?;
        Ok(defs)
    }

    fn load_project_config_cached(
        &self,
        config_path: &Path,
    ) -> Result<que::project::LoadedProjectConfig, String> {
        let modified_at = file_modified_time(config_path)?;
        if let Some(cached) = self.project_config_cache.borrow().get(config_path) {
            if cached.modified_at == modified_at {
                return Ok(cached.loaded.clone());
            }
        }
        let loaded = que::project::load_project_config_from_path(config_path)?;
        self.project_config_cache.borrow_mut().insert(
            config_path.to_path_buf(),
            CachedProjectConfig {
                modified_at,
                loaded: loaded.clone(),
            },
        );
        self.project_defs_cache.borrow_mut().remove(config_path);
        Ok(loaded)
    }

    fn load_project_defs_cached(
        &self,
        loaded: &que::project::LoadedProjectConfig,
    ) -> Result<Vec<Expression>, String> {
        let resolved_dep_paths = resolve_dep_paths(&loaded.root_dir, &loaded.config.deps);
        let config_modified_at = file_modified_time(&loaded.path)?;
        let dep_modified_ats = resolved_dep_paths
            .iter()
            .map(|path| file_modified_time(path))
            .collect::<Result<Vec<_>, _>>()?;

        if let Some(cached) = self.project_defs_cache.borrow().get(&loaded.path) {
            if cached.config_modified_at == config_modified_at
                && cached.resolved_dep_paths == resolved_dep_paths
                && cached.dep_modified_ats == dep_modified_ats
            {
                return Ok(cached.defs.clone());
            }
        }

        let defs = que::project::load_bundle_definitions(&loaded.root_dir, &loaded.config.deps)?;
        self.project_defs_cache.borrow_mut().insert(
            loaded.path.clone(),
            CachedProjectDefs {
                config_modified_at,
                resolved_dep_paths,
                dep_modified_ats,
                defs: defs.clone(),
            },
        );
        Ok(defs)
    }
}

fn append_project_entry_definitions_for_test_doc(
    defs: &mut Vec<Expression>,
    loaded: &que::project::LoadedProjectConfig,
    doc_path: &Path,
) -> Result<(), String> {
    if doc_path.file_name().and_then(|name| name.to_str()) != Some("main.test.que") {
        return Ok(());
    }

    let Some(entry) = loaded.config.entry.as_deref() else {
        return Ok(());
    };
    let entry_path = loaded.root_dir.join(entry);
    if paths_refer_to_same_file(doc_path, &entry_path) {
        return Ok(());
    }

    let source = std::fs::read_to_string(&entry_path).map_err(|e| {
        format!(
            "failed to read project entry '{}': {}",
            entry_path.display(),
            e
        )
    })?;
    let entry_program = que::parser::build_library(&source).map_err(|e| {
        format!(
            "failed to parse project entry '{}' for test context: {}",
            entry_path.display(),
            e
        )
    })?;
    let mut entry_defs = unwrap_top_level_do(entry_program);
    defs.append(&mut entry_defs);
    Ok(())
}

fn unwrap_top_level_do(expr: Expression) -> Vec<Expression> {
    match expr {
        Expression::Apply(mut items) if matches!(items.first(), Some(Expression::Word(head)) if head == "do") => {
            items.drain(1..).collect()
        }
        other => vec![other],
    }
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    let a = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let b = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    a == b
}

fn parse_params<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, String> {
    serde_json::from_value(params).map_err(|e| format!("invalid params: {}", e))
}

fn to_core_position(position: Position) -> native_core::CorePosition {
    native_core::CorePosition {
        line: position.line,
        character: position.character,
    }
}

fn from_core_position(position: native_core::CorePosition) -> Position {
    Position::new(position.line, position.character)
}

fn to_core_range(range: Range) -> native_core::CoreRange {
    native_core::CoreRange {
        start: to_core_position(range.start),
        end: to_core_position(range.end),
    }
}

fn from_core_range(range: native_core::CoreRange) -> Range {
    Range::new(
        from_core_position(range.start),
        from_core_position(range.end),
    )
}

fn normalize_signature(signature: &str) -> String {
    native_core::normalize_signature(signature)
}

fn build_base_environment(
    std_defs: &[Expression],
) -> (
    TypeEnv,
    u64,
    HashMap<String, String>,
    HashMap<String, EffectFlags>,
) {
    native_core::build_base_environment(std_defs)
}

#[cfg(not(test))]
fn load_std_definitions() -> Vec<Expression> {
    native_core::load_std_definitions()
}

#[cfg(test)]
fn load_std_definitions() -> Vec<Expression> {
    current_source_std_definitions()
}

#[cfg(test)]
fn current_source_std_definitions() -> Vec<Expression> {
    let source_library = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        include_str!("../../lisp/const.que"),
        include_str!("../../lisp/macros.que"),
        include_str!("../../lisp/types.que"),
        include_str!("../../lisp/contracts.que"),
        include_str!("../../lisp/fp.que"),
        include_str!("../../lisp/ds.que"),
    );
    let ast =
        que::parser::build_library(&source_library).expect("current source library should parse");
    que::baked::ast_to_definitions(ast, "current source library")
        .expect("current source library definitions should load")
}

fn collect_std_top_level_let_names(std_defs: &[Expression]) -> HashSet<String> {
    native_core::collect_std_top_level_let_names(std_defs)
}

fn collect_let_binding_types(node: &TypedExpression, signatures: &mut HashMap<String, Type>) {
    native_core::collect_let_binding_types(node, signatures)
}

fn collect_let_binding_effects(
    node: &TypedExpression,
    effects: &mut HashMap<String, EffectFlags>,
    fallback_effects: &HashMap<String, EffectFlags>,
) {
    native_core::collect_let_binding_effects(node, effects, fallback_effects)
}

fn collect_let_binding_external_impurity(node: &TypedExpression, out: &mut HashMap<String, bool>) {
    que::infer::collect_top_level_function_external_impurity(node, out)
}

fn document_path_from_uri(uri: &Uri) -> Option<PathBuf> {
    if uri.scheme().map(|scheme| scheme.as_str()) != Some("file") {
        return None;
    }
    let raw_path = uri.path().as_str();
    Some(PathBuf::from(percent_decode_uri_path(raw_path)))
}

fn percent_decode_uri_path(raw: &str) -> String {
    let mut out = Vec::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = bytes[i + 1] as char;
            let lo = bytes[i + 2] as char;
            if let (Some(a), Some(b)) = (hi.to_digit(16), lo.to_digit(16)) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn find_project_config_path(start_dir: &Path) -> Option<PathBuf> {
    let mut current = std::fs::canonicalize(start_dir).unwrap_or_else(|_| start_dir.to_path_buf());
    loop {
        let candidate = current.join(que::project::PROJECT_CONFIG_FILE);
        if candidate.is_file() {
            return Some(candidate);
        }
        let parent = current.parent()?;
        if parent == current {
            return None;
        }
        current = parent.to_path_buf();
    }
}

fn file_modified_time(path: &Path) -> Result<Option<SystemTime>, String> {
    std::fs::metadata(path)
        .map_err(|e| format!("failed to stat '{}': {}", path.display(), e))?
        .modified()
        .map(Some)
        .map_err(|e| {
            format!(
                "failed to read modified time for '{}': {}",
                path.display(),
                e
            )
        })
}

fn resolve_dep_paths(root_dir: &Path, deps: &[String]) -> Vec<PathBuf> {
    deps.iter()
        .map(|dep| {
            let path = Path::new(dep);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                root_dir.join(path)
            }
        })
        .collect()
}

fn analyze_document_text(
    text: &str,
    project_defs: &[Expression],
    std_defs: &[Expression],
    base_env: &TypeEnv,
    base_next_id: u64,
    global_signatures: &HashMap<String, String>,
    global_effects: &HashMap<String, EffectFlags>,
    std_fallback_names: &HashSet<String>,
) -> DocAnalysis {
    if uses_syntax_only_directive(text) {
        return DocAnalysis::syntax_only(text);
    }
    if text.trim().is_empty() {
        return DocAnalysis {
            text: text.to_string(),
            syntax_only: false,
            diagnostics: Vec::new(),
            symbol_types: HashMap::new(),
            let_binding_types: HashMap::new(),
            let_binding_effects: HashMap::new(),
            let_binding_external_impure: HashMap::new(),
            user_bound_symbols: HashSet::new(),
            form_scoped_symbols: Vec::new(),
        };
    }

    let mut diagnostics = Vec::new();
    let mut symbol_types_raw: HashMap<String, Type> = HashMap::new();
    let mut let_binding_types_raw: HashMap<String, Type> = HashMap::new();
    let mut let_binding_effects: HashMap<String, EffectFlags> = HashMap::new();
    let mut let_binding_external_impure: HashMap<String, bool> = HashMap::new();
    let mut user_bound_symbols = HashSet::new();
    let mut form_scoped_symbols = Vec::new();
    let analysis_source = strip_comment_bodies_preserve_newlines(text);
    let parsed_exprs = parse_user_exprs_for_symbol_collection(&analysis_source);
    if let Some(exprs) = &parsed_exprs {
        collect_user_bound_symbols_from_exprs(exprs, &mut user_bound_symbols);
    }
    let parsed_form_count = parsed_exprs
        .as_ref()
        .map(|exprs| exprs.len())
        .unwrap_or_else(|| top_level_form_ranges(text).len());
    let user_form_count =
        native_core::desugared_user_form_count(&analysis_source).unwrap_or(parsed_form_count);

    let mut lib_defs = std_defs.to_vec();
    lib_defs.extend(project_defs.iter().cloned());
    let program = match que::parser::merge_std_and_program(&analysis_source, lib_defs.clone()) {
        Ok(expr) => expr,
        Err(primary_err) => {
            let repaired = repair_source_for_analysis(&analysis_source);
            match que::parser::merge_std_and_program(&repaired, lib_defs) {
                Ok(expr) => expr,
                Err(_) => {
                    diagnostics.extend(make_error_diagnostic(text, primary_err, None, None));
                    return DocAnalysis {
                        text: text.to_string(),
                        syntax_only: false,
                        diagnostics,
                        symbol_types: HashMap::new(),
                        let_binding_types: HashMap::new(),
                        let_binding_effects: HashMap::new(),
                        let_binding_external_impure: HashMap::new(),
                        user_bound_symbols,
                        form_scoped_symbols,
                    };
                }
            }
        }
    };

    match infer_with_builtins_typed_lsp_all(
        &program,
        (base_env.clone(), base_next_id),
        user_form_count,
    ) {
        Ok((_typ, typed)) => {
            let analysis_directive = que::lsp_native_core::static_analysis_directive(text);
            if !matches!(
                analysis_directive,
                que::lsp_native_core::StaticAnalysisDirective::Off
            ) {
                let analysis_form_count =
                    que::lsp_native_core::desugared_user_form_count(&analysis_source)
                        .unwrap_or(user_form_count);
                for finding in que::static_analysis::analyze_user_program_diagnostics_detailed(
                    &typed,
                    analysis_form_count,
                ) {
                    diagnostics.extend(make_static_analysis_diagnostic(
                        text,
                        finding,
                        matches!(
                            analysis_directive,
                            que::lsp_native_core::StaticAnalysisDirective::Errors
                        ),
                    ));
                }
            }
            collect_hover_type_data(
                text,
                user_form_count,
                &typed,
                global_effects,
                &mut symbol_types_raw,
                &mut let_binding_types_raw,
                &mut let_binding_effects,
                &mut let_binding_external_impure,
                &mut form_scoped_symbols,
            );
        }
        Err(errors) => {
            // `lsp_all` deliberately rolls a bad top-level form back so later
            // diagnostics do not cascade. For hover, also keep the fail-fast
            // inference tree: it contains every type discovered before the
            // failing constraint, including local names inside that form.
            if let Err(partial_error) = infer_with_builtins_typed_lsp(
                &program,
                (base_env.clone(), base_next_id),
                user_form_count,
            ) {
                if let Some(typed) = partial_error.partial_typed_ast {
                    collect_hover_type_data(
                        text,
                        user_form_count,
                        &typed,
                        global_effects,
                        &mut symbol_types_raw,
                        &mut let_binding_types_raw,
                        &mut let_binding_effects,
                        &mut let_binding_external_impure,
                        &mut form_scoped_symbols,
                    );
                }
            }
            let mut candidate_symbols = user_bound_symbols.clone();
            candidate_symbols.extend(global_signatures.keys().cloned());
            candidate_symbols.extend(std_fallback_names.iter().cloned());
            candidate_symbols.extend(symbol_types_raw.keys().cloned());
            candidate_symbols.extend(let_binding_types_raw.keys().cloned());
            for err in errors {
                let message_with_suggestions = native_core::append_undefined_variable_suggestions(
                    &err.message,
                    candidate_symbols.iter().map(|s| s.as_str()),
                    3,
                );
                diagnostics.extend(make_error_diagnostic(
                    text,
                    message_with_suggestions,
                    err.scope.as_ref(),
                    err.snippet.as_deref(),
                ));
            }
        }
    }

    let symbol_types: HashMap<String, String> = symbol_types_raw
        .into_iter()
        .map(|(name, typ)| (name, normalize_signature(&typ.to_string())))
        .collect();
    let let_binding_types: HashMap<String, String> = let_binding_types_raw
        .into_iter()
        .map(|(name, typ)| (name, normalize_signature(&typ.to_string())))
        .collect();

    DocAnalysis {
        text: text.to_string(),
        syntax_only: false,
        diagnostics,
        symbol_types,
        let_binding_types,
        let_binding_effects,
        let_binding_external_impure,
        user_bound_symbols,
        form_scoped_symbols,
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_hover_type_data(
    text: &str,
    user_form_count: usize,
    typed: &TypedExpression,
    global_effects: &HashMap<String, EffectFlags>,
    symbol_types: &mut HashMap<String, Type>,
    let_binding_types: &mut HashMap<String, Type>,
    let_binding_effects: &mut HashMap<String, EffectFlags>,
    let_binding_external_impure: &mut HashMap<String, bool>,
    form_scoped_symbols: &mut Vec<FormScopedAnalysis>,
) {
    collect_let_binding_external_impurity(typed, let_binding_external_impure);
    for form in extract_user_top_level_typed_forms(typed, user_form_count) {
        collect_symbol_types(form, symbol_types);
        collect_let_binding_types(form, let_binding_types);
        collect_let_binding_effects(form, let_binding_effects, global_effects);
    }
    *form_scoped_symbols = build_form_scoped_analyses(text, user_form_count, typed, global_effects);
}

fn parse_user_exprs_for_symbol_collection(text: &str) -> Option<Vec<Expression>> {
    native_core::parse_user_exprs_for_symbol_collection(text)
}

fn strip_comment_bodies_preserve_newlines(text: &str) -> String {
    native_core::strip_comment_bodies_preserve_newlines(text)
}

fn analyze_document_text_safe(
    text: &str,
    project_defs: &[Expression],
    std_defs: &[Expression],
    base_env: &TypeEnv,
    base_next_id: u64,
    global_signatures: &HashMap<String, String>,
    global_effects: &HashMap<String, EffectFlags>,
    std_fallback_names: &HashSet<String>,
) -> DocAnalysis {
    match catch_unwind(AssertUnwindSafe(|| {
        analyze_document_text(
            text,
            project_defs,
            std_defs,
            base_env,
            base_next_id,
            global_signatures,
            global_effects,
            std_fallback_names,
        )
    })) {
        Ok(analysis) => analysis,
        Err(payload) => {
            let message = format!(
                "Internal parser/inference error: {}",
                panic_payload_to_string(payload)
            );
            DocAnalysis {
                text: text.to_string(),
                syntax_only: false,
                diagnostics: make_error_diagnostic(text, message, None, None),
                symbol_types: HashMap::new(),
                let_binding_types: HashMap::new(),
                let_binding_effects: HashMap::new(),
                let_binding_external_impure: HashMap::new(),
                user_bound_symbols: HashSet::new(),
                form_scoped_symbols: Vec::new(),
            }
        }
    }
}

fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        return (*msg).to_string();
    }
    if let Some(msg) = payload.downcast_ref::<String>() {
        return msg.clone();
    }
    "unknown panic".to_string()
}

fn build_form_scoped_analyses(
    text: &str,
    user_form_count: usize,
    typed_program: &TypedExpression,
    global_effects: &HashMap<String, EffectFlags>,
) -> Vec<FormScopedAnalysis> {
    if user_form_count == 0 {
        return Vec::new();
    }

    let form_ranges = top_level_form_ranges(text);
    let typed_user_forms = extract_user_top_level_typed_forms(typed_program, user_form_count);
    let expansion_counts = native_core::desugared_top_level_form_counts(text)
        .unwrap_or_else(|| (1..=form_ranges.len()).collect());
    if form_ranges.is_empty() || typed_user_forms.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(form_ranges.len());
    let mut first_typed_form = 0usize;
    for (range, cumulative_end) in form_ranges.into_iter().zip(expansion_counts) {
        let end_typed_form = cumulative_end.min(typed_user_forms.len());
        if end_typed_form <= first_typed_form {
            continue;
        }
        let mut raw_symbols: HashMap<String, Type> = HashMap::new();
        let mut raw_occurrences: HashMap<String, Vec<Type>> = HashMap::new();
        let mut raw_let_bindings: HashMap<String, Type> = HashMap::new();
        let mut let_binding_effects = HashMap::new();
        let mut let_binding_external_impure = HashMap::new();
        for typed_form in &typed_user_forms[first_typed_form..end_typed_form] {
            collect_symbol_types(typed_form, &mut raw_symbols);
            native_core::collect_symbol_type_occurrences(typed_form, &mut raw_occurrences);
            collect_let_binding_types(typed_form, &mut raw_let_bindings);
            collect_let_binding_effects(typed_form, &mut let_binding_effects, global_effects);
            collect_let_binding_external_impurity(typed_form, &mut let_binding_external_impure);
        }
        let symbol_types = raw_symbols
            .into_iter()
            .map(|(name, typ)| (name, normalize_signature(&typ.to_string())))
            .collect();
        let let_binding_types = raw_let_bindings
            .into_iter()
            .map(|(name, typ)| (name, normalize_signature(&typ.to_string())))
            .collect();
        out.push(FormScopedAnalysis {
            range,
            symbol_types,
            symbol_occurrence_types: raw_occurrences
                .into_iter()
                .map(|(name, types)| {
                    (
                        name,
                        types
                            .into_iter()
                            .map(|typ| normalize_signature(&typ.to_string()))
                            .collect(),
                    )
                })
                .collect(),
            let_binding_types,
            let_binding_effects,
            let_binding_external_impure,
        });
        first_typed_form = end_typed_form;
    }

    out
}

fn extract_user_top_level_typed_forms<'a>(
    typed_program: &'a TypedExpression,
    user_form_count: usize,
) -> Vec<&'a TypedExpression> {
    if let Expression::Apply(_) = &typed_program.expr {
        if typed_program.children.len() <= 1 {
            return Vec::new();
        }

        let forms = &typed_program.children[1..];
        let start = forms.len().saturating_sub(user_form_count);
        return forms[start..].iter().collect();
    }

    Vec::new()
}

fn top_level_form_ranges(text: &str) -> Vec<Range> {
    native_core::top_level_form_ranges(text)
        .into_iter()
        .map(from_core_range)
        .collect()
}

fn repair_source_for_analysis(text: &str) -> String {
    native_core::repair_source_for_analysis(text)
}

fn collect_user_bound_symbols_from_exprs(exprs: &[Expression], out: &mut HashSet<String>) {
    native_core::collect_user_bound_symbols_from_exprs(exprs, out)
}

fn collect_symbol_types(node: &TypedExpression, symbols: &mut HashMap<String, Type>) {
    native_core::collect_symbol_types(node, symbols)
}

fn make_error_diagnostic(
    text: &str,
    message: String,
    scope: Option<&InferErrorScope>,
    snippet: Option<&str>,
) -> Vec<Diagnostic> {
    let normalized_message = native_core::normalize_diagnostic_message(&message);
    let inferred_ranges = infer_error_ranges(text, &message, scope, snippet);
    let display_message = if !inferred_ranges.is_empty() {
        diagnostic_summary_without_snippet(&normalized_message)
    } else {
        normalized_message
    };

    let ranges = if inferred_ranges.is_empty() {
        vec![full_range(text)]
    } else {
        inferred_ranges
    };

    ranges
        .into_iter()
        .map(|range| Diagnostic {
            range,
            severity: Some(DiagnosticSeverity::ERROR),
            message: display_message.clone(),
            source: Some("que".to_string()),
            ..Diagnostic::default()
        })
        .collect()
}

fn make_static_analysis_diagnostic(
    text: &str,
    finding: que::static_analysis::StaticAnalysisDiagnostic,
    is_error: bool,
) -> Vec<Diagnostic> {
    let message = finding.message;
    let source_occurrence = finding.source_occurrence;
    let source_snippet = finding.source_snippet;
    let snippet = native_core::static_analysis_diagnostic_snippet(&message);
    let display_message = native_core::static_analysis_diagnostic_summary(&message);
    let precise_ranges = native_core::static_analysis_diagnostic_ranges_for_origin(
        text,
        &message,
        finding.user_form_index,
        source_occurrence,
        source_snippet.as_deref(),
    );
    let mut diagnostics = if precise_ranges.is_empty() {
        make_error_diagnostic(text, display_message.clone(), None, snippet.as_deref())
    } else {
        precise_ranges
            .into_iter()
            .map(|range| Diagnostic {
                range: from_core_range(range),
                severity: Some(if is_error {
                    DiagnosticSeverity::ERROR
                } else {
                    DiagnosticSeverity::WARNING
                }),
                message: display_message.clone(),
                source: Some("que static analysis".to_string()),
                ..Diagnostic::default()
            })
            .collect()
    };
    for diagnostic in &mut diagnostics {
        diagnostic.severity = Some(if is_error {
            DiagnosticSeverity::ERROR
        } else {
            DiagnosticSeverity::WARNING
        });
        diagnostic.source = Some("que static analysis".to_string());
    }
    diagnostics
}

fn diagnostic_summary_without_snippet(message: &str) -> String {
    native_core::diagnostic_summary_without_snippet(message)
}

fn infer_error_ranges(
    text: &str,
    message: &str,
    scope: Option<&InferErrorScope>,
    snippet: Option<&str>,
) -> Vec<Range> {
    native_core::infer_error_ranges(text, message, scope, snippet)
        .into_iter()
        .map(from_core_range)
        .collect()
}

fn find_matching_paren_byte(text: &str, open_idx: usize) -> Option<usize> {
    native_core::find_matching_paren_byte(text, open_idx)
}

fn full_range(text: &str) -> Range {
    from_core_range(native_core::full_range(text))
}

fn position_to_byte_offset(text: &str, position: Position) -> Option<usize> {
    native_core::position_to_byte_offset(text, to_core_position(position))
}

fn range_contains_position(range: &Range, position: Position) -> bool {
    position_at_or_after(position, range.start) && position_before(position, range.end)
}

fn position_at_or_after(a: Position, b: Position) -> bool {
    a.line > b.line || (a.line == b.line && a.character >= b.character)
}

fn position_before(a: Position, b: Position) -> bool {
    a.line < b.line || (a.line == b.line && a.character < b.character)
}

fn kind_for_signature(signature: &str) -> CompletionItemKind {
    if signature.contains("->") {
        CompletionItemKind::FUNCTION
    } else {
        CompletionItemKind::CONSTANT
    }
}

fn extend_literal_completion_items(items: &mut Vec<CompletionItem>) {
    for (label, detail) in [("true", "Bool"), ("false", "Bool"), ("nil", "()")] {
        items.push(CompletionItem {
            label: label.to_string(),
            kind: Some(CompletionItemKind::CONSTANT),
            detail: Some(detail.to_string()),
            ..CompletionItem::default()
        });
    }
}

fn completion_matches_prefix(label: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    if label.starts_with(prefix) {
        return true;
    }
    if prefix.contains('/') {
        return false;
    }
    label
        .rsplit('/')
        .next()
        .map(|segment| segment.starts_with(prefix))
        .unwrap_or(false)
}

fn completion_prefix_and_range(text: &str, position: Position) -> Option<(String, Range)> {
    let prefix = native_core::symbol_prefix_at_position(text, to_core_position(position))?;
    let prefix_len = prefix.chars().count() as u32;
    if prefix_len > position.character {
        return None;
    }
    Some((
        prefix,
        Range::new(
            Position::new(position.line, position.character - prefix_len),
            position,
        ),
    ))
}

fn apply_completion_replace_range(items: &mut [CompletionItem], range: Range) {
    for item in items {
        let new_text = item
            .insert_text
            .clone()
            .unwrap_or_else(|| item.label.clone());
        item.text_edit = Some(CompletionTextEdit::Edit(TextEdit { range, new_text }));
        item.insert_text = None;
    }
}

fn should_hide_completion_symbol(symbol: &str) -> bool {
    symbol.starts_with('_') || symbol.starts_with("std/")
}

fn symbol_at_position(text: &str, position: Position) -> Option<(String, Range)> {
    native_core::symbol_at_position(text, to_core_position(position))
        .map(|(symbol, range)| (symbol, from_core_range(range)))
}

fn is_standalone_symbol_expr_at_range(text: &str, range: Range, symbol: &str) -> bool {
    native_core::is_standalone_symbol_expr_at_range(text, to_core_range(range), symbol)
}

fn is_let_binding_name_at_position(text: &str, symbol_range: Range, symbol: &str) -> bool {
    let Some(symbol_start) = position_to_byte_offset(text, symbol_range.start) else {
        return false;
    };
    let Some(symbol_end) = position_to_byte_offset(text, symbol_range.end) else {
        return false;
    };
    let Some(open) = find_enclosing_open_paren_before(text, symbol_start) else {
        return false;
    };
    let Some(close) = find_matching_paren_byte(text, open) else {
        return false;
    };
    if symbol_end > close + 1 {
        return false;
    }

    let Some((head, _head_start, _head_end, after_head)) =
        read_top_level_atom_token_in_list(text, open + 1, close)
    else {
        return false;
    };
    if head != "let" && head != "letrec" && head != "mut" {
        return false;
    }

    let Some((name, name_start, name_end, _)) =
        read_top_level_atom_token_in_list(text, after_head, close)
    else {
        return false;
    };

    name == symbol && name_start == symbol_start && name_end == symbol_end
}

fn find_enclosing_open_paren_before(text: &str, target: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let end = target.min(bytes.len());
    let mut stack: Vec<(u8, usize)> = Vec::new();
    let mut i = 0usize;
    let mut in_string = false;
    let mut in_comment = false;

    while i < end {
        let b = bytes[i];
        if in_comment {
            if b == b'\n' {
                in_comment = false;
            }
            i += 1;
            continue;
        }

        if !in_string && b == b';' {
            in_comment = true;
            i += 1;
            continue;
        }

        if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_string = !in_string;
            i += 1;
            continue;
        }

        if in_string {
            i += 1;
            continue;
        }

        match b {
            b'(' | b'[' => stack.push((b, i)),
            b')' | b']' => {
                let _ = stack.pop();
            }
            _ => {}
        }
        i += 1;
    }

    for (ch, idx) in stack.iter().rev() {
        if *ch == b'(' {
            return Some(*idx);
        }
    }
    None
}

fn read_top_level_atom_token_in_list(
    text: &str,
    mut i: usize,
    list_close: usize,
) -> Option<(String, usize, usize, usize)> {
    let bytes = text.as_bytes();
    i = skip_ws_and_comments(text, i, list_close);
    if i >= list_close || i >= bytes.len() {
        return None;
    }

    if matches!(bytes[i], b'(' | b')' | b'[' | b']' | b'"') {
        return None;
    }

    let start = i;
    while i < list_close && i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() || matches!(b, b';' | b'(' | b')' | b'[' | b']' | b'"') {
            break;
        }
        i += 1;
    }
    if i <= start {
        return None;
    }

    let token = text.get(start..i)?.to_string();
    let next = skip_ws_and_comments(text, i, list_close);
    Some((token, start, i, next))
}

fn skip_ws_and_comments(text: &str, mut i: usize, end: usize) -> usize {
    let bytes = text.as_bytes();
    while i < end && i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes[i] == b';' {
            while i < end && i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        break;
    }
    i
}

fn application_signature_context(text: &str, position: Position) -> Option<(String, usize)> {
    let cursor = position_to_byte_offset(text, position)?;
    let open = find_enclosing_open_paren_before(text, cursor)?;
    let (head, _start, head_end, after_head) =
        read_top_level_atom_token_in_list(text, open + 1, cursor)?;
    if cursor < head_end {
        return None;
    }
    Some((head, active_application_argument(text, after_head, cursor)))
}

fn signature_label_and_parameters(
    symbol: &str,
    signature: &str,
) -> (String, Vec<ParameterInformation>) {
    let label = format!("{symbol} : {signature}");
    let signature_offset = label.len() - signature.len();
    let mut start = 0usize;
    let mut end = signature.len();
    if signature.starts_with('(') && signature.ends_with(')') {
        start += 1;
        end -= 1;
    }

    let bytes = signature.as_bytes();
    let mut depth = 0i32;
    let mut segment_start = start;
    let mut ranges = Vec::new();
    let mut i = start;
    while i + 1 < end {
        match bytes[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'-' if bytes[i + 1] == b'>' && depth == 0 => {
                let mut left = segment_start;
                let mut right = i;
                while left < right && bytes[left].is_ascii_whitespace() {
                    left += 1;
                }
                while right > left && bytes[right - 1].is_ascii_whitespace() {
                    right -= 1;
                }
                ranges.push((left, right));
                segment_start = i + 2;
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }

    let parameters = ranges
        .into_iter()
        .map(|(start, end)| {
            let label_start = signature_offset + start;
            let label_end = signature_offset + end;
            ParameterInformation {
                label: ParameterLabel::LabelOffsets([
                    label[..label_start].encode_utf16().count() as u32,
                    label[..label_end].encode_utf16().count() as u32,
                ]),
                documentation: None,
            }
        })
        .collect();
    (label, parameters)
}

fn active_application_argument(text: &str, mut i: usize, end: usize) -> usize {
    let bytes = text.as_bytes();
    let mut forms = 0usize;
    let mut last_end = i;
    while i < end {
        i = skip_ws_and_comments(text, i, end);
        if i >= end {
            break;
        }
        let start = i;
        let mut stack = Vec::new();
        let mut in_string = false;
        let mut in_char = false;
        let mut in_comment = false;
        while i < end {
            let b = bytes[i];
            if in_comment {
                if b == b'\n' {
                    in_comment = false;
                }
                i += 1;
                continue;
            }
            if !in_string && !in_char && b == b';' {
                in_comment = true;
                i += 1;
                continue;
            }
            if !in_char && b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
                in_string = !in_string;
                i += 1;
                continue;
            }
            if !in_string && b == b'\'' && (i == 0 || bytes[i - 1] != b'\\') {
                in_char = !in_char;
                i += 1;
                continue;
            }
            if in_string || in_char {
                i += 1;
                continue;
            }
            match b {
                b'(' | b'[' | b'{' => stack.push(b),
                b')' | b']' | b'}' if !stack.is_empty() => {
                    stack.pop();
                    i += 1;
                    if stack.is_empty() {
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            if stack.is_empty() && i > start && b.is_ascii_whitespace() {
                break;
            }
            i += 1;
        }
        forms += 1;
        last_end = i;
    }
    if forms == 0 {
        0
    } else if skip_ws_and_comments(text, last_end, end) > last_end {
        forms
    } else {
        forms - 1
    }
}

fn literal_type_at_position(text: &str, position: Position) -> Option<(String, Range)> {
    native_core::literal_type_at_position(text, to_core_position(position))
        .map(|(literal_type, range)| (literal_type, from_core_range(range)))
}

fn format_literal_hover(text: &str, range: Range, literal_type: &str) -> String {
    native_core::format_literal_hover(text, to_core_range(range), literal_type)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_server_state() -> ServerState {
        let (connection, _peer) = Connection::memory();
        ServerState {
            connection,
            documents: HashMap::new(),
            core: RefCell::new(None),
            pending_changes: HashMap::new(),
            project_config_cache: RefCell::new(HashMap::new()),
            project_defs_cache: RefCell::new(HashMap::new()),
        }
    }

    #[test]
    fn completion_hides_internal_and_std_compatibility_symbols() {
        assert!(should_hide_completion_symbol("_internal"));
        assert!(should_hide_completion_symbol("std/vector/map"));
        assert!(!should_hide_completion_symbol("map"));
    }

    #[test]
    fn native_hover_reports_enum_equality_signature() {
        let state = test_server_state();
        let hover = state
            .hover_for_text("(enum Letter A B C)\n(=~ B C)", Position::new(1, 1))
            .expect("enum equality operator should have a hover");
        let HoverContents::Markup(markup) = hover.contents else {
            panic!("expected Markdown hover contents");
        };
        assert!(
            markup.value.contains("=~ : Enum -> Enum -> Bool"),
            "unexpected hover: {}",
            markup.value
        );
    }

    #[test]
    fn native_server_build_info_response_is_serializable() {
        let result = serde_json::to_value(ServerInfoResult {
            name: SERVER_NAME,
            version: server_build_info(),
        })
        .expect("server info response should serialize");

        assert_eq!(result["name"], SERVER_NAME);
        assert_eq!(result["version"], server_build_info());
    }

    #[test]
    fn native_hover_reports_enum_variant_types_in_declarations_and_match_arms() {
        let source = "(enum Direction Forward Down Up)\n(match Forward Forward 1 Down 2 Up 3)";
        let state = test_server_state();

        for position in [Position::new(0, 16), Position::new(1, 15)] {
            let hover = state
                .hover_for_text(source, position)
                .expect("enum variant should have a hover");
            let HoverContents::Markup(markup) = hover.contents else {
                panic!("expected Markdown hover contents");
            };
            assert!(
                markup.value.contains("Forward : Direction"),
                "unexpected hover: {}",
                markup.value
            );
        }
    }

    #[test]
    fn native_hover_reports_payload_constructor_and_pattern_field_types() {
        let source = "(enum Tree Empty (Node value Int left Tree right Tree))\n(let tree (Node 4 Empty Empty))\n(match tree Empty 0 (Node value left right) value)";
        let state = test_server_state();
        for (position, expected) in [
            (Position::new(1, 6), "tree : Tree"),
            (Position::new(1, 12), "Node : Int -> Tree -> Tree -> Tree"),
            (Position::new(2, 27), "value : Int"),
        ] {
            let hover = state
                .hover_for_text(source, position)
                .expect("payload enum hover");
            let HoverContents::Markup(markup) = hover.contents else {
                panic!("expected Markdown hover");
            };
            assert!(
                markup.value.contains(expected),
                "unexpected hover: {}",
                markup.value
            );
        }
    }

    #[test]
    fn native_hover_specializes_generic_constructor_per_occurrence() {
        let source = r#"(enum Maybe T Nope (Just value T))
(let a (Just 3))
(let b (Just "x"))
{(match a Nope 0 (Just n) n)
 (match b Nope "" (Just n) n)}"#;
        let state = test_server_state();
        for (line, expected) in [
            (1, "Just : Int -> (Maybe Int)"),
            (2, "Just : [Char] -> (Maybe [Char])"),
        ] {
            let hover = state
                .hover_for_text(source, Position::new(line, 10))
                .expect("generic constructor hover");
            let HoverContents::Markup(markup) = hover.contents else {
                panic!("expected Markdown hover");
            };
            assert!(
                markup.value.contains(expected),
                "unexpected hover: {}",
                markup.value
            );
        }
    }

    #[test]
    fn native_completions_include_payload_enum_constructor() {
        let state = test_server_state();
        let items = state.completion_items_for_text(
            "(enum Tree Empty (Node value Int left Tree right Tree))\nNo",
            Position::new(1, 2),
        );
        let item = items
            .iter()
            .find(|item| item.label == "Node")
            .expect("payload constructor should be offered as a completion");
        assert_eq!(item.detail.as_deref(), Some("Int -> Tree -> Tree -> Tree"));
        assert_eq!(item.kind, Some(CompletionItemKind::FUNCTION));
    }

    #[test]
    fn syntax_only_directive_disables_lsp_analysis_and_interaction() {
        let source = "; use-syntax-only!\n(this is deliberately not Calque)";
        let state = test_server_state();

        assert!(state.analyze_text(source).is_empty());
        assert!(state.hover_for_text(source, Position::new(1, 1)).is_none());
        assert!(state
            .completion_items_for_text(source, Position::new(1, 5))
            .is_empty());
        assert!(state.signature_for_text(source, "this", None).is_none());
    }

    #[test]
    fn native_hover_reports_enum_vector_let_binding_type() {
        let source = "(enum Direction Forward Down Up)\n(let commands [{Forward 5} {Down 5}])";
        let state = test_server_state();
        let hover = state
            .hover_for_text(source, Position::new(1, 5))
            .expect("enum vector binding should have a hover");
        let HoverContents::Markup(markup) = hover.contents else {
            panic!("expected Markdown hover contents");
        };
        assert!(
            markup.value.contains("commands : [{Direction Int}]"),
            "unexpected hover: {}",
            markup.value
        );
    }

    #[test]
    fn native_hover_indexes_bindings_and_parameters_in_a_multi_form_enum_program() {
        let source = r#"(enum Action North South East West Left Right Forward)

(let commands
  [{Forward 10}
   {North 3}
   {Forward 7}
   {Right 90}
   {Forward 11}])

(let rotate-right
  (lambda (degrees point)
    (let {x y} point)
    (cond
      (= (% degrees 360) 0) {x y}
      (= (% degrees 360) 90) {y (- 0 x)}
      (= (% degrees 360) 180) {(- 0 x) (- 0 y)}
      {(- 0 y) x})))

(let move1
  (lambda (state command)
    (let {pos heading} state)
    (let {x y} pos)
    (let {dx dy} heading)
    (let {action n} command)
    (match action
      North {{x (+ y n)} heading}
      South {{x (- y n)} heading}
      East {{(+ x n) y} heading}
      West {{(- x n) y} heading}
      Left {pos (rotate-right (- 360 n) heading)}
      Right {pos (rotate-right n heading)}
      Forward {{(+ x (* dx n)) (+ y (* dy n))} heading})))

(let {p1 heading}
  (reduce move1 {{0 0} {1 0}} commands))

(let move2
  (lambda (state command)
    (let {pos waypoint} state)
    (let {x y} pos)
    (let {wx wy} waypoint)
    (let {action n} command)
    (match action
      North {pos {wx (+ wy n)}}
      South {pos {wx (- wy n)}}
      East {pos {(+ wx n) wy}}
      West {pos {(- wx n) wy}}
      Left {pos (rotate-right (- 360 n) waypoint)}
      Right {pos (rotate-right n waypoint)}
      Forward {{(+ x (* wx n)) (+ y (* wy n))} waypoint})))

(let {p2 waypoint}
  (reduce move2 {{0 0} {10 1}} commands))

(let {x1 y1} p1)
(let {x2 y2} p2)
{(+ (abs x1) (abs y1)) (+ (abs x2) (abs y2))}"#;
        let state = test_server_state();
        let position_of = |needle: &str| {
            let offset = source.find(needle).expect("test symbol should exist");
            let prefix = &source[..offset];
            Position::new(
                prefix.lines().count().saturating_sub(1) as u32,
                prefix.lines().last().unwrap_or("").chars().count() as u32,
            )
        };

        for (needle, expected) in [
            ("commands", "commands : [{Action Int}]"),
            (
                "rotate-right",
                "rotate-right : Int -> {Int Int} -> {Int Int}",
            ),
            ("degrees", "degrees : Int"),
            ("point", "point : {Int Int}"),
        ] {
            let hover = state
                .hover_for_text(source, position_of(needle))
                .unwrap_or_else(|| panic!("{needle} should have a hover"));
            let HoverContents::Markup(markup) = hover.contents else {
                panic!("expected Markdown hover contents");
            };
            assert!(
                markup.value.contains(expected),
                "unexpected hover for {needle}: {}",
                markup.value
            );
        }
    }

    #[test]
    fn completion_keeps_library_functions_when_document_has_local_bindings() {
        let state = test_server_state();
        let items = state.completion_items_for_text("(let xs [1 2 3])\nma", Position::new(1, 2));
        assert!(items.iter().any(|item| item.label == "map"), "{items:#?}");
    }

    #[test]
    fn literal_completions_have_concrete_constant_types() {
        let mut items = Vec::new();
        extend_literal_completion_items(&mut items);

        for (label, detail) in [("true", "Bool"), ("false", "Bool"), ("nil", "()")] {
            let item = items
                .iter()
                .find(|item| item.label == label)
                .expect("literal should be offered as a completion");
            assert_eq!(item.kind, Some(CompletionItemKind::CONSTANT));
            assert_eq!(item.detail.as_deref(), Some(detail));
        }
    }

    #[test]
    fn signature_context_tracks_lisp_application_arguments() {
        let text = "(+ 1 (* 2 3) value)";
        assert_eq!(
            application_signature_context(text, Position::new(0, 3)),
            Some(("+".to_string(), 0))
        );
        assert_eq!(
            application_signature_context(text, Position::new(0, 5)),
            Some(("+".to_string(), 1))
        );
        assert_eq!(
            application_signature_context(text, Position::new(0, 8)),
            Some(("*".to_string(), 0))
        );
        assert_eq!(
            application_signature_context(text, Position::new(0, 13)),
            Some(("+".to_string(), 2))
        );
    }

    #[test]
    fn signature_parameters_have_distinct_highlight_ranges() {
        let (label, parameters) = signature_label_and_parameters("+", "(Int -> Int -> Int)");
        assert_eq!(label, "+ : (Int -> Int -> Int)");
        assert_eq!(parameters.len(), 2);
        let ranges = parameters
            .iter()
            .map(|parameter| match parameter.label {
                ParameterLabel::LabelOffsets(offsets) => offsets,
                _ => panic!("parameter should use unambiguous offsets"),
            })
            .collect::<Vec<_>>();
        assert_eq!(&label[ranges[0][0] as usize..ranges[0][1] as usize], "Int");
        assert_eq!(&label[ranges[1][0] as usize..ranges[1][1] as usize], "Int");
        assert_ne!(ranges[0], ranges[1]);

        let (label, parameters) = signature_label_and_parameters("map", "((a -> b) -> [a] -> [b])");
        let ParameterLabel::LabelOffsets(first) = parameters[0].label else {
            panic!("parameter should use offsets");
        };
        assert_eq!(&label[first[0] as usize..first[1] as usize], "(a -> b)");
    }

    #[test]
    fn test_file_analysis_can_see_project_entry_definitions() {
        let root = std::env::temp_dir().join(format!("que-lsp-test-entry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("test project dir should be created");
        std::fs::write(root.join("que.toml"), "entry = \"main.que\"\ndeps = []\n")
            .expect("project config should be written");
        std::fs::write(
            root.join("main.que"),
            "(let fn (lambda (xs) (map square xs)))\n",
        )
        .expect("entry should be written");
        let test_path = root.join("main.test.que");
        let test_source = "[{ \"fn squares\" (Vector/equal? = (fn [1 2 3]) [1 4 9])}]\n";
        std::fs::write(&test_path, test_source).expect("test file should be written");

        let loaded = que::project::load_project_config_from_path(&root.join("que.toml"))
            .expect("project config should load");
        let mut project_defs = Vec::new();
        append_project_entry_definitions_for_test_doc(&mut project_defs, &loaded, &test_path)
            .expect("entry definitions should be loaded for test file");

        let core = build_lsp_core();
        let analysis = analyze_document_text_safe(
            test_source,
            &project_defs,
            &core.std_defs,
            &core.base_env,
            core.base_next_id,
            &core.global_signatures,
            &core.global_effects,
            &core.std_fallback_names,
        );
        let messages = analysis
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            !messages.contains("Undefined variable: fn"),
            "test file diagnostics should not report entry-defined fn as undefined: {}",
            messages
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    fn analyze_lsp_test_source(source: &str) -> DocAnalysis {
        let core = build_lsp_core_from_std_defs(current_source_std_definitions());
        analyze_document_text_safe(
            source,
            &[],
            &core.std_defs,
            &core.base_env,
            core.base_next_id,
            &core.global_signatures,
            &core.global_effects,
            &core.std_fallback_names,
        )
    }

    #[test]
    fn diagnostics_for_malformed_cell_macro_point_to_the_macro_call() {
        let source = "(let x (&mut 10))";
        let analysis = analyze_lsp_test_source(source);
        assert_eq!(analysis.diagnostics.len(), 1);
        let diagnostic = &analysis.diagnostics[0];
        assert!(
            diagnostic.message.contains("Macro '&mut' expected"),
            "unexpected diagnostic: {}",
            diagnostic.message
        );
        assert_eq!(diagnostic.range.start, Position::new(0, 7));
        assert_eq!(diagnostic.range.end, Position::new(0, 16));
    }

    #[test]
    fn macro_arity_errors_point_to_the_macro_call() {
        let source = "(letmacro one (lambda x x))\n(one 1 2)";
        let analysis = analyze_lsp_test_source(source);
        assert_eq!(analysis.diagnostics.len(), 1);
        let diagnostic = &analysis.diagnostics[0];
        assert!(diagnostic.message.contains("Macro 'one' expected"));
        assert_eq!(diagnostic.range.start, Position::new(1, 0));
        assert_eq!(diagnostic.range.end, Position::new(1, 9));
    }

    #[test]
    fn native_lsp_collects_independent_type_errors_without_cascades() {
        let source = r#"
            (let first (+ true 1))
            (let uses-first (+ first 1))
            (let second (missing-name 2))
        "#;
        let analysis = analyze_lsp_test_source(source);
        let messages = analysis
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>();

        assert_eq!(messages.len(), 2, "unexpected diagnostics: {messages:#?}");
        assert!(
            messages
                .iter()
                .any(|message| message.contains("expected Int but got Bool")),
            "missing first type error: {messages:#?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.contains("Undefined variable: missing-name")),
            "missing second type error: {messages:#?}"
        );
        assert!(
            !messages
                .iter()
                .any(|message| message.contains("Undefined variable: first")),
            "dependent error should be suppressed: {messages:#?}"
        );
    }

    #[test]
    fn native_hover_keeps_locally_inferred_types_in_a_bad_form() {
        let source = r#"(let valid-position?
  (lambda (entry)
    (let {lo hi letter password} entry)
    (let a (= (get (- lo 1) password) letter))
    (let b (= (get (- hi 1) password) letter))
    (not (= a b))))"#;
        let state = test_server_state();
        let position_of = |needle: &str, symbol_offset: usize| {
            let offset = source.find(needle).expect("test symbol should exist") + symbol_offset;
            let prefix = &source[..offset];
            Position::new(
                prefix.lines().count().saturating_sub(1) as u32,
                prefix.lines().last().unwrap_or("").chars().count() as u32,
            )
        };

        let analysis = state.analyze_text_for_doc_path(source, None);
        assert!(
            analysis
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("expected Int but got Bool")),
            "expected the Bool equality error: {:#?}",
            analysis.diagnostics
        );

        for (needle, symbol_offset, symbol, expected) in [
            ("lo ", 0, "lo", "lo : Int"),
            ("(let a ", 5, "a", "a : Bool"),
        ] {
            let hover = state
                .hover_for_text(source, position_of(needle, symbol_offset))
                .unwrap_or_else(|| panic!("{symbol} should have a hover"));
            let HoverContents::Markup(markup) = hover.contents else {
                panic!("expected Markdown hover contents");
            };
            assert!(
                markup.value.contains(expected),
                "unexpected hover for {symbol}: {}",
                markup.value
            );
        }
    }

    #[test]
    fn native_lsp_diagnostics_reject_specialized_named_generics() {
        let analysis = analyze_lsp_test_source(
            r#"(sig fn (T -> [T]))
(let fn (lambda (x) [3]))"#,
        );
        let messages = analysis
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>();
        assert!(
            messages.iter().any(|message| {
                message.contains("Signature mismatch for 'fn'")
                    && message.contains("generic T was forced to Int")
            }),
            "expected rigid generic diagnostic, got: {messages:#?}"
        );
    }

    #[test]
    fn generated_names_are_hidden_in_end_to_end_static_diagnostics() {
        let source = "; use-strict-warnings!\n(let f (lambda (xs)\n  (block\n    (let index 0)\n    (get index xs))))";
        let analysis = analyze_lsp_test_source(source);
        let warning = analysis
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.message.contains("index not proven safe"))
            .expect("expected static bounds warning");
        assert!(!warning.message.contains("__block_"));
        assert!(warning.message.contains("(get index xs)"));
        assert_eq!(warning.range.start.line, 4);
    }
}
