use crate::infer::infer_with_builtins_typed_lsp;
use crate::infer::{
    infer_with_builtins_typed, infer_with_builtins_typed_lsp_all, EffectFlags, InferErrorScope,
    TypedExpression,
};
use crate::lsp_native_core as native_core;
use crate::parser::{self, Expression};
use crate::types::{Type, TypeEnv};
#[cfg(feature = "compiler")]
use crate::wat;
use serde::Serialize;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use wasm_bindgen::prelude::wasm_bindgen;

const LSP_SERVER_NAME: &str = "Calque language server";

fn lsp_build_version() -> String {
    format!("{}+{}", env!("CARGO_PKG_VERSION"), env!("CALQUE_BUILD_ID"))
}

#[derive(Clone, Copy)]
struct Position {
    line: u32,
    character: u32,
}

#[derive(Clone, Copy)]
struct TextRange {
    start: Position,
    end: Position,
}

#[derive(Clone, Serialize)]
struct JsonPosition {
    line: u32,
    character: u32,
}

#[derive(Clone, Serialize)]
struct JsonRange {
    start: JsonPosition,
    end: JsonPosition,
}

#[derive(Clone, Serialize)]
struct JsonDiagnostic {
    message: String,
    severity: String,
    range: JsonRange,
}

#[derive(Serialize)]
struct JsonHover {
    contents: String,
    range: JsonRange,
}

#[derive(Serialize)]
struct JsonCompletionItem {
    label: String,
    detail: Option<String>,
    kind: String,
}

#[derive(Clone)]
struct DocAnalysis {
    diagnostics: Vec<JsonDiagnostic>,
    symbol_types: HashMap<String, String>,
    let_binding_effects: HashMap<String, EffectFlags>,
    let_binding_external_impure: HashMap<String, bool>,
    user_bound_symbols: HashSet<String>,
    form_scoped_symbols: Vec<FormScopedAnalysis>,
}

#[derive(Clone)]
struct CachedDocAnalysis {
    text: String,
    includes_static_analysis: bool,
    analysis: DocAnalysis,
}

#[derive(Clone)]
struct FormScopedAnalysis {
    range: TextRange,
    symbol_types: HashMap<String, String>,
    symbol_occurrence_types: HashMap<String, Vec<String>>,
}

struct WasmLspCore {
    std_defs: Vec<Expression>,
    base_env: TypeEnv,
    base_next_id: u64,
    global_signatures: HashMap<String, String>,
    global_effects: HashMap<String, EffectFlags>,
    std_fallback_names: HashSet<String>,
}

thread_local! {
    static LSP_CORE: RefCell<Option<WasmLspCore>> = const { RefCell::new(None) };
    static DOC_ANALYSIS_CACHE: RefCell<Option<CachedDocAnalysis>> = const { RefCell::new(None) };
    #[cfg(feature = "compiler")]
    static OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    #[cfg(feature = "compiler")]
    static STD: RefCell<parser::Expression> = RefCell::new(crate::baked::load_ast());
}

fn with_lsp_core<R>(f: impl FnOnce(&WasmLspCore) -> R) -> R {
    LSP_CORE.with(|cell| {
        if cell.borrow().is_none() {
            *cell.borrow_mut() = Some(build_lsp_core());
        }
        let core = cell.borrow();
        f(core.as_ref().expect("lsp core must be initialized"))
    })
}

fn build_lsp_core() -> WasmLspCore {
    let std_defs = load_std_definitions();
    let (base_env, base_next_id, global_signatures, global_effects) =
        build_base_environment(&std_defs);
    let mut std_fallback_names = collect_std_top_level_let_names(&std_defs);
    std_fallback_names.extend(global_signatures.keys().cloned());
    WasmLspCore {
        std_defs,
        base_env,
        base_next_id,
        global_signatures,
        global_effects,
        std_fallback_names,
    }
}

fn load_std_definitions() -> Vec<Expression> {
    native_core::load_std_definitions()
}

fn collect_std_top_level_let_names(std_defs: &[Expression]) -> HashSet<String> {
    native_core::collect_std_top_level_let_names(std_defs)
}

fn infer_standalone_std_symbol_signature(core: &WasmLspCore, symbol: &str) -> Option<String> {
    let program = parser::merge_std_and_program(symbol, core.std_defs.clone()).ok()?;
    let (typ, _typed) =
        infer_with_builtins_typed(&program, (core.base_env.clone(), core.base_next_id)).ok()?;
    Some(normalize_signature(&typ.to_string()))
}

