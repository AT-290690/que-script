use crate::lsp_core::{
    self, build_math_environment, collect_bound_symbols, format_literal_hover,
    literal_type_at_position, map_diagnostics_to_owlgebra, symbol_at_position,
    symbol_prefix_at_position, transpile_error_to_diagnostic, MATH_FUNCTION_SIGNATURES,
    OwlDiagnostic, QueDiagnostic,
};
use crate::transpile::{transpile_owlgebra_to_que, TranspileResult};
use que::infer::{infer_with_builtins_typed_lsp, TypedExpression};
use que::lsp_native_core as que_core;
use que::parser::{self, Expression};
use que::types::{Type, TypeEnv};
use serde::Serialize;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use wasm_bindgen::prelude::wasm_bindgen;

#[derive(Clone, Copy)]
struct Position {
    line: u32,
    character: u32,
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
    user_bound_symbols: HashSet<String>,
}

#[derive(Clone)]
struct CachedDocAnalysis {
    text: String,
    analysis: DocAnalysis,
}

struct WasmLspCore {
    base_env: TypeEnv,
    base_next_id: u64,
    global_signatures: HashMap<String, String>,
}

thread_local! {
    static LSP_CORE: RefCell<Option<WasmLspCore>> = const { RefCell::new(None) };
    static DOC_ANALYSIS_CACHE: RefCell<Option<CachedDocAnalysis>> = const { RefCell::new(None) };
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
    let (base_env, base_next_id, global_signatures) = build_math_environment();
    WasmLspCore {
        base_env,
        base_next_id,
        global_signatures,
    }
}

fn analyze_document_text(text: &str, core: &WasmLspCore) -> DocAnalysis {
    if text.trim().is_empty() {
        return DocAnalysis {
            diagnostics: Vec::new(),
            symbol_types: HashMap::new(),
            user_bound_symbols: HashSet::new(),
        };
    }

    let user_bound_symbols = collect_bound_symbols(text);

    let transpiled = match transpile_owlgebra_to_que(text) {
        Ok(result) => result,
        Err(err) => {
            let diag = transpile_error_to_diagnostic(err);
        return DocAnalysis {
            diagnostics: vec![to_json_diagnostic(&diag)],
            symbol_types: HashMap::new(),
            user_bound_symbols,
        };
        }
    };

    let mut diagnostics = Vec::new();
    let mut symbol_types_raw: HashMap<String, Type> = HashMap::new();

    let analysis_source = lsp_core::strip_line_comments_preserve_newlines(&transpiled.que_source);
    let user_form_count = transpiled.line_map.len();

    let program = match parser::merge_std_and_program(&analysis_source, Vec::new()) {
        Ok(expr) => expr,
        Err(primary_err) => {
            let diag = OwlDiagnostic {
                message: primary_err,
                range: que_core::full_range(text),
            };
            return DocAnalysis {
                diagnostics: vec![to_json_diagnostic(&diag)],
                symbol_types: HashMap::new(),
                user_bound_symbols,
            };
        }
    };

    match infer_with_builtins_typed_lsp(
        &program,
        (core.base_env.clone(), core.base_next_id),
        user_form_count,
    ) {
        Ok((_typ, typed)) => {
            for form in extract_user_top_level_typed_forms(&typed, user_form_count) {
                que_core::collect_symbol_types(form, &mut symbol_types_raw);
                que_core::collect_let_binding_types(form, &mut symbol_types_raw);
            }
        }
        Err(err) => {
            let mut candidate_symbols = user_bound_symbols.clone();
            candidate_symbols.extend(core.global_signatures.keys().cloned());
            candidate_symbols.extend(symbol_types_raw.keys().cloned());
            let message_with_suggestions = que_core::append_undefined_variable_suggestions(
                &err.message,
                candidate_symbols.iter().map(|s| s.as_str()),
                3,
            );
            let que_ranges = que_core::infer_error_ranges(
                &transpiled.que_source,
                &message_with_suggestions,
                err.scope.as_ref(),
            );
            let que_diags = if que_ranges.is_empty() {
                vec![QueDiagnostic {
                    message: que_core::diagnostic_summary_without_snippet(&message_with_suggestions),
                    que_line: 0,
                    que_col_start: 0,
                    que_col_end: 1,
                }]
            } else {
                que_ranges
                    .into_iter()
                    .map(|range| QueDiagnostic {
                        message: que_core::diagnostic_summary_without_snippet(
                            &message_with_suggestions,
                        ),
                        que_line: range.start.line,
                        que_col_start: range.start.character,
                        que_col_end: range.end.character,
                    })
                    .collect()
            };
            diagnostics = map_diagnostics_to_owlgebra(text, &transpiled.line_map, que_diags)
                .into_iter()
                .map(|d| to_json_diagnostic(&d))
                .collect();
        }
    }

    let symbol_types = symbol_types_raw
        .into_iter()
        .map(|(name, typ)| (name, que_core::normalize_signature(&typ.to_string())))
        .collect();

    DocAnalysis {
        diagnostics,
        symbol_types,
        user_bound_symbols,
    }
}

