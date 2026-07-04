use crate::transpile::{LineKind, LineMap, TranspileError};
use que::lsp_native_core as que_core;
use que::types::{Type, TypeEnv, TypeScheme, TypeVar};
use std::collections::HashMap;

pub const MATH_FUNCTION_SIGNATURES: [(&str, &str); 24] = [
    ("sqrt", "Int -> Int"),
    ("sqrt.", "Dec -> Dec"),
    ("sin", "Dec -> Dec"),
    ("cos", "Dec -> Dec"),
    ("log", "Dec -> Dec"),
    ("floor", "Dec -> Dec"),
    ("ceil", "Dec -> Dec"),
    ("abs", "Int -> Int"),
    ("abs.", "Dec -> Dec"),
    ("max", "Int -> Int -> Int"),
    ("max.", "Dec -> Dec -> Dec"),
    ("min", "Int -> Int -> Int"),
    ("min.", "Dec -> Dec -> Dec"),
    ("mod", "Int -> Int -> Int"),
    ("mod.", "Dec -> Dec -> Dec"),
    ("sum", "[Int] -> Int"),
    ("sum.", "[Dec] -> Dec"),
    ("product", "[Int] -> Int"),
    ("product.", "[Dec] -> Dec"),
    ("mean", "[Int] -> Int"),
    ("mean.", "[Dec] -> Dec"),
    ("median", "[Int] -> Int"),
    ("median.", "[Dec] -> Dec"),
    ("pi", "Dec"),
];

pub fn build_math_environment() -> (TypeEnv, u64, HashMap<String, String>) {
    let (mut env, mut next_id) = que::types::create_builtin_environment(TypeEnv::new());
    let mut signatures = HashMap::new();

    for scope in &env.scopes {
        for (name, scheme) in scope {
            signatures
                .entry(name.clone())
                .or_insert_with(|| que_core::normalize_signature(&scheme.to_string()));
        }
    }

    for (name, signature) in MATH_FUNCTION_SIGNATURES {
        let typ = parse_signature_type(signature, &mut next_id);
        let _ = env.insert(name.to_string(), type_scheme_for(&typ, &mut next_id));
        signatures.insert(
            name.to_string(),
            que_core::normalize_signature(signature),
        );
    }

    (env, next_id, signatures)
}

fn type_scheme_for(typ: &Type, _next_id: &mut u64) -> TypeScheme {
    let vars = typ.free_vars().into_iter().collect::<Vec<_>>();
    if vars.is_empty() {
        TypeScheme::monotype(typ.clone())
    } else {
        TypeScheme::new(vars, typ.clone())
    }
}

fn fresh(next_id: &mut u64) -> Type {
    let id = *next_id;
    *next_id += 1;
    Type::Var(TypeVar::new(id))
}

fn parse_signature_type(signature: &str, next_id: &mut u64) -> Type {
    let parts = split_top_level_arrows(signature.trim());
    if parts.is_empty() {
        return Type::Unit;
    }
    parts
        .into_iter()
        .rev()
        .fold(None as Option<Type>, |acc, part| {
            let parsed = parse_signature_atom(part.trim(), next_id);
            match acc {
                None => Some(parsed),
                Some(rest) => Some(Type::Function(Box::new(parsed), Box::new(rest))),
            }
        })
        .unwrap_or(Type::Unit)
}

fn parse_signature_atom(atom: &str, next_id: &mut u64) -> Type {
    let atom = atom.trim();
    if atom.starts_with('[') && atom.ends_with(']') {
        let inner = atom[1..atom.len() - 1].trim();
        return Type::List(Box::new(parse_signature_atom(inner, next_id)));
    }
    match atom {
        "Int" => Type::Int,
        "Dec" => Type::Dec,
        "Bool" => Type::Bool,
        "()" => Type::Unit,
        _ => fresh(next_id),
    }
}

fn split_top_level_arrows(input: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut buf = String::new();
    let mut depth = 0usize;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '[' {
            depth += 1;
            buf.push(chars[i]);
            i += 1;
            continue;
        }
        if chars[i] == ']' {
            depth = depth.saturating_sub(1);
            buf.push(chars[i]);
            i += 1;
            continue;
        }
        if depth == 0 && chars[i] == '-' && i + 1 < chars.len() && chars[i + 1] == '>' {
            parts.push(buf.trim().to_string());
            buf.clear();
            i += 2;
            continue;
        }
        buf.push(chars[i]);
        i += 1;
    }
    if !buf.trim().is_empty() {
        parts.push(buf.trim().to_string());
    }
    parts
}

pub fn strip_line_comments_preserve_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let lines: Vec<&str> = text.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        out.push_str(strip_line_comment(line));
        if idx + 1 < lines.len() || text.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

fn strip_line_comment(line: &str) -> &str {
    let mut in_string = false;
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        let b = bytes[i];
        if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_string = !in_string;
            i += 1;
            continue;
        }
        if !in_string && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

pub fn symbol_at_position(
    text: &str,
    position: que_core::CorePosition,
) -> Option<(String, que_core::CoreRange)> {
    let line_text = text.lines().nth(position.line as usize)?;
    let chars: Vec<char> = line_text.chars().collect();
    if chars.is_empty() {
        return None;
    }

    let mut idx = (position.character as usize).min(chars.len().saturating_sub(1));
    if !is_symbol_char(chars[idx]) {
        if idx > 0 && is_symbol_char(chars[idx - 1]) {
            idx -= 1;
        } else {
            return None;
        }
    }

    let mut left = idx;
    while left > 0 && is_symbol_char(chars[left - 1]) {
        left -= 1;
    }
    let mut right = idx;
    while right + 1 < chars.len() && is_symbol_char(chars[right + 1]) {
        right += 1;
    }

    let symbol: String = chars[left..=right].iter().collect();
    if symbol.is_empty() || is_operator_token(&symbol) {
        return None;
    }

    Some((
        symbol,
        que_core::CoreRange {
            start: que_core::CorePosition {
                line: position.line,
                character: left as u32,
            },
            end: que_core::CorePosition {
                line: position.line,
                character: (right + 1) as u32,
            },
        },
    ))
}