/// Infer the concrete constructor signature for one source call.  Normal
/// hover collection obtains this from the typed expression tree; this small
/// fallback covers source-local generic enum declarations, whose declaration
/// syntax intentionally does not produce typed word occurrences.
fn inferred_enum_constructor_call_signature(
    core: &WasmLspCore,
    text: &str,
    symbol: &str,
    range: native_core::CoreRange,
) -> Option<String> {
    let (start, end) = native_core::direct_call_byte_range_at_range(text, symbol, range)?;
    let call = text.get(start..end)?;
    let probe_source = format!("{text}\n{call}");
    let program = parser::merge_std_and_program(&probe_source, core.std_defs.clone()).ok()?;
    let (result, _) =
        infer_with_builtins_typed(&program, (core.base_env.clone(), core.base_next_id)).ok()?;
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

fn analyze_document_text(
    text: &str,
    core: &WasmLspCore,
    includes_static_analysis: bool,
) -> DocAnalysis {
    if text.trim().is_empty() {
        return DocAnalysis {
            diagnostics: Vec::new(),
            symbol_types: HashMap::new(),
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
        collect_user_bound_symbols_from_exprs(&exprs, &mut user_bound_symbols);
    }
    let parsed_form_count = parsed_exprs
        .as_ref()
        .map(|exprs| exprs.len())
        .unwrap_or_else(|| top_level_form_ranges(text).len());
    let user_form_count =
        native_core::desugared_user_form_count(&analysis_source).unwrap_or(parsed_form_count);

    let program = match parser::merge_std_and_program(&analysis_source, core.std_defs.clone()) {
        Ok(expr) => expr,
        Err(primary_err) => {
            let repaired = repair_source_for_analysis(&analysis_source);
            match parser::merge_std_and_program(&repaired, core.std_defs.clone()) {
                Ok(expr) => expr,
                Err(_) => {
                    diagnostics.extend(make_error_diagnostic(text, primary_err, None, None));
                    return DocAnalysis {
                        diagnostics,
                        symbol_types: HashMap::new(),
                        let_binding_effects: HashMap::new(),
                        let_binding_external_impure: HashMap::new(),
                        user_bound_symbols,
                        form_scoped_symbols: Vec::new(),
                    };
                }
            }
        }
    };

    match infer_with_builtins_typed_lsp_all(
        &program,
        (core.base_env.clone(), core.base_next_id),
        user_form_count,
    ) {
        Ok((_typ, typed)) => {
            // `wasm_api` also builds into the small baked-library tool, which
            // intentionally excludes the WAT compiler.  Ownership validation
            // is available in every compiler-bearing host (CLI, LSP/AI Wasm),
            // while that minimal build retains type-only analysis.
            #[cfg(feature = "compiler")]
            if let Err(error) = crate::wat::validate_rc_cycles_typed(&typed) {
                diagnostics.extend(make_error_diagnostic(text, error, None, None));
            }
            let analysis_directive = native_core::static_analysis_directive(text);
            if includes_static_analysis
                && !matches!(analysis_directive, native_core::StaticAnalysisDirective::Off)
            {
                let analysis_form_count = native_core::desugared_user_form_count(&analysis_source)
                    .unwrap_or(user_form_count);
                for finding in crate::static_analysis::analyze_user_program_diagnostics_detailed(
                    &typed,
                    analysis_form_count,
                ) {
                    diagnostics.extend(make_static_analysis_diagnostic(
                        text,
                        finding,
                        matches!(
                            analysis_directive,
                            native_core::StaticAnalysisDirective::Errors
                        ),
                    ));
                }
            }
            collect_hover_type_data(
                text,
                user_form_count,
                &typed,
                core,
                &mut symbol_types_raw,
                &mut let_binding_types_raw,
                &mut let_binding_effects,
                &mut let_binding_external_impure,
                &mut form_scoped_symbols,
            );
        }
        Err(errors) => {
            // Keep the inferred prefix and locally-known types inside the
            // first bad form for hover. Diagnostics still come from the
            // recovery pass below, so independent later errors are preserved.
            if let Err(partial_error) = infer_with_builtins_typed_lsp(
                &program,
                (core.base_env.clone(), core.base_next_id),
                user_form_count,
            ) {
                if let Some(typed) = partial_error.partial_typed_ast {
                    collect_hover_type_data(
                        text,
                        user_form_count,
                        &typed,
                        core,
                        &mut symbol_types_raw,
                        &mut let_binding_types_raw,
                        &mut let_binding_effects,
                        &mut let_binding_external_impure,
                        &mut form_scoped_symbols,
                    );
                }
            }
            let mut candidate_symbols = user_bound_symbols.clone();
            candidate_symbols.extend(core.global_signatures.keys().cloned());
            candidate_symbols.extend(core.std_fallback_names.iter().cloned());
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

    for (name, typ) in let_binding_types_raw {
        match symbol_types_raw.get(&name) {
            Some(existing) => {
                if should_replace_type(existing, &typ) {
                    symbol_types_raw.insert(name, typ);
                }
            }
            None => {
                symbol_types_raw.insert(name, typ);
            }
        }
    }

    let symbol_types = symbol_types_raw
        .into_iter()
        .map(|(name, typ)| (name, normalize_signature(&typ.to_string())))
        .collect();

    DocAnalysis {
        diagnostics,
        symbol_types,
        let_binding_effects,
        let_binding_external_impure,
        user_bound_symbols,
        form_scoped_symbols,
    }
}

fn analyze_document_text_cached(
    text: &str,
    core: &WasmLspCore,
    includes_static_analysis: bool,
) -> DocAnalysis {
    DOC_ANALYSIS_CACHE.with(|cell| {
        if let Some(cached) = cell.borrow().as_ref() {
            if cached.text == text && cached.includes_static_analysis == includes_static_analysis {
                return cached.analysis.clone();
            }
        }

        let analysis = analyze_document_text(text, core, includes_static_analysis);
        *cell.borrow_mut() = Some(CachedDocAnalysis {
            text: text.to_string(),
            includes_static_analysis,
            analysis: analysis.clone(),
        });
        analysis
    })
}

#[wasm_bindgen]
pub fn lsp_diagnostics(text: String) -> String {
    with_lsp_core(|core| {
        let analysis = analyze_document_text_cached(&text, core, true);
        serde_json::to_string(&analysis.diagnostics).unwrap_or_else(|_| "[]".to_string())
    })
}

/// Parser, name-resolution, and type diagnostics without the slower
/// whole-program static verifier. Editor hosts use this while a document is
/// actively changing, then request `lsp_diagnostics` after an idle pause.
#[wasm_bindgen]
pub fn lsp_fast_diagnostics(text: String) -> String {
    with_lsp_core(|core| {
        let analysis = analyze_document_text_cached(&text, core, false);
        serde_json::to_string(&analysis.diagnostics).unwrap_or_else(|_| "[]".to_string())
    })
}

#[wasm_bindgen]
pub fn lsp_completions(text: String) -> String {
    lsp_completions_with_prefix(text, None)
}

#[wasm_bindgen]
pub fn lsp_completions_at(text: String, line: u32, character: u32) -> String {
    lsp_completions_with_prefix(text, Some(native_core::CorePosition { line, character }))
}

fn lsp_completions_with_prefix(
    text: String,
    position: Option<native_core::CorePosition>,
) -> String {
    with_lsp_core(|core| {
        let analysis = analyze_document_text_cached(&text, core, false);
        let prefix = position.and_then(|pos| native_core::symbol_prefix_at_position(&text, pos));
        let mut inferred_signatures: HashMap<String, String> = HashMap::new();
        for (name, signature) in &analysis.symbol_types {
            if should_hide_completion_symbol(name) {
                continue;
            }
            if analysis.user_bound_symbols.contains(name) {
                inferred_signatures.insert(name.clone(), signature.clone());
                continue;
            }

            if !core.global_signatures.contains_key(name) {
                inferred_signatures.insert(name.clone(), signature.clone());
            }
        }
        for (name, signature) in native_core::payload_enum_constructor_signatures_in_source(&text) {
            inferred_signatures.entry(name).or_insert(signature);
        }

        let mut items = Vec::new();
        for keyword in [
            "lambda",
            "if",
            "let",
            "letrec",
            "letmacro",
            "enum",
            "record",
            "sig",
            "requires",
            "ensures",
            "old",
            "match",
            "&mut",
            "apply",
            "mut",
            "do",
            "as",
            "alter!",
            "&alter!",
            "quote",
            "qq",
            "uq",
            "uqs",
            "gensym",
            "macroexpand",
            "macroexpand-1",
            "while",
            "vector",
            "string",
            "integers",
            "bools",
            "decimals",
            "strings",
            "tuple",
        ] {
            items.push(JsonCompletionItem {
                label: keyword.to_string(),
                detail: None,
                kind: "keyword".to_string(),
            });
        }
        for (label, detail) in [("true", "Bool"), ("false", "Bool"), ("nil", "()")] {
            items.push(JsonCompletionItem {
                label: label.to_string(),
                detail: Some(detail.to_string()),
                kind: "constant".to_string(),
            });
        }
        for (label, detail) in &inferred_signatures {
            let kind = if detail.contains("->") {
                "function"
            } else {
                "constant"
            };
            items.push(JsonCompletionItem {
                label: label.clone(),
                detail: Some(normalize_signature(detail)),
                kind: kind.to_string(),
            });
        }

        for name in &analysis.user_bound_symbols {
            if should_hide_completion_symbol(name) {
                continue;
            }
            if inferred_signatures.contains_key(name) {
                continue;
            }
            items.push(JsonCompletionItem {
                label: name.clone(),
                detail: None,
                kind: "symbol".to_string(),
            });
        }

        // Local bindings supplement rather than replace the global library.
        for name in &core.std_fallback_names {
            if should_hide_completion_symbol(name) {
                continue;
            }
            let detail = core.global_signatures.get(name).cloned();
            let kind = if detail.as_ref().map(|s| s.contains("->")).unwrap_or(true) {
                "function"
            } else {
                "constant"
            };
            items.push(JsonCompletionItem {
                label: name.clone(),
                detail: detail.as_ref().map(|sig| normalize_signature(sig)),
                kind: kind.to_string(),
            });
        }

        items.sort_by(|a, b| a.label.cmp(&b.label));
        items.dedup_by(|a, b| a.label == b.label);
        if let Some(prefix) = prefix {
            items.retain(|item| completion_matches_prefix(&item.label, &prefix));
        }

        serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string())
    })
}

#[wasm_bindgen]
pub fn lsp_hover(text: String, line: u32, character: u32) -> String {
    with_lsp_core(|core| {
        let analysis = analyze_document_text_cached(&text, core, false);
        let position = Position { line, character };

        if let Some((literal_type, range)) = literal_type_at_position(&text, position) {
            let contents = format_literal_hover(&text, range, &literal_type);
            let hover = JsonHover {
                contents,
                range: to_json_range(range),
            };
            return serde_json::to_string(&Some(hover)).unwrap_or_else(|_| "null".to_string());
        }

        let Some((symbol, range)) = symbol_at_position(&text, position) else {
            return "null".to_string();
        };

        let scoped_form = analysis
            .form_scoped_symbols
            .iter()
            .find(|form| range_contains_position(form.range, position));
        let occurrence_sig = scoped_form.and_then(|form| {
            let occurrences = form.symbol_occurrence_types.get(&symbol)?;
            let index = native_core::symbol_occurrence_index_in_range(
                &text,
                &symbol,
                to_core_range(range),
                to_core_range(form.range),
                occurrences.len(),
            )?;
            occurrences.get(index).cloned()
        });
        let scoped_sig = scoped_form
            .and_then(|form| form.symbol_types.get(&symbol))
            .cloned();
        let doc_sig = analysis.symbol_types.get(&symbol).cloned();
        let global_sig = core.global_signatures.get(&symbol).cloned();
        let enum_variant_sig = native_core::enum_variant_type_in_source(&text, &symbol);
        // A source-declared generic constructor needs its call-specific
        // instantiation. The recovery tree has no expression annotation for
        // enum declaration syntax, so infer this direct call as a fallback.
        // Pattern heads are not calls and simply leave this as `None`.
        let source_constructor_call_sig = enum_variant_sig.as_ref().and_then(|_| {
            inferred_enum_constructor_call_signature(core, &text, &symbol, to_core_range(range))
        });
        let std_fallback_sig = if analysis.user_bound_symbols.contains(&symbol) {
            None
        } else if core.std_fallback_names.contains(&symbol) {
            infer_standalone_std_symbol_signature(core, &symbol)
        } else {
            None
        };
        let type_info = if let Some(signature) = source_constructor_call_sig {
            Some(signature)
        } else if analysis.user_bound_symbols.contains(&symbol) {
            occurrence_sig.or(scoped_sig).or(doc_sig).or(global_sig)
        } else {
            if is_standalone_symbol_expr_at_range(&text, range, &symbol) {
                std_fallback_sig.or(global_sig).or(scoped_sig).or(doc_sig)
            } else {
                occurrence_sig
                    .or(scoped_sig)
                    .or(doc_sig)
                    .or(global_sig)
                    .or(std_fallback_sig)
            }
        }
        .or(enum_variant_sig);

        let Some(type_info) = type_info else {
            return "null".to_string();
        };
        let type_info = normalize_signature(&type_info);
        let symbol_effect = analysis
            .let_binding_effects
            .get(&symbol)
            .copied()
            .or_else(|| core.global_effects.get(&symbol).copied())
            .or_else(|| native_core::known_symbol_effect(&symbol));
        let symbol_external_impure = analysis.let_binding_external_impure.get(&symbol).copied();
        let effect_summary = if type_info.contains("->") {
            symbol_effect.and_then(|eff| {
                native_core::format_effect_flags_for_symbol(&symbol, eff, symbol_external_impure)
            })
        } else {
            None
        };
        let contents = if let Some(effect) = effect_summary {
            format!("{} : {} | effects: {}", symbol, type_info, effect)
        } else {
            format!("{} : {}", symbol, type_info)
        };

        let hover = JsonHover {
            contents,
            range: to_json_range(range),
        };
        serde_json::to_string(&Some(hover)).unwrap_or_else(|_| "null".to_string())
    })
}

/// Identifies the browser LSP artifact that supplied the current analysis.
/// Browser hosts can expose this in their own diagnostics/status UI to make a
/// stale Wasm bundle immediately visible.
#[wasm_bindgen]
pub fn lsp_build_info() -> String {
    format!("{} {}", LSP_SERVER_NAME, lsp_build_version())
}

fn to_json_range(range: TextRange) -> JsonRange {
    JsonRange {
        start: JsonPosition {
            line: range.start.line,
            character: range.start.character,
        },
        end: JsonPosition {
            line: range.end.line,
            character: range.end.character,
        },
    }
}

fn range_contains_position(range: TextRange, position: Position) -> bool {
    position_at_or_after(position, range.start) && position_before(position, range.end)
}

fn position_at_or_after(a: Position, b: Position) -> bool {
    a.line > b.line || (a.line == b.line && a.character >= b.character)
}

fn position_before(a: Position, b: Position) -> bool {
    a.line < b.line || (a.line == b.line && a.character < b.character)
}

fn to_core_position(position: Position) -> native_core::CorePosition {
    native_core::CorePosition {
        line: position.line,
        character: position.character,
    }
}

fn from_core_position(position: native_core::CorePosition) -> Position {
    Position {
        line: position.line,
        character: position.character,
    }
}

fn to_core_range(range: TextRange) -> native_core::CoreRange {
    native_core::CoreRange {
        start: to_core_position(range.start),
        end: to_core_position(range.end),
    }
}

fn from_core_range(range: native_core::CoreRange) -> TextRange {
    TextRange {
        start: from_core_position(range.start),
        end: from_core_position(range.end),
    }
}

fn should_hide_completion_symbol(symbol: &str) -> bool {
    symbol.starts_with('_') || symbol.starts_with("std/")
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

fn is_standalone_symbol_expr_at_range(text: &str, range: TextRange, symbol: &str) -> bool {
    native_core::is_standalone_symbol_expr_at_range(text, to_core_range(range), symbol)
}

fn parse_user_exprs_for_symbol_collection(text: &str) -> Option<Vec<Expression>> {
    native_core::parse_user_exprs_for_symbol_collection(text)
}

fn top_level_form_ranges(text: &str) -> Vec<TextRange> {
    native_core::top_level_form_ranges(text)
        .into_iter()
        .map(from_core_range)
        .collect()
}

fn strip_comment_bodies_preserve_newlines(text: &str) -> String {
    native_core::strip_comment_bodies_preserve_newlines(text)
}

fn repair_source_for_analysis(text: &str) -> String {
    native_core::repair_source_for_analysis(text)
}

fn collect_user_bound_symbols_from_exprs(exprs: &[Expression], out: &mut HashSet<String>) {
    native_core::collect_user_bound_symbols_from_exprs(exprs, out)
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
    crate::infer::collect_top_level_function_external_impurity(node, out)
}

fn collect_symbol_types(node: &TypedExpression, symbols: &mut HashMap<String, Type>) {
    native_core::collect_symbol_types(node, symbols)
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

#[allow(clippy::too_many_arguments)]
fn collect_hover_type_data(
    text: &str,
    user_form_count: usize,
    typed: &TypedExpression,
    core: &WasmLspCore,
    symbol_types: &mut HashMap<String, Type>,
    let_binding_types: &mut HashMap<String, Type>,
    let_binding_effects: &mut HashMap<String, EffectFlags>,
    let_binding_external_impure: &mut HashMap<String, bool>,
    form_scoped_symbols: &mut Vec<FormScopedAnalysis>,
) {
    collect_let_binding_external_impurity(typed, let_binding_external_impure);
    let typed_user_forms = extract_user_top_level_typed_forms(typed, user_form_count);
    for form in &typed_user_forms {
        collect_symbol_types(form, symbol_types);
        collect_let_binding_types(form, let_binding_types);
        collect_let_binding_effects(form, let_binding_effects, &core.global_effects);
    }

    let form_ranges = top_level_form_ranges(text);
    let expansion_counts = native_core::desugared_top_level_form_counts(text)
        .unwrap_or_else(|| (1..=form_ranges.len()).collect());
    *form_scoped_symbols = Vec::with_capacity(form_ranges.len());
    let mut first_typed_form = 0usize;
    for (range, cumulative_end) in form_ranges.into_iter().zip(expansion_counts) {
        let end_typed_form = cumulative_end.min(typed_user_forms.len());
        if end_typed_form <= first_typed_form {
            continue;
        }
        let mut raw_symbols: HashMap<String, Type> = HashMap::new();
        let mut raw_occurrences: HashMap<String, Vec<Type>> = HashMap::new();
        for typed_form in &typed_user_forms[first_typed_form..end_typed_form] {
            collect_symbol_types(typed_form, &mut raw_symbols);
            native_core::collect_symbol_type_occurrences(typed_form, &mut raw_occurrences);
        }
        form_scoped_symbols.push(FormScopedAnalysis {
            range,
            symbol_types: raw_symbols
                .into_iter()
                .map(|(name, typ)| (name, normalize_signature(&typ.to_string())))
                .collect(),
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
        });
        first_typed_form = end_typed_form;
    }
}

fn type_specificity_score(typ: &Type) -> i32 {
    match typ {
        Type::Var(_) => 0,
        Type::Int | Type::Dec | Type::Bool | Type::Char | Type::Unit | Type::Enum(_) => 1,
        Type::Record(record) => {
            2 + record
                .fields
                .iter()
                .map(|field| type_specificity_score(&field.typ))
                .sum::<i32>()
        }
        Type::List(inner) => 2 + type_specificity_score(inner),
        Type::Tuple(items) => 2 + items.iter().map(type_specificity_score).sum::<i32>(),
        Type::Function(a, b) => 3 + type_specificity_score(a) + type_specificity_score(b),
    }
}

fn should_replace_type(existing: &Type, candidate: &Type) -> bool {
    match (existing, candidate) {
        (Type::Var(_), Type::Var(_)) => false,
        (Type::Var(_), _) => true,
        (_, Type::Var(_)) => false,
        _ => type_specificity_score(candidate) > type_specificity_score(existing),
    }
}

fn normalize_signature(signature: &str) -> String {
    native_core::normalize_signature(signature)
}

fn make_error_diagnostic(
    text: &str,
    message: String,
    scope: Option<&InferErrorScope>,
    snippet: Option<&str>,
) -> Vec<JsonDiagnostic> {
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
        .map(|range| JsonDiagnostic {
            message: display_message.clone(),
            severity: "error".to_string(),
            range: to_json_range(range),
        })
        .collect()
}

fn static_analysis_ranges(
    text: &str,
    finding: &crate::static_analysis::StaticAnalysisDiagnostic,
) -> Vec<TextRange> {
    native_core::static_analysis_diagnostic_ranges_for_origin(
        text,
        &finding.message,
        finding.user_form_index,
        finding.source_occurrence,
        finding.source_snippet.as_deref(),
    )
    .into_iter()
    .map(from_core_range)
    .collect()
}

fn make_static_analysis_diagnostic(
    text: &str,
    finding: crate::static_analysis::StaticAnalysisDiagnostic,
    is_error: bool,
) -> Vec<JsonDiagnostic> {
    let precise_ranges = static_analysis_ranges(text, &finding);
    let snippet = native_core::static_analysis_diagnostic_snippet(&finding.message);
    let display_message = native_core::static_analysis_diagnostic_summary(&finding.message);
    let mut diagnostics = if precise_ranges.is_empty() {
        make_error_diagnostic(text, display_message.clone(), None, snippet.as_deref())
    } else {
        precise_ranges
            .into_iter()
            .map(|range| JsonDiagnostic {
                message: display_message.clone(),
                severity: if is_error { "error" } else { "warning" }.to_string(),
                range: to_json_range(range),
            })
            .collect()
    };
    for diagnostic in &mut diagnostics {
        diagnostic.severity = if is_error { "error" } else { "warning" }.to_string();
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
) -> Vec<TextRange> {
    native_core::infer_error_ranges(text, message, scope, snippet)
        .into_iter()
        .map(from_core_range)
        .collect()
}

fn full_range(text: &str) -> TextRange {
    from_core_range(native_core::full_range(text))
}

fn symbol_at_position(text: &str, position: Position) -> Option<(String, TextRange)> {
    native_core::symbol_at_position(text, to_core_position(position))
        .map(|(symbol, range)| (symbol, from_core_range(range)))
}

fn literal_type_at_position(text: &str, position: Position) -> Option<(String, TextRange)> {
    native_core::literal_type_at_position(text, to_core_position(position))
        .map(|(literal_type, range)| (literal_type, from_core_range(range)))
}

fn format_literal_hover(text: &str, range: TextRange, literal_type: &str) -> String {
    native_core::format_literal_hover(text, to_core_range(range), literal_type)
}

#[cfg(feature = "compiler")]
fn write_to_output(s: &str) -> *const u8 {
    OUTPUT.with(|buf| {
        let mut buf = buf.borrow_mut();
        buf.clear();
        buf.extend_from_slice(s.as_bytes());
        buf.as_ptr()
    })
}

#[cfg(feature = "compiler")]
fn format_scope_path(scope: Option<&InferErrorScope>) -> String {
    match scope {
        Some(meta) => {
            let lambda_path = if meta.lambda_path.is_empty() {
                "<root>".to_string()
            } else {
                meta.lambda_path
                    .iter()
                    .map(|idx| format!("#{}", idx))
                    .collect::<Vec<String>>()
                    .join(" -> ")
            };
            format!(
                "top_form={} lambda_path={}",
                meta.user_top_form, lambda_path
            )
        }
        None => "<none>".to_string(),
    }
}

#[cfg(feature = "compiler")]
fn format_basic_debug_error_report(
    phase: &str,
    source_text: &str,
    message: &str,
    scope: Option<&InferErrorScope>,
) -> String {
    let ranges = infer_error_ranges(source_text, message, scope, None);
    format_debug_error_report(phase, source_text, message, scope, &ranges)
}

#[cfg(feature = "compiler")]
fn format_debug_error_report(
    phase: &str,
    source_text: &str,
    message: &str,
    scope: Option<&InferErrorScope>,
    ranges: &[TextRange],
) -> String {
    let mut out = Vec::new();
    out.push(format!("debug.phase: {}", phase));
    out.push(format!("debug.error: {}", message));
    out.push(format!("debug.scope_path: {}", format_scope_path(scope)));
    out.push(
        "debug.location_explainer: location[i] ranges are in the original source file (not desugared), 1-based line:column; i=0 is the primary match.".to_string()
    );

    if ranges.is_empty() {
        out.push("location: <unresolved>".to_string());
    } else {
        for (idx, range) in ranges.iter().copied().take(8).enumerate() {
            out.push(format!(
                "location[{}]: {}:{} -> {}:{}",
                idx,
                range.start.line + 1,
                range.start.character + 1,
                range.end.line + 1,
                range.end.character + 1
            ));
            if let Some(line) = source_text.lines().nth(range.start.line as usize) {
                out.push(format!("location_line[{}]: {}", idx, line.trim_end()));
            }
        }
        if ranges.len() > 8 {
            out.push(format!("location_more: {}", ranges.len() - 8));
        }
    }

    out.join("\n")
}

#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn get_output_ptr() -> *const u8 {
    OUTPUT.with(|buf| buf.borrow().as_ptr())
}

#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn get_output_len() -> usize {
    OUTPUT.with(|buf| buf.borrow().len())
}

#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn wat(program: String) -> *const u8 {
    let result = STD.with(|std| {
        let std_ast = std.borrow();
        if let parser::Expression::Apply(items) = &*std_ast {
            let mut definitions = items[1..].to_vec();
            if let Err(error) =
                crate::externals::extend_with_browser_output_extern(&mut definitions)
            {
                return format!(
                    "3\\n{}",
                    format_basic_debug_error_report("browser-host", &program, &error, None)
                );
            }
            match parser::merge_std_and_program(&program, definitions) {
                Ok(wrapped_ast) => {
                    let analysis_source = strip_comment_bodies_preserve_newlines(&program);
                    let user_form_count = native_core::desugared_user_form_count(&analysis_source)
                        .or_else(|| {
                            parse_user_exprs_for_symbol_collection(&analysis_source)
                                .map(|exprs| exprs.len())
                        })
                        .unwrap_or_else(|| top_level_form_ranges(&program).len());
                    let infer_result = infer_with_builtins_typed_lsp(
                        &wrapped_ast,
                        crate::types::create_builtin_environment(TypeEnv::new()),
                        user_form_count,
                    );

                    match infer_result {
                        Ok((_typ, typed_ast)) => {
                            if matches!(
                                native_core::static_analysis_directive(&program),
                                native_core::StaticAnalysisDirective::Errors
                            ) {
                                let findings = crate::static_analysis::analyze_user_program_diagnostics_detailed(
                                    &typed_ast,
                                    user_form_count,
                                );
                                if let Some(finding) = findings.first() {
                                    let mut ranges = static_analysis_ranges(&program, finding);
                                    if ranges.is_empty() {
                                        ranges = infer_error_ranges(&program, &finding.message, None, None);
                                    }
                                    return format!(
                                        "3\n{}",
                                        format_debug_error_report(
                                            "static-analysis",
                                            &program,
                                            &format!(
                                                "static analysis found {} blocking {}: {}",
                                                findings.len(),
                                                if findings.len() == 1 { "error" } else { "errors" },
                                                native_core::static_analysis_diagnostic_summary(&finding.message),
                                            ),
                                            None,
                                            &ranges,
                                        )
                                    );
                                }
                            }
                            match wat::compile_program_to_wat_typed(&typed_ast) {
                                Ok(wat_src) => wat_src,
                                Err(err) => format!(
                                    "3\n{}",
                                    format_basic_debug_error_report(
                                        "wat-lowering",
                                        &program,
                                        &err,
                                        None
                                    )
                                ),
                            }
                        }
                        Err(err) => format!(
                            "3\n{}",
                            format_basic_debug_error_report(
                                "type-inference",
                                &program,
                                &err.message,
                                err.scope.as_ref()
                            )
                        ),
                    }
                }
                Err(err) => format!(
                    "2\n{}",
                    format_basic_debug_error_report("parse+desugar", &program, &err, None)
                ),
            }
        } else {
            "1\nNo expressions...".to_string()
        }
    });
    write_to_output(&result)
}

/// Formats source for browser and Node hosts without requiring the native CLI.
///
/// The normal wasm-bindgen `String` return ABI is intentionally avoided here:
/// small standalone hosts can use the same `get_output_ptr` / `get_output_len`
/// pair as `wat` and do not need generated JavaScript glue.
#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn ai_format(program: String) -> *const u8 {
    let result = match crate::formatter::format_source(&program) {
        Ok(source) => serde_json::json!({ "ok": true, "source": source }).to_string(),
        Err(error) => serde_json::json!({ "ok": false, "error": error }).to_string(),
    };
    write_to_output(&result)
}

/// Returns LSP diagnostics through the standalone-host output ABI.
#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn ai_diagnostics(text: String) -> *const u8 {
    // `lsp_diagnostics` deliberately repairs incomplete source so an editor
    // can still offer useful hovers and completions while a user is midway
    // through typing a form.  The standalone runner's `check` command is a
    // CI-style operation, though: it must not report an unterminated source
    // file as valid merely because the LSP can recover enough of it to infer
    // partial types.  Parse strictly first, then use the normal LSP analysis
    // only for syntactically complete programs.
    let parse_error =
        with_lsp_core(|core| parser::merge_std_and_program(&text, core.std_defs.clone()).err());
    let result = match parse_error {
        Some(error) => serde_json::to_string(&make_error_diagnostic(&text, error, None, None))
            .unwrap_or_else(|_| "[]".to_string()),
        None => lsp_diagnostics(text),
    };
    write_to_output(&result)
}

#[cfg(feature = "compiler")]
fn library_definition_name(expr: &Expression) -> Option<&str> {
    let Expression::Apply(items) = expr else {
        return None;
    };
    if let [Expression::Word(keyword), Expression::Word(_module), Expression::Word(_import), Expression::Word(name), ..] =
        &items[..]
    {
        if keyword == "extern" {
            return Some(name);
        }
    }
    if let [Expression::Word(keyword), Expression::Word(name), _, ..] = &items[..] {
        if matches!(keyword.as_str(), "let" | "letrec" | "letmacro" | "mut") {
            return Some(name);
        }
    }
    None
}

#[cfg(feature = "compiler")]
fn library_definition_kind(expr: &Expression) -> &'static str {
    match expr {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(keyword)) if keyword == "letmacro") => {
            "macro"
        }
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(keyword)) if keyword == "extern") => {
            "host import"
        }
        _ => "library",
    }
}