fn analyze_document_text_cached(text: &str, core: &WasmLspCore) -> DocAnalysis {
    DOC_ANALYSIS_CACHE.with(|cell| {
        if let Some(cached) = cell.borrow().as_ref() {
            if cached.text == text {
                return cached.analysis.clone();
            }
        }

        let analysis = analyze_document_text(text, core);
        *cell.borrow_mut() = Some(CachedDocAnalysis {
            text: text.to_string(),
            analysis: analysis.clone(),
        });
        analysis
    })
}

fn to_json_diagnostic(diag: &OwlDiagnostic) -> JsonDiagnostic {
    JsonDiagnostic {
        message: diag.message.clone(),
        severity: "error".to_string(),
        range: JsonRange {
            start: JsonPosition {
                line: diag.range.start.line,
                character: diag.range.start.character,
            },
            end: JsonPosition {
                line: diag.range.end.line,
                character: diag.range.end.character,
            },
        },
    }
}

fn to_core_position(position: Position) -> que_core::CorePosition {
    que_core::CorePosition {
        line: position.line,
        character: position.character,
    }
}

fn to_json_range(range: que_core::CoreRange) -> JsonRange {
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

fn completion_matches_prefix(label: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    label.starts_with(prefix)
}

#[wasm_bindgen]
pub fn lsp_diagnostics(text: String) -> String {
    with_lsp_core(|core| {
        let analysis = analyze_document_text_cached(&text, core);
        serde_json::to_string(&analysis.diagnostics).unwrap_or_else(|_| "[]".to_string())
    })
}

#[wasm_bindgen]
pub fn lsp_completions(text: String) -> String {
    lsp_completions_at(text, 0, 0)
}

#[wasm_bindgen]
pub fn lsp_completions_at(text: String, line: u32, character: u32) -> String {
    with_lsp_core(|core| {
        let analysis = analyze_document_text_cached(&text, core);
        let prefix = symbol_prefix_at_position(&text, to_core_position(Position { line, character }));
        let mut items = Vec::new();

        for (name, signature) in &analysis.symbol_types {
            if name.starts_with('_') {
                continue;
            }
            let kind = if signature.contains("->") {
                "function"
            } else {
                "constant"
            };
            items.push(JsonCompletionItem {
                label: name.clone(),
                detail: Some(que_core::normalize_signature(signature)),
                kind: kind.to_string(),
            });
        }

        for (name, signature) in MATH_FUNCTION_SIGNATURES {
            if analysis.symbol_types.contains_key(name) {
                continue;
            }
            let kind = if signature.contains("->") {
                "function"
            } else {
                "constant"
            };
            items.push(JsonCompletionItem {
                label: name.to_string(),
                detail: Some(que_core::normalize_signature(signature)),
                kind: kind.to_string(),
            });
        }

        for name in &analysis.user_bound_symbols {
            if analysis.symbol_types.contains_key(name) {
                continue;
            }
            items.push(JsonCompletionItem {
                label: name.clone(),
                detail: None,
                kind: "variable".to_string(),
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
        let analysis = analyze_document_text_cached(&text, core);
        let position = Position { line, character };

        if let Some((literal_type, range)) =
            literal_type_at_position(&text, to_core_position(position))
        {
            let contents = format_literal_hover(&text, range, &literal_type);
            let hover = JsonHover {
                contents,
                range: to_json_range(range),
            };
            return serde_json::to_string(&Some(hover)).unwrap_or_else(|_| "null".to_string());
        }

        let Some((symbol, range)) = symbol_at_position(&text, to_core_position(position)) else {
            return "null".to_string();
        };

        let type_info = if lsp_core::is_assignment_name_at_position(&text, &symbol, to_core_position(position)) {
            analysis.symbol_types.get(&symbol).cloned()
        } else {
            analysis
                .symbol_types
                .get(&symbol)
                .cloned()
                .or_else(|| core.global_signatures.get(&symbol).cloned())
        };

        let Some(type_info) = type_info else {
            return "null".to_string();
        };

        let type_info = que_core::normalize_signature(&type_info);
        let contents = format!("{} : {}", symbol, type_info);
        let hover = JsonHover {
            contents,
            range: to_json_range(range),
        };
        serde_json::to_string(&Some(hover)).unwrap_or_else(|_| "null".to_string())
    })
}

#[wasm_bindgen]
pub fn transpile(text: String) -> String {
    match transpile_owlgebra_to_que(&text) {
        Ok(TranspileResult { que_source, .. }) => que_source,
        Err(err) => format!("error: {}", err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_for_valid_notebook() {
        let json = lsp_diagnostics("x = 11\ny = 31\nx + y".to_string());
        assert_eq!(json, "[]");
    }

    #[test]
    fn hover_shows_binding_type() {
        let json = lsp_hover("x = 11\nx".to_string(), 1, 0);
        assert!(json.contains("Int"));
    }
}