pub fn symbol_prefix_at_position(
    text: &str,
    position: que_core::CorePosition,
) -> Option<String> {
    let line_text = text.lines().nth(position.line as usize)?;
    let chars: Vec<char> = line_text.chars().collect();
    let cursor = (position.character as usize).min(chars.len());
    if chars.is_empty() || cursor == 0 {
        return None;
    }
    let idx = if cursor > 0 && is_symbol_char(chars[cursor - 1]) {
        cursor - 1
    } else {
        return None;
    };
    let mut left = idx;
    while left > 0 && is_symbol_char(chars[left - 1]) {
        left -= 1;
    }
    let prefix: String = chars[left..cursor].iter().collect();
    if prefix.is_empty() {
        None
    } else {
        Some(prefix)
    }
}

pub fn literal_type_at_position(
    text: &str,
    position: que_core::CorePosition,
) -> Option<(String, que_core::CoreRange)> {
    que_core::literal_type_at_position(text, position)
}

pub fn format_literal_hover(text: &str, range: que_core::CoreRange, literal_type: &str) -> String {
    que_core::format_literal_hover(text, range, literal_type)
}

pub fn is_assignment_name_at_position(text: &str, symbol: &str, position: que_core::CorePosition) -> bool {
    let Some(line_text) = text.lines().nth(position.line as usize) else {
        return false;
    };
    let trimmed = strip_line_comment(line_text).trim();
    let Some((name, _)) = split_assignment(trimmed) else {
        return false;
    };
    name == symbol && trimmed.starts_with(name)
}

fn split_assignment(line: &str) -> Option<(&str, &str)> {
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth_paren += 1,
            b')' => depth_paren = depth_paren.saturating_sub(1),
            b'[' => depth_bracket += 1,
            b']' => depth_bracket = depth_bracket.saturating_sub(1),
            b'=' if depth_paren == 0 && depth_bracket == 0 => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    i += 2;
                    continue;
                }
                if i > 0 && bytes[i - 1] == b'!' {
                    i += 1;
                    continue;
                }
                if i > 0 && (bytes[i - 1] == b'<' || bytes[i - 1] == b'>') {
                    i += 1;
                    continue;
                }
                if i > 0 && bytes[i - 1] == b'.' {
                    i += 1;
                    continue;
                }
                let left = line[..i].trim();
                let right = line[i + 1..].trim();
                if left.is_empty() || right.is_empty() {
                    return None;
                }
                return Some((left, right));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

pub fn map_diagnostics_to_owlgebra(
    text: &str,
    line_map: &[LineMap],
    que_diagnostics: Vec<QueDiagnostic>,
) -> Vec<OwlDiagnostic> {
    que_diagnostics
        .into_iter()
        .map(|diag| map_diagnostic(text, line_map, diag))
        .collect()
}

#[derive(Clone)]
pub struct QueDiagnostic {
    pub message: String,
    pub que_line: u32,
    pub que_col_start: u32,
    pub que_col_end: u32,
}

#[derive(Clone)]
pub struct OwlDiagnostic {
    pub message: String,
    pub range: que_core::CoreRange,
}

fn map_diagnostic(text: &str, line_map: &[LineMap], diag: QueDiagnostic) -> OwlDiagnostic {
    let (owl_line, owl_col_start) =
        crate::transpile::map_que_position_to_owl(line_map, diag.que_line, diag.que_col_start);
    let (_, owl_col_end) =
        crate::transpile::map_que_position_to_owl(line_map, diag.que_line, diag.que_col_end);
    let range = que_core::CoreRange {
        start: que_core::CorePosition {
            line: owl_line,
            character: owl_col_start,
        },
        end: que_core::CorePosition {
            line: owl_line,
            character: owl_col_end.max(owl_col_start + 1),
        },
    };
    if range.start.line as usize >= text.lines().count() {
        return OwlDiagnostic {
            message: diag.message,
            range: que_core::full_range(text),
        };
    }
    OwlDiagnostic {
        message: diag.message,
        range,
    }
}

pub fn transpile_error_to_diagnostic(err: TranspileError) -> OwlDiagnostic {
    OwlDiagnostic {
        message: err.message,
        range: que_core::CoreRange {
            start: que_core::CorePosition {
                line: err.line,
                character: err.column,
            },
            end: que_core::CorePosition {
                line: err.line,
                character: err.column.saturating_add(1),
            },
        },
    }
}

pub fn collect_bound_symbols(text: &str) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    for line in text.lines() {
        let stripped = strip_line_comment(line).trim();
        if let Some((name, _)) = split_assignment(stripped) {
            out.insert(name.to_string());
        }
    }
    out
}

pub fn line_kind_at(line_map: &[LineMap], line: u32) -> Option<LineKind> {
    line_map
        .iter()
        .find(|entry| entry.owl_line == line)
        .map(|entry| entry.kind)
}

fn is_symbol_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.')
}

fn is_operator_token(token: &str) -> bool {
    matches!(
        token,
        "+" | "-" | "*" | "/"
            | "+."
            | "-."
            | "*."
            | "/."
            | "=="
            | "!="
            | "="
            | "<"
            | "<="
            | ">"
            | ">="
            | "=."
            | "!=."
            | "<."
            | "<=."
            | ">."
            | ">=."
            | "mod"
            | "mod."
    )
}