/// Lists the active standard-library API, including inferred types for regular
/// functions and an explicit kind for macros and host imports.  This is the
/// standalone equivalent of `que --lib types *`.
#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn ai_library_types() -> *const u8 {
    let result = with_lsp_core(|core| {
        let mut entries: HashMap<String, serde_json::Value> = HashMap::new();
        for (name, signature) in &core.global_signatures {
            if should_hide_completion_symbol(name) || name.starts_with("std/") {
                continue;
            }
            entries.insert(
                name.clone(),
                serde_json::json!({
                    "name": name,
                    "type": signature,
                    "kind": "built-in",
                }),
            );
        }
        // Definitions shadow primitives with the same name, just as they do
        // in the normal `que --lib` explorer.
        for definition in &core.std_defs {
            let Some(name) = library_definition_name(definition) else {
                continue;
            };
            if should_hide_completion_symbol(name) || name.starts_with("std/") {
                continue;
            }
            let kind = library_definition_kind(definition);
            let typ = if kind == "macro" {
                "<macro>".to_string()
            } else {
                core.global_signatures
                    .get(name)
                    .cloned()
                    .or_else(|| infer_standalone_std_symbol_signature(core, name))
                    .unwrap_or_else(|| "<built-in>".to_string())
            };
            entries.insert(
                name.to_string(),
                serde_json::json!({ "name": name, "type": typ, "kind": kind }),
            );
        }
        let mut values = entries.into_values().collect::<Vec<_>>();
        values.sort_by(|left, right| {
            left["name"]
                .as_str()
                .unwrap_or_default()
                .cmp(right["name"].as_str().unwrap_or_default())
        });
        serde_json::json!({ "ok": true, "items": values }).to_string()
    });
    write_to_output(&result)
}

/// Returns the canonical source form for a library definition.  This mirrors
/// `que --lib source NAME`, without requiring the caller to have a local
/// `que-lib.lisp` file.
#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn ai_library_source(name: String) -> *const u8 {
    let result = with_lsp_core(|core| {
        if let Some(definition) = core
            .std_defs
            .iter()
            .find(|definition| library_definition_name(definition) == Some(name.as_str()))
        {
            return serde_json::json!({
                "ok": true,
                "name": name,
                "kind": library_definition_kind(definition),
                "source": definition.to_lisp(),
            })
            .to_string();
        }
        if let Some(typ) = core.global_signatures.get(&name) {
            return serde_json::json!({
                "ok": true,
                "name": name,
                "kind": "built-in",
                "type": typ,
                "source": "<compiler/runtime built-in>",
            })
            .to_string();
        }
        serde_json::json!({
            "ok": false,
            "error": format!("library symbol '{}' not found", name),
        })
        .to_string()
    });
    write_to_output(&result)
}

/// Returns an LSP hover through the standalone-host output ABI.
#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn ai_hover(text: String, line: u32, character: u32) -> *const u8 {
    let result = lsp_hover(text, line, character);
    write_to_output(&result)
}

/// Produces the same static-analysis report used by `que explain`.
#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn ai_explain(program: String) -> *const u8 {
    let result = STD.with(|std| {
        let std_ast = std.borrow();
        let parser::Expression::Apply(items) = &*std_ast else {
            return serde_json::json!({
                "ok": false,
                "error": "embedded Calque standard library is malformed"
            })
            .to_string();
        };

        let mut definitions = items[1..].to_vec();
        if let Err(error) = crate::externals::extend_with_browser_output_extern(&mut definitions) {
            return serde_json::json!({
                "ok": false,
                "error": format_basic_debug_error_report("browser-host", &program, &error, None)
            })
            .to_string();
        }
        let wrapped_ast = match parser::merge_std_and_program(&program, definitions) {
            Ok(ast) => ast,
            Err(error) => return serde_json::json!({
                "ok": false,
                "error": format_basic_debug_error_report("parse+desugar", &program, &error, None)
            })
            .to_string(),
        };
        let analysis_source = strip_comment_bodies_preserve_newlines(&program);
        let user_form_count = parse_user_exprs_for_symbol_collection(&analysis_source)
            .as_ref()
            .map(|exprs| exprs.len())
            .unwrap_or_else(|| top_level_form_ranges(&program).len());
        let (_typ, typed_ast) = match infer_with_builtins_typed_lsp(
            &wrapped_ast,
            crate::types::create_builtin_environment(TypeEnv::new()),
            user_form_count,
        ) {
            Ok(result) => result,
            Err(error) => {
                return serde_json::json!({
                    "ok": false,
                    "error": format_basic_debug_error_report(
                        "type-inference",
                        &program,
                        &error.message,
                        error.scope.as_ref(),
                    )
                })
                .to_string()
            }
        };
        let wat =
            match wat::compile_program_to_split_wat_typed(&typed_ast) {
                Ok(wat) => wat,
                Err(error) => return serde_json::json!({
                    "ok": false,
                    "error": format_basic_debug_error_report("wat-lowering", &program, &error, None)
                })
                .to_string(),
            };
        let report = crate::explain::explain_program_with_effects_and_source(
            &typed_ast,
            &wat.user_wat,
            user_form_count,
            &Default::default(),
            Some(&program),
        );
        serde_json::json!({ "ok": true, "report": report }).to_string()
    });
    write_to_output(&result)
}

/// Compiles a program with the external WASI host ABI enabled.
///
/// This is intentionally separate from `wat`: browser hosts remain pure by
/// default, while Node hosts can choose to provide a directory-scoped WASI
/// implementation for `read!`, `write!`, stdin, terminal output, clock, and
/// random operations.
#[cfg(feature = "compiler")]
#[wasm_bindgen]
pub fn ai_wasi_wat(program: String, allow: String) -> *const u8 {
    let _host = wat::scoped_wasi_override("QUE_WASI_HOST", "1");
    // Keep this key aligned with `wasi_allow`.  The old `QUE_ALLOW` spelling
    // was not a recognized scoped override, so standalone hosts silently
    // compiled every WASI capability even when their `--allow` list omitted
    // it.
    let _allow = wat::scoped_wasi_override("QUE_WASI_ALLOW", &allow);
    wat(program)
}
