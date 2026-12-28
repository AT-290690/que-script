use std::collections::{HashMap, HashSet};

const MAX_MACRO_EXPANSION_DEPTH: usize = 64;

fn collect_pattern_words(expr: &Expression, acc: &mut HashSet<String>) {
    match expr {
        Expression::Word(w) => {
            if w != "_" {
                acc.insert(w.clone());
            }
        }
        Expression::Apply(exprs) => {
            for e in exprs {
                collect_pattern_words(e, acc);
            }
        }
        _ => {}
    }
}

/// Collect the names introduced by a surface `let` destructuring pattern.
///
/// The record name and record field labels are syntax, not bindings.  Keeping
/// that distinction matters to the library tree shaker: in
/// `(let (SignedBigInt negative? digits) value)`, `negative?` must shadow the
/// standard predicate instead of accidentally retaining that predicate as a
/// free reference.
fn collect_let_pattern_bindings(pattern: &Expression, out: &mut HashSet<String>) {
    match pattern {
        Expression::Word(name) => {
            if !matches!(name.as_str(), "_" | ".") {
                out.insert(name.clone());
            }
        }
        Expression::Apply(items) => {
            let Some(Expression::Word(head)) = items.first() else {
                return;
            };
            match head.as_str() {
                "tuple" | "vector" => {
                    for item in &items[1..] {
                        collect_let_pattern_bindings(item, out);
                    }
                }
                // A non-tuple/vector application is a nominal-record
                // pattern. Its first item is the record name. Every later
                // bare word is a field binding; `(field binding)` aliases or
                // recursively destructures that field.
                _ => {
                    for item in &items[1..] {
                        match item {
                            Expression::Word(name) => {
                                if !matches!(name.as_str(), "_" | ".") {
                                    out.insert(name.clone());
                                }
                            }
                            Expression::Apply(parts) if parts.len() == 2 => {
                                collect_let_pattern_bindings(&parts[1], out);
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        Expression::Int(_) | Expression::Dec(_) => {}
    }
}

fn collect_let_pattern_references(
    pattern: &Expression,
    bound: &mut HashSet<String>,
    acc: &mut HashSet<String>,
) {
    if let Expression::Apply(items) = pattern {
        if let Some(Expression::Word(head)) = items.first() {
            if !matches!(head.as_str(), "tuple" | "vector") {
                // Record destructuring lowers to this record's accessors, so
                // retain its declaration without mistaking field labels for
                // free identifiers.
                acc.insert(head.clone());
            }
        }
    }
    collect_let_pattern_bindings(pattern, bound);
}

/// Type hints are not runtime expressions, but a library declaration named in
/// one still has to survive tree shaking.  In particular, `(sig value
/// (Option Int))` is the only runtime-visible reference needed before a
/// `deserialize` call constructs an Option.
fn collect_type_hint_idents(expr: &Expression, acc: &mut HashSet<String>) {
    match expr {
        // Primitive type spellings are never runtime dependencies.  Keeping
        // them here can accidentally retain a library value with the same
        // name (the numeric library deliberately has `(let Int 0)`), which
        // then shadows the type-level builtin in the merged program.
        Expression::Word(word)
            if !matches!(word.as_str(), "_" | "->" | "Int" | "Dec" | "Bool" | "Char") =>
        {
            acc.insert(word.clone());
        }
        Expression::Apply(items) => {
            for item in items {
                collect_type_hint_idents(item, acc);
            }
        }
        Expression::Int(_) | Expression::Dec(_) => {}
        Expression::Word(_) => {}
    }
}

fn collect_match_pattern_variant(pattern: &Expression, acc: &mut HashSet<String>) {
    match pattern {
        Expression::Word(name) if name != "_" => {
            acc.insert(name.clone());
        }
        Expression::Apply(items) => {
            if let Some(Expression::Word(name)) = items.first() {
                acc.insert(name.clone());
            }
        }
        Expression::Int(_) | Expression::Dec(_) | Expression::Word(_) => {}
    }
}

fn collect_free_idents(expr: &Expression, bound: &mut HashSet<String>, acc: &mut HashSet<String>) {
    match expr {
        Expression::Word(w) => {
            if !bound.contains(w) {
                acc.insert(w.clone());
            }
        }
        Expression::Apply(exprs) => {
            if exprs.is_empty() {
                return;
            }
            if let Expression::Word(op) = &exprs[0] {
                if op == "lambda" {
                    let mut scoped = bound.clone();
                    for p in &exprs[1..exprs.len().saturating_sub(1)] {
                        collect_pattern_words(p, &mut scoped);
                    }
                    if let Some(body) = exprs.last() {
                        collect_free_idents(body, &mut scoped, acc);
                    }
                    return;
                }
                if op == "do" {
                    for it in &exprs[1..] {
                        if let Expression::Apply(sig_items) = it {
                            if matches!(sig_items.first(), Some(Expression::Word(w)) if w == "sig")
                            {
                                if let Some(type_hint) = sig_items.get(2) {
                                    collect_type_hint_idents(type_hint, acc);
                                }
                                collect_sig_contract_idents(sig_items, bound, acc);
                                continue;
                            }
                        }
                        if let Expression::Apply(extern_items) = it {
                            if matches!(extern_items.first(), Some(Expression::Word(w)) if w == "extern")
                            {
                                if let Some(Expression::Word(name)) = extern_items.get(3) {
                                    bound.insert(name.clone());
                                }
                                continue;
                            }
                        }
                        if let Expression::Apply(enum_items) = it {
                            if matches!(enum_items.first(), Some(Expression::Word(w)) if w == "enum")
                            {
                                for variant in enum_items.iter().skip(2) {
                                    if let Expression::Word(name) = variant {
                                        bound.insert(name.clone());
                                    }
                                }
                                continue;
                            }
                        }
                        if let Expression::Apply(record_items) = it {
                            if matches!(record_items.first(), Some(Expression::Word(w)) if w == "record")
                            {
                                if let Some(Expression::Word(name)) = record_items.get(1) {
                                    bound.insert(name.clone());
                                    for pair in record_items
                                        .iter()
                                        .skip(2)
                                        .collect::<Vec<_>>()
                                        .chunks_exact(2)
                                    {
                                        if let Expression::Word(field) = pair[0] {
                                            bound.insert(format!("{}/{}", name, field));
                                        }
                                    }
                                }
                                continue;
                            }
                        }
                        if let Expression::Apply(let_items) = it {
                            if let [Expression::Word(kw), pattern, rhs] = &let_items[..] {
                                if kw == "let" || kw == "letrec" {
                                    collect_free_idents(rhs, bound, acc);
                                    collect_let_pattern_references(pattern, bound, acc);
                                    continue;
                                }
                            }
                        }
                        collect_free_idents(it, bound, acc);
                    }
                    return;
                }
                if op == "sig" {
                    if let Some(type_hint) = exprs.get(2) {
                        collect_type_hint_idents(type_hint, acc);
                    }
                    collect_sig_contract_idents(exprs, bound, acc);
                    return;
                }
                if op == "enum" {
                    for declaration in exprs.iter().skip(2) {
                        if let Expression::Apply(parts) = declaration {
                            for type_hint in parts.iter().skip(2).step_by(2) {
                                collect_type_hint_idents(type_hint, acc);
                            }
                        }
                    }
                    return;
                }
                if op == "record" {
                    let declarations = &exprs[2..];
                    let generic_count = declarations
                        .iter()
                        .take_while(|item| {
                            matches!(item, Expression::Word(name)
                                if name.chars().next().is_some_and(|first| first.is_ascii_uppercase())
                                    && !matches!(name.as_str(), "Int" | "Dec" | "Bool" | "Char"))
                        })
                        .count();
                    for type_hint in declarations[generic_count..].iter().skip(1).step_by(2) {
                        collect_type_hint_idents(type_hint, acc);
                    }
                    return;
                }
                if op == "match" {
                    if let Some(value) = exprs.get(1) {
                        collect_free_idents(value, bound, acc);
                    }
                    for pair in exprs[2..].chunks_exact(2) {
                        collect_match_pattern_variant(&pair[0], acc);
                        let mut scoped = bound.clone();
                        if let Expression::Apply(pattern) = &pair[0] {
                            for binding in pattern.iter().skip(1) {
                                collect_pattern_words(binding, &mut scoped);
                            }
                        }
                        collect_free_idents(&pair[1], &mut scoped, acc);
                    }
                    return;
                }
                if op == "let" || op == "letrec" {
                    if let [_, pattern, rhs] = &exprs[..] {
                        collect_free_idents(rhs, bound, acc);
                        collect_let_pattern_references(pattern, bound, acc);
                        return;
                    }
                }
                if op == "extern" {
                    if let Some(Expression::Word(name)) = exprs.get(3) {
                        bound.insert(name.clone());
                    }
                    return;
                }
            }
            for e in exprs {
                collect_free_idents(e, bound, acc);
            }
        }
        _ => {}
    }
}

/// Contract predicates are executable expressions, not type syntax.  The
/// standard-library tree shaker must therefore retain every helper they use
/// (for example `empty?` in an `ensures` clause).
fn collect_sig_contract_idents(
    sig_items: &[Expression],
    bound: &HashSet<String>,
    acc: &mut HashSet<String>,
) {
    for clause in sig_items.iter().skip(3) {
        let Expression::Apply(parts) = clause else {
            continue;
        };
        let Some(Expression::Word(kind)) = parts.first() else {
            continue;
        };
        if !matches!(kind.as_str(), "requires" | "ensures") {
            continue;
        }
        let Some(predicate) = parts.get(1) else {
            continue;
        };

        let mut scoped = bound.clone();
        // `result` is supplied by postcondition checking rather than by the
        // surrounding program, so it is never a standard-library dependency.
        if kind == "ensures" {
            scoped.insert("result".to_string());
        }
        collect_free_idents(predicate, &mut scoped, acc);
    }
}

fn tree_shake(
    std_defs: Vec<Expression>,
    used: &HashSet<String>,
    visited: &mut HashSet<String>,
) -> Vec<Expression> {
    let mut index = HashMap::new();
    let mut signatures = HashMap::new();

    fn enum_annotation_words(expr: &Expression, out: &mut HashSet<String>) {
        match expr {
            Expression::Word(word) => {
                out.insert(word.clone());
            }
            Expression::Apply(items) => {
                for item in items {
                    enum_annotation_words(item, out);
                }
            }
            Expression::Int(_) | Expression::Dec(_) => {}
        }
    }

    // Index all std top-level definitions that bind a name.
    for expr in &std_defs {
        if let Expression::Apply(list) = expr {
            if let Some(Expression::Word(kw)) = list.first() {
                if kw == "enum" {
                    if let Some(Expression::Word(enum_name)) = list.get(1) {
                        index.insert(enum_name.clone(), expr.clone());
                    }
                    // A constructor such as `Some` is introduced by an enum
                    // declaration, not by its own top-level `let`. Index
                    // each variant too, so a tree-shaken library retains
                    // `(enum Option T None (Some value T))` when a helper
                    // only refers to `Some` or `None`.
                    let declarations = &list[2..];
                    let mut annotation_words = HashSet::new();
                    for declaration in declarations {
                        if let Expression::Apply(parts) = declaration {
                            for type_expr in parts.iter().skip(2).step_by(2) {
                                enum_annotation_words(type_expr, &mut annotation_words);
                            }
                        }
                    }
                    let generic_count = declarations
                        .iter()
                        .take_while(|declaration| {
                            matches!(declaration, Expression::Word(name)
                                if name.chars().next().is_some_and(|first| first.is_ascii_uppercase())
                                    && annotation_words.contains(name))
                        })
                        .count();
                    for declaration in declarations.iter().skip(generic_count) {
                        match declaration {
                            Expression::Word(name) => {
                                index.insert(name.clone(), expr.clone());
                            }
                            Expression::Apply(parts) => {
                                if let Some(Expression::Word(name)) = parts.first() {
                                    index.insert(name.clone(), expr.clone());
                                }
                            }
                            Expression::Int(_) | Expression::Dec(_) => {}
                        }
                    }
                    continue;
                }
                if kw == "record" {
                    if let Some(Expression::Word(record_name)) = list.get(1) {
                        index.insert(record_name.clone(), expr.clone());
                        let declarations = &list[2..];
                        let generic_count = declarations
                            .iter()
                            .take_while(|item| {
                                matches!(item, Expression::Word(name)
                                    if name.chars().next().is_some_and(|first| first.is_ascii_uppercase())
                                        && !matches!(name.as_str(), "Int" | "Dec" | "Bool" | "Char"))
                            })
                            .count();
                        for field in declarations[generic_count..].chunks_exact(2) {
                            if let Expression::Word(field_name) = &field[0] {
                                index.insert(
                                    format!("{}/{}", record_name, field_name),
                                    expr.clone(),
                                );
                            }
                        }
                    }
                    continue;
                }
                if kw == "sig" {
                    if let Some(Expression::Word(name)) = list.get(1) {
                        signatures.insert(name.clone(), expr.clone());
                    }
                    continue;
                }
                let name = if kw == "extern" {
                    list.get(3)
                } else {
                    list.get(1)
                };
                if let Some(Expression::Word(name)) = name {
                    index.insert(name.clone(), expr.clone());
                }
            }
        }
    }

    let mut kept = Vec::new();
    let mut kept_sources = HashSet::new();

    fn visit(
        name: &str,
        index: &HashMap<String, Expression>,
        signatures: &HashMap<String, Expression>,
        kept: &mut Vec<Expression>,
        kept_sources: &mut HashSet<String>,
        visited: &mut HashSet<String>,
    ) {
        if !visited.insert(name.to_string()) {
            return;
        }
        if let Some(def) = index.get(name) {
            if let Expression::Apply(list) = def {
                if list.len() >= 3 {
                    let mut deps = HashSet::new();
                    match list.first() {
                        Some(Expression::Word(kw)) if kw == "enum" => {
                            for declaration in list.iter().skip(2) {
                                if let Expression::Apply(parts) = declaration {
                                    for type_hint in parts.iter().skip(2).step_by(2) {
                                        collect_type_hint_idents(type_hint, &mut deps);
                                    }
                                }
                            }
                        }
                        Some(Expression::Word(kw)) if kw == "record" => {
                            let declarations = &list[2..];
                            let generic_count = declarations
                                .iter()
                                .take_while(|item| {
                                    matches!(item, Expression::Word(param)
                                        if param.chars().next().is_some_and(|first| first.is_ascii_uppercase())
                                            && !matches!(param.as_str(), "Int" | "Dec" | "Bool" | "Char"))
                                })
                                .count();
                            for type_hint in declarations[generic_count..].iter().skip(1).step_by(2)
                            {
                                collect_type_hint_idents(type_hint, &mut deps);
                            }
                        }
                        _ => {
                            let mut scoped = HashSet::new();
                            collect_free_idents(&list[2], &mut scoped, &mut deps);
                        }
                    }
                    if let Some(signature) = signatures.get(name) {
                        if let Expression::Apply(signature_items) = signature {
                            if let Some(type_hint) = signature_items.get(2) {
                                collect_type_hint_idents(type_hint, &mut deps);
                            }
                        }
                    }
                    for dep in deps {
                        visit(&dep, index, signatures, kept, kept_sources, visited);
                    }
                }
            }
            if let Some(signature) = signatures.get(name) {
                if kept_sources.insert(signature.to_lisp()) {
                    kept.push(signature.clone());
                }
            }
            // Several names (the enum type and each of its constructors)
            // can intentionally index the same declaration. Keep the form
            // once even when a helper depends on more than one of them.
            if kept_sources.insert(def.to_lisp()) {
                kept.push(def.clone());
            }
        }
    }

    for name in used {
        visit(
            name,
            &index,
            &signatures,
            &mut kept,
            &mut kept_sources,
            visited,
        );
    }

    kept
}

fn flush(buf: &mut String, out: &mut Vec<String>) {
    if !buf.is_empty() {
        out.push(std::mem::take(buf));
    }
}

#[derive(Clone, Copy)]
enum DelimiterMode {
    ParenOnly,
    SourceDelimiters,
}

#[derive(Clone, Copy)]
struct OpenDelimiter {
    open: char,
    close: char,
    line: usize,
    col: usize,
}

fn delimiter_close_for_open(ch: char, mode: DelimiterMode) -> Option<char> {
    match mode {
        DelimiterMode::ParenOnly => {
            if ch == '(' {
                Some(')')
            } else {
                None
            }
        }
        DelimiterMode::SourceDelimiters => match ch {
            '(' => Some(')'),
            '[' => Some(']'),
            '{' => Some('}'),
            _ => None,
        },
    }
}

fn is_delimiter_close(ch: char, mode: DelimiterMode) -> bool {
    match mode {
        DelimiterMode::ParenOnly => ch == ')',
        DelimiterMode::SourceDelimiters => matches!(ch, ')' | ']' | '}'),
    }
}

fn ensure_line_delta(line_deltas: &mut Vec<i32>, line: usize) {
    if line_deltas.len() < line {
        line_deltas.resize(line, 0);
    }
}

fn push_open_stack_lines(out: &mut Vec<String>, stack: &[OpenDelimiter]) {
    if stack.is_empty() {
        out.push("parse.open_stack: <empty>".to_string());
        return;
    }

    for (idx, item) in stack.iter().rev().take(8).enumerate() {
        out.push(format!(
            "parse.open_stack[{}]: '{}' opened at {}:{} expects '{}'",
            idx, item.open, item.line, item.col, item.close
        ));
    }
    if stack.len() > 8 {
        out.push(format!("parse.open_stack_more: {}", stack.len() - 8));
    }
}

fn push_balance_window_lines(
    out: &mut Vec<String>,
    source_lines: &[&str],
    line_deltas: &[i32],
    focus_line: usize,
) {
    if line_deltas.is_empty() {
        return;
    }

    let mut cumulative = Vec::with_capacity(line_deltas.len());
    let mut bal = 0i32;
    let mut first_underflow = None;
    for (idx, delta) in line_deltas.iter().enumerate() {
        bal += delta;
        cumulative.push(bal);
        if bal < 0 && first_underflow.is_none() {
            first_underflow = Some(idx + 1);
        }
    }

    let max_line = line_deltas.len().max(1);
    let start = focus_line.saturating_sub(2).max(1);
    let end = (focus_line + 2).min(max_line);
    for line in start..=end {
        let idx = line - 1;
        let src = source_lines.get(idx).copied().unwrap_or("");
        out.push(format!(
            "parse.line_balance[{}]: delta={:+} cumulative={:+} | {}",
            line,
            line_deltas[idx],
            cumulative[idx],
            src.trim_end()
        ));
    }
    if let Some(line) = first_underflow {
        out.push(format!("parse.first_underflow_line: {}", line));
    }
}

fn delimiter_report_unexpected_closer(
    source_lines: &[&str],
    line_deltas: &[i32],
    stack: &[OpenDelimiter],
    found: char,
    line: usize,
    col: usize,
) -> String {
    let mut out = Vec::new();
    out.push("parse.delimiter_error: unexpected_closer".to_string());
    out.push(format!("parse.found: '{}' at {}:{}", found, line, col));
    if let Some(top) = stack.last().copied() {
        out.push(format!(
            "parse.expected: '{}' to close '{}' opened at {}:{}",
            top.close, top.open, top.line, top.col
        ));
        out.push(format!(
            "parse.fix_hint[0]: Replace '{}' with '{}' at {}:{}.",
            found, top.close, line, col
        ));
        out.push(format!(
            "parse.fix_hint[1]: Or insert '{}' before {}:{} and keep '{}'.",
            top.close, line, col, found
        ));
    } else {
        out.push("parse.expected: <no opener in scope>".to_string());
        out.push(format!(
            "parse.fix_hint[0]: Remove '{}' at {}:{}.",
            found, line, col
        ));
        out.push(format!(
            "parse.fix_hint[1]: Or add matching opener before {}:{}.",
            line, col
        ));
    }
    push_open_stack_lines(&mut out, stack);
    push_balance_window_lines(&mut out, source_lines, line_deltas, line);
    out.join("\n")
}

fn delimiter_report_unclosed_opener(
    source_lines: &[&str],
    line_deltas: &[i32],
    stack: &[OpenDelimiter],
    opener: OpenDelimiter,
) -> String {
    let mut out = Vec::new();
    out.push("parse.delimiter_error: unclosed_opener".to_string());
    out.push(format!(
        "parse.unclosed: '{}' opened at {}:{}",
        opener.open, opener.line, opener.col
    ));
    out.push(format!("parse.expected_before_eof: '{}'", opener.close));
    out.push(format!(
        "parse.fix_hint[0]: Add '{}' before end of file.",
        opener.close
    ));
    push_open_stack_lines(&mut out, stack);
    push_balance_window_lines(&mut out, source_lines, line_deltas, opener.line);
    out.join("\n")
}

fn delimiter_report_unclosed_literal(
    source_lines: &[&str],
    line_deltas: &[i32],
    kind: &str,
    line: usize,
    col: usize,
) -> String {
    let mut out = Vec::new();
    out.push(format!("parse.delimiter_error: unclosed_{}", kind));
    out.push(format!(
        "parse.unclosed_{}: opened at {}:{}",
        kind, line, col
    ));
    let closer = if kind == "string_literal" { "\"" } else { "'" };
    out.push(format!("parse.fix_hint[0]: Add closing {}.", closer));
    push_balance_window_lines(&mut out, source_lines, line_deltas, line);
    out.join("\n")
}

fn delimiter_debug_report(source: &str, mode: DelimiterMode) -> Option<String> {
    let source_lines: Vec<&str> = source.lines().collect();
    let mut line_deltas = vec![0i32; 1];

    let mut stack: Vec<OpenDelimiter> = Vec::new();
    let mut line = 1usize;
    let mut col = 1usize;

    let mut in_comment = false;
    let mut in_string_start = None::<(usize, usize)>;
    let mut in_char_start = None::<(usize, usize)>;
    let mut string_escape = false;
    let mut char_escape = false;

    for ch in source.chars() {
        ensure_line_delta(&mut line_deltas, line);

        if in_comment {
            if ch == '\n' {
                in_comment = false;
                line += 1;
                col = 1;
                ensure_line_delta(&mut line_deltas, line);
            } else {
                col += 1;
            }
            continue;
        }

        if in_string_start.is_some() {
            if string_escape {
                string_escape = false;
            } else if ch == '\\' {
                string_escape = true;
            } else if ch == '"' {
                in_string_start = None;
            }
            if ch == '\n' {
                line += 1;
                col = 1;
                ensure_line_delta(&mut line_deltas, line);
            } else {
                col += 1;
            }
            continue;
        }

        if in_char_start.is_some() {
            if char_escape {
                char_escape = false;
            } else if ch == '\\' {
                char_escape = true;
            } else if ch == '\'' {
                in_char_start = None;
            }
            if ch == '\n' {
                line += 1;
                col = 1;
                ensure_line_delta(&mut line_deltas, line);
            } else {
                col += 1;
            }
            continue;
        }

        match ch {
            ';' => {
                in_comment = true;
                col += 1;
            }
            '"' => {
                in_string_start = Some((line, col));
                string_escape = false;
                col += 1;
            }
            '\'' => {
                in_char_start = Some((line, col));
                char_escape = false;
                col += 1;
            }
            '\n' => {
                line += 1;
                col = 1;
                ensure_line_delta(&mut line_deltas, line);
            }
            _ => {
                if let Some(close) = delimiter_close_for_open(ch, mode) {
                    line_deltas[line - 1] += 1;
                    stack.push(OpenDelimiter {
                        open: ch,
                        close,
                        line,
                        col,
                    });
                    col += 1;
                    continue;
                }

                if is_delimiter_close(ch, mode) {
                    line_deltas[line - 1] -= 1;
                    let Some(top) = stack.last().copied() else {
                        return Some(delimiter_report_unexpected_closer(
                            &source_lines,
                            &line_deltas,
                            &stack,
                            ch,
                            line,
                            col,
                        ));
                    };
                    if ch != top.close {
                        return Some(delimiter_report_unexpected_closer(
                            &source_lines,
                            &line_deltas,
                            &stack,
                            ch,
                            line,
                            col,
                        ));
                    }
                    stack.pop();
                    col += 1;
                    continue;
                }

                col += 1;
            }
        }
    }

    if let Some((sline, scol)) = in_string_start {
        return Some(delimiter_report_unclosed_literal(
            &source_lines,
            &line_deltas,
            "string_literal",
            sline,
            scol,
        ));
    }
    if let Some((sline, scol)) = in_char_start {
        return Some(delimiter_report_unclosed_literal(
            &source_lines,
            &line_deltas,
            "char_literal",
            sline,
            scol,
        ));
    }

    if let Some(opener) = stack.last().copied() {
        return Some(delimiter_report_unclosed_opener(
            &source_lines,
            &line_deltas,
            &stack,
            opener,
        ));
    }

    None
}

fn decode_escape_char(ch: char) -> char {
    match ch {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        '0' => '\0',
        '\\' => '\\',
        '"' => '"',
        '\'' => '\'',
        other => other,
    }
}

fn tokenize(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            ';' => {
                while let Some(nc) = chars.peek() {
                    if *nc == '\n' {
                        break;
                    }
                    chars.next();
                }
            }
            '(' | ')' => {
                flush(&mut buf, &mut out);
                out.push(ch.to_string());
            }
            c if c.is_whitespace() => {
                flush(&mut buf, &mut out);
            }
            _ => {
                buf.push(ch);
            }
        }
    }
    flush(&mut buf, &mut out);
    out
}

fn parse_expr(tokens: &[String], i: &mut usize) -> Result<Expression, String> {
    if *i >= tokens.len() {
        return Err("Unexpected end of input".into());
    }
    let tok = &tokens[*i];

    if tok == "(" {
        *i += 1;
        let mut exprs = Vec::new();
        while *i < tokens.len() && tokens[*i] != ")" {
            exprs.push(parse_expr(tokens, i)?);
        }
        if *i >= tokens.len() {
            return Err("Unclosed '('".into());
        }
        *i += 1;
        Ok(Expression::Apply(exprs))
    } else if tok == ")" {
        Err("Unexpected ')'".into())
    } else {
        *i += 1;
        if is_integer(tok) {
            let n: i32 = tok
                .parse()
                .map_err(|e| format!("Bad integer '{}': {}", tok, e))?;
            Ok(Expression::Int(n))
        } else if is_decimal(tok) {
            Ok(Expression::Dec(DecimalLiteral::parse(tok)?))
        } else {
            Ok(Expression::Word(tok.clone()))
        }
    }
}

#[derive(Debug, Clone)]
struct MacroClause {
    params: Vec<String>,
    rest_param: Option<String>,
    body: Expression,
}

#[derive(Debug, Clone)]
struct MacroDef {
    clauses: Vec<MacroClause>,
}

fn parse_macro_param_list(
    params_slice: &[Expression],
    macro_name: &str,
) -> Result<(Vec<String>, Option<String>), String> {
    let mut params = Vec::new();
    let mut rest_param = None;
    let mut idx = 0usize;
    while idx < params_slice.len() {
        if let Expression::Word(dot) = &params_slice[idx] {
            if dot == "." {
                if idx + 1 >= params_slice.len() {
                    return Err(format!(
                        "letmacro '{}' has '.' without a trailing rest parameter",
                        macro_name
                    ));
                }
                let Expression::Word(rest_name) = &params_slice[idx + 1] else {
                    return Err(format!(
                        "letmacro '{}' rest parameter must be a simple word",
                        macro_name
                    ));
                };
                if idx + 2 != params_slice.len() {
                    return Err(format!(
                        "letmacro '{}' rest parameter must be the last parameter",
                        macro_name
                    ));
                }
                rest_param = Some(rest_name.clone());
                break;
            }
        }
        let param = &params_slice[idx];
        let Expression::Word(name) = param else {
            return Err(format!(
                "letmacro '{}' only supports simple word parameters for now",
                macro_name
            ));
        };
        params.push(name.clone());
        idx += 1;
    }
    Ok((params, rest_param))
}

fn parse_macro_lambda(expr: &Expression, macro_name: &str) -> Result<MacroClause, String> {
    let Expression::Apply(items) = expr else {
        return Err(format!(
            "letmacro '{}' must be bound to a lambda",
            macro_name
        ));
    };
    if items.len() < 2 {
        return Err(format!(
            "letmacro '{}' must be bound to a lambda",
            macro_name
        ));
    }
    let Some(Expression::Word(head)) = items.first() else {
        return Err(format!(
            "letmacro '{}' must be bound to a lambda",
            macro_name
        ));
    };
    if head != "lambda" {
        return Err(format!(
            "letmacro '{}' must be bound to a lambda",
            macro_name
        ));
    }
    if items.len() < 3 {
        return Err(format!("letmacro '{}' lambda must have a body", macro_name));
    }
    let (params_slice, body_forms) = match &items[1] {
        Expression::Apply(grouped_params) => (grouped_params.as_slice(), &items[2..]),
        _ => (&items[1..items.len() - 1], &items[items.len() - 1..]),
    };
    if body_forms.is_empty() {
        return Err(format!("letmacro '{}' lambda must have a body", macro_name));
    }
    let (params, rest_param) = parse_macro_param_list(params_slice, macro_name)?;
    let body = if body_forms.len() == 1 {
        body_forms[0].clone()
    } else {
        Expression::Apply(
            std::iter::once(Expression::Word("do".to_string()))
                .chain(body_forms.iter().cloned())
                .collect(),
        )
    };
    Ok(MacroClause {
        params,
        rest_param,
        body,
    })
}

fn parse_macro_clause(expr: &Expression, macro_name: &str) -> Result<MacroClause, String> {
    let Expression::Apply(items) = expr else {
        return Err(format!(
            "letmacro '{}' clause must look like ((params...) body)",
            macro_name
        ));
    };
    if items.len() != 2 {
        return Err(format!(
            "letmacro '{}' clause must have exactly a parameter list and body",
            macro_name
        ));
    }
    let params_expr = &items[0];
    let Expression::Apply(param_items) = params_expr else {
        return Err(format!(
            "letmacro '{}' clause parameter list must be parenthesized",
            macro_name
        ));
    };
    let (params, rest_param) = parse_macro_param_list(param_items, macro_name)?;
    Ok(MacroClause {
        params,
        rest_param,
        body: items[1].clone(),
    })
}

fn parse_macro_definition(exprs: &[Expression], macro_name: &str) -> Result<MacroDef, String> {
    if exprs.is_empty() {
        return Err(format!("letmacro '{}' requires a body", macro_name));
    }
    if exprs.len() == 1 {
        return Ok(MacroDef {
            clauses: vec![parse_macro_lambda(&exprs[0], macro_name)?],
        });
    }
    let mut clauses = Vec::new();
    for expr in exprs {
        clauses.push(parse_macro_clause(expr, macro_name)?);
    }
    Ok(MacroDef { clauses })
}

fn split_macro_definitions(
    exprs: Vec<Expression>,
    macros: &mut HashMap<String, MacroDef>,
) -> Result<Vec<Expression>, String> {
    let mut out = Vec::new();
    for expr in exprs {
        if let Expression::Apply(items) = &expr {
            if items.len() >= 3 {
                if let (Some(Expression::Word(kw)), Some(Expression::Word(name))) =
                    (items.first(), items.get(1))
                {
                    if kw == "letmacro" {
                        if matches!(name.as_str(), "sig" | "enum" | "record" | "match") {
                            return Err(format!(
                                "Macro name '{}' is reserved by the language",
                                name
                            ));
                        }
                        let macro_def = parse_macro_definition(&items[2..], name)?;
                        macros.insert(name.clone(), macro_def);
                        continue;
                    }
                }
            }
            if let [Expression::Word(kw), Expression::Word(name), _rhs] = &items[..] {
                if kw == "letmacro" {
                    if matches!(name.as_str(), "sig" | "enum" | "record" | "match") {
                        return Err(format!("Macro name '{}' is reserved by the language", name));
                    }
                    let macro_def = parse_macro_definition(&items[2..], name)?;
                    macros.insert(name.clone(), macro_def);
                    continue;
                }
            }
        }
        out.push(expr);
    }
    Ok(out)
}

fn flatten_top_level_dos(exprs: Vec<Expression>) -> Vec<Expression> {
    let mut out = Vec::new();
    for expr in exprs {
        match expr {
            Expression::Apply(items)
                if !items.is_empty()
                    && matches!(items.first(), Some(Expression::Word(w)) if w == "do") =>
            {
                out.extend(flatten_top_level_dos(items.into_iter().skip(1).collect()));
            }
            other => out.push(other),
        }
    }
    out
}

fn eval_macro_expr(
    expr: &Expression,
    bindings: &HashMap<String, Expression>,
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
) -> Result<Expression, String> {
    let mut local_bindings = bindings.clone();
    eval_macro_expr_in_env(expr, &mut local_bindings, macros, gensym_counter)
}

fn eval_macro_expr_in_env(
    expr: &Expression,
    bindings: &mut HashMap<String, Expression>,
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
) -> Result<Expression, String> {
    match expr {
        Expression::Word(w) => Ok(bindings
            .get(w)
            .cloned()
            .unwrap_or_else(|| Expression::Word(w.clone()))),
        Expression::Int(n) => Ok(Expression::Int(*n)),
        Expression::Dec(n) => Ok(Expression::Dec(*n)),
        Expression::Apply(items) => {
            if items.is_empty() {
                return Ok(Expression::Apply(Vec::new()));
            }
            match items.first() {
                Some(Expression::Word(head)) if head == "if" => {
                    if items.len() != 4 {
                        return Err("compile-time if expects exactly 3 arguments".to_string());
                    }
                    let mut cond =
                        eval_macro_expr_in_env(&items[1], bindings, macros, gensym_counter)?;
                    if macro_expr_as_bool(&cond).is_none() && matches!(cond, Expression::Apply(_)) {
                        cond = eval_macro_expr_in_env(&cond, bindings, macros, gensym_counter)?;
                    }
                    let cond_bool = macro_expr_as_bool(&cond).ok_or_else(|| {
                        format!(
                            "compile-time if condition must be Bool, got {}",
                            cond.to_lisp()
                        )
                    })?;
                    if cond_bool {
                        eval_macro_expr_in_env(&items[2], bindings, macros, gensym_counter)
                    } else {
                        eval_macro_expr_in_env(&items[3], bindings, macros, gensym_counter)
                    }
                }
                Some(Expression::Word(head)) if head == "do" => {
                    if items.len() < 2 {
                        return Err("(do ...) requires at least one expression".to_string());
                    }
                    let mut last = None;
                    for item in items.iter().skip(1) {
                        last = Some(eval_macro_expr_in_env(
                            item,
                            bindings,
                            macros,
                            gensym_counter,
                        )?);
                    }
                    last.ok_or_else(|| "compile-time do requires a body".to_string())
                }
                Some(Expression::Word(head)) if head == "let" => {
                    if items.len() != 3 {
                        return Err("(let name value) expects exactly a name and value".to_string());
                    }
                    let Expression::Word(name) = &items[1] else {
                        return Err(
                            "compile-time let only supports simple word bindings for now"
                                .to_string(),
                        );
                    };
                    let value =
                        eval_macro_expr_in_env(&items[2], bindings, macros, gensym_counter)?;
                    bindings.insert(name.clone(), value.clone());
                    Ok(value)
                }
                Some(Expression::Word(head)) if head == "quote" => {
                    if items.len() != 2 {
                        return Err("(quote ...) expects exactly one expression".to_string());
                    }
                    Ok(items[1].clone())
                }
                Some(Expression::Word(head)) if head == "qq" => {
                    if items.len() != 2 {
                        return Err("(qq ...) expects exactly one expression".to_string());
                    }
                    quasiquote_macro_expr(&items[1], bindings, macros, gensym_counter)
                }
                Some(Expression::Word(head)) if head == "gensym" => {
                    if items.len() != 1 {
                        return Err("(gensym) does not take arguments yet".to_string());
                    }
                    let name = format!("__macro_{}", *gensym_counter);
                    *gensym_counter += 1;
                    Ok(Expression::Word(name))
                }
                Some(Expression::Word(head)) if head == "error" => {
                    if items.len() != 2 {
                        return Err("compile-time error expects exactly 1 argument".to_string());
                    }
                    let message =
                        eval_macro_expr_in_env(&items[1], bindings, macros, gensym_counter)?;
                    Err(format!(
                        "compile-time error: {}",
                        macro_error_message(&message)
                    ))
                }
                Some(Expression::Word(head)) if is_compile_time_int_op(head) => {
                    eval_compile_time_int_op(head, &items[1..], bindings, macros, gensym_counter)
                }
                Some(Expression::Word(head)) if is_compile_time_bool_op(head) => {
                    eval_compile_time_bool_op(head, &items[1..], bindings, macros, gensym_counter)
                }
                Some(Expression::Word(head)) if is_compile_time_syntax_op(head) => {
                    eval_compile_time_syntax_op(head, &items[1..], bindings, macros, gensym_counter)
                }
                Some(Expression::Word(head)) if macros.contains_key(head) => {
                    let Some(macro_def) = macros.get(head) else {
                        return Err(format!(
                            "macro '{}' was not available during expansion",
                            head
                        ));
                    };
                    let evaluated_args = items[1..]
                        .iter()
                        .map(|arg| eval_macro_arg(arg, bindings, macros, gensym_counter))
                        .collect::<Result<Vec<_>, _>>()?;
                    expand_macro_call(head, macro_def, &evaluated_args, macros, gensym_counter)
                }
                _ => Ok(Expression::Apply(
                    items
                        .iter()
                        .map(|it| eval_macro_expr_in_env(it, bindings, macros, gensym_counter))
                        .collect::<Result<Vec<_>, _>>()?,
                )),
            }
        }
    }
}

fn macro_error_message(expr: &Expression) -> String {
    if let Expression::Apply(items) = expr {
        if matches!(items.first(), Some(Expression::Word(w)) if w == "string") {
            let mut out = String::new();
            for item in items.iter().skip(1) {
                let Expression::Int(code) = item else {
                    return expr.to_lisp();
                };
                let Some(ch) = char::from_u32(*code as u32) else {
                    return expr.to_lisp();
                };
                out.push(ch);
            }
            return out;
        }
    }
    expr.to_lisp()
}

fn macro_expr_as_bool(expr: &Expression) -> Option<bool> {
    match expr {
        Expression::Word(w) if w == "true" => Some(true),
        Expression::Word(w) if w == "false" => Some(false),
        _ => None,
    }
}

fn macro_expr_as_int(expr: &Expression) -> Option<i32> {
    match expr {
        Expression::Int(n) => Some(*n),
        _ => None,
    }
}

fn is_compile_time_int_op(op: &str) -> bool {
    matches!(
        op,
        "+" | "-" | "*" | "/" | "%" | "=" | "<" | "<=" | ">" | ">="
    )
}

fn is_compile_time_bool_op(op: &str) -> bool {
    matches!(op, "and" | "or" | "not")
}

fn is_compile_time_syntax_op(op: &str) -> bool {
    matches!(
        op,
        "syntax/list?"
            | "syntax/empty?"
            | "syntax/head"
            | "syntax/tail"
            | "syntax/prepend"
            | "syntax/append"
            | "syntax/word?"
            | "syntax/word=?"
    )
}

fn eval_macro_arg(
    arg: &Expression,
    bindings: &mut HashMap<String, Expression>,
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
) -> Result<Expression, String> {
    eval_macro_expr_in_env(arg, bindings, macros, gensym_counter)
}

fn eval_macro_int_arg(
    op: &str,
    arg: &Expression,
    bindings: &mut HashMap<String, Expression>,
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
) -> Result<i32, String> {
    let value = eval_macro_arg(arg, bindings, macros, gensym_counter)?;
    macro_expr_as_int(&value).ok_or_else(|| {
        format!(
            "compile-time '{}' expected Int, got {}",
            op,
            value.to_lisp()
        )
    })
}

fn eval_compile_time_int_op(
    op: &str,
    args: &[Expression],
    bindings: &mut HashMap<String, Expression>,
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
) -> Result<Expression, String> {
    match op {
        "+" => {
            let mut out = 0i32;
            for arg in args {
                out = out
                    .checked_add(eval_macro_int_arg(
                        op,
                        arg,
                        bindings,
                        macros,
                        gensym_counter,
                    )?)
                    .ok_or_else(|| "compile-time '+' overflowed".to_string())?;
            }
            Ok(Expression::Int(out))
        }
        "*" => {
            let mut out = 1i32;
            for arg in args {
                out = out
                    .checked_mul(eval_macro_int_arg(
                        op,
                        arg,
                        bindings,
                        macros,
                        gensym_counter,
                    )?)
                    .ok_or_else(|| "compile-time '*' overflowed".to_string())?;
            }
            Ok(Expression::Int(out))
        }
        "-" => {
            if args.is_empty() {
                return Err("compile-time '-' expects at least one argument".to_string());
            }
            let first = eval_macro_int_arg(op, &args[0], bindings, macros, gensym_counter)?;
            if args.len() == 1 {
                return first
                    .checked_neg()
                    .map(Expression::Int)
                    .ok_or_else(|| "compile-time '-' overflowed".to_string());
            }
            let mut out = first;
            for arg in &args[1..] {
                out = out
                    .checked_sub(eval_macro_int_arg(
                        op,
                        arg,
                        bindings,
                        macros,
                        gensym_counter,
                    )?)
                    .ok_or_else(|| "compile-time '-' overflowed".to_string())?;
            }
            Ok(Expression::Int(out))
        }
        "/" | "%" => {
            if args.len() != 2 {
                return Err(format!("compile-time '{}' expects exactly 2 arguments", op));
            }
            let a = eval_macro_int_arg(op, &args[0], bindings, macros, gensym_counter)?;
            let b = eval_macro_int_arg(op, &args[1], bindings, macros, gensym_counter)?;
            if b == 0 {
                return Err(format!("compile-time '{}' division by zero", op));
            }
            if op == "/" {
                Ok(Expression::Int(a / b))
            } else {
                Ok(Expression::Int(a % b))
            }
        }
        "=" | "<" | "<=" | ">" | ">=" => {
            if args.len() != 2 {
                return Err(format!("compile-time '{}' expects exactly 2 arguments", op));
            }
            let a = eval_macro_int_arg(op, &args[0], bindings, macros, gensym_counter)?;
            let b = eval_macro_int_arg(op, &args[1], bindings, macros, gensym_counter)?;
            let result = match op {
                "=" => a == b,
                "<" => a < b,
                "<=" => a <= b,
                ">" => a > b,
                ">=" => a >= b,
                _ => {
                    return Err(format!(
                        "unsupported compile-time integer operator '{}', expected a known operator",
                        op
                    ));
                }
            };
            Ok(Expression::Word(result.to_string()))
        }
        _ => {
            return Err(format!(
                "unsupported compile-time integer operator '{}', expected a known operator",
                op
            ));
        }
    }
}

fn eval_compile_time_bool_op(
    op: &str,
    args: &[Expression],
    bindings: &mut HashMap<String, Expression>,
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
) -> Result<Expression, String> {
    let eval_bool = |arg: &Expression,
                     bindings: &mut HashMap<String, Expression>,
                     gensym_counter: &mut usize|
     -> Result<bool, String> {
        let value = eval_macro_arg(arg, bindings, macros, gensym_counter)?;
        macro_expr_as_bool(&value).ok_or_else(|| {
            format!(
                "compile-time '{}' expected Bool, got {}",
                op,
                value.to_lisp()
            )
        })
    };
    let result = match op {
        "not" => {
            if args.len() != 1 {
                return Err("compile-time 'not' expects exactly 1 argument".to_string());
            }
            !eval_bool(&args[0], bindings, gensym_counter)?
        }
        "and" => {
            for arg in args {
                if !eval_bool(arg, bindings, gensym_counter)? {
                    return Ok(Expression::Word("false".to_string()));
                }
            }
            true
        }
        "or" => {
            for arg in args {
                if eval_bool(arg, bindings, gensym_counter)? {
                    return Ok(Expression::Word("true".to_string()));
                }
            }
            false
        }
        _ => {
            return Err(format!(
                "unsupported compile-time boolean operator '{}', expected a known operator",
                op
            ));
        }
    };
    Ok(Expression::Word(result.to_string()))
}

fn eval_compile_time_syntax_op(
    op: &str,
    args: &[Expression],
    bindings: &mut HashMap<String, Expression>,
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
) -> Result<Expression, String> {
    let values = args
        .iter()
        .map(|arg| eval_macro_arg(arg, bindings, macros, gensym_counter))
        .collect::<Result<Vec<_>, _>>()?;
    let expect_arity = |expected: usize| {
        if values.len() == expected {
            Ok(())
        } else {
            Err(format!(
                "compile-time '{}' expects exactly {} argument{}, got {}",
                op,
                expected,
                if expected == 1 { "" } else { "s" },
                values.len()
            ))
        }
    };
    let expect_list = |value: Expression| match value {
        Expression::Apply(items) => Ok(items),
        other => Err(format!(
            "compile-time '{}' expected a syntax list, got {}",
            op,
            other.to_lisp()
        )),
    };

    match op {
        "syntax/list?" => {
            expect_arity(1)?;
            Ok(Expression::Word(
                matches!(values[0], Expression::Apply(_)).to_string(),
            ))
        }
        "syntax/empty?" => {
            expect_arity(1)?;
            Ok(Expression::Word(
                expect_list(values[0].clone())?.is_empty().to_string(),
            ))
        }
        "syntax/head" => {
            expect_arity(1)?;
            let items = expect_list(values[0].clone())?;
            items.into_iter().next().ok_or_else(|| {
                "compile-time 'syntax/head' expected a non-empty syntax list".to_string()
            })
        }
        "syntax/tail" => {
            expect_arity(1)?;
            let mut items = expect_list(values[0].clone())?;
            if items.is_empty() {
                return Err(
                    "compile-time 'syntax/tail' expected a non-empty syntax list".to_string(),
                );
            }
            items.remove(0);
            Ok(Expression::Apply(items))
        }
        "syntax/prepend" => {
            expect_arity(2)?;
            let mut items = expect_list(values[1].clone())?;
            items.insert(0, values[0].clone());
            Ok(Expression::Apply(items))
        }
        "syntax/append" => {
            expect_arity(2)?;
            let mut items = expect_list(values[0].clone())?;
            items.push(values[1].clone());
            Ok(Expression::Apply(items))
        }
        "syntax/word?" => {
            expect_arity(1)?;
            Ok(Expression::Word(
                matches!(values[0], Expression::Word(_)).to_string(),
            ))
        }
        "syntax/word=?" => {
            expect_arity(2)?;
            let equal = matches!(
                (&values[0], &values[1]),
                (Expression::Word(left), Expression::Word(right)) if left == right
            );
            Ok(Expression::Word(equal.to_string()))
        }
        _ => unreachable!("syntax operation was checked by is_compile_time_syntax_op"),
    }
}

fn quasiquote_macro_expr(
    expr: &Expression,
    bindings: &HashMap<String, Expression>,
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
) -> Result<Expression, String> {
    match expr {
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(w)) if w == "uq") {
                if items.len() != 2 {
                    return Err("(uq ...) expects exactly one expression".to_string());
                }
                return eval_macro_expr(&items[1], bindings, macros, gensym_counter);
            }
            let mut out = Vec::new();
            for it in items {
                if let Expression::Apply(splice_items) = it {
                    if matches!(splice_items.first(), Some(Expression::Word(w)) if w == "uqs") {
                        if splice_items.len() != 2 {
                            return Err("(uqs ...) expects exactly one expression".to_string());
                        }
                        let spliced =
                            eval_macro_expr(&splice_items[1], bindings, macros, gensym_counter)?;
                        match spliced {
                            Expression::Apply(parts) => {
                                out.extend(parts);
                                continue;
                            }
                            other => {
                                return Err(format!(
                                    "(uqs ...) expected a syntax list to splice, got {}",
                                    other.to_lisp()
                                ));
                            }
                        }
                    }
                }
                out.push(quasiquote_macro_expr(it, bindings, macros, gensym_counter)?);
            }
            Ok(Expression::Apply(out))
        }
        other => Ok(other.clone()),
    }
}

fn expand_macro_call(
    macro_name: &str,
    macro_def: &MacroDef,
    args: &[Expression],
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
) -> Result<Expression, String> {
    let call_expr = Expression::Apply(
        std::iter::once(Expression::Word(macro_name.to_string()))
            .chain(args.iter().cloned())
            .collect(),
    );
    let selected_clause = macro_def
        .clauses
        .iter()
        .find(|clause| {
            if clause.rest_param.is_some() {
                args.len() >= clause.params.len()
            } else {
                args.len() == clause.params.len()
            }
        })
        .ok_or_else(|| {
            let mut expected = macro_def
                .clauses
                .iter()
                .map(|clause| {
                    if clause.rest_param.is_some() {
                        format!("{}+", clause.params.len())
                    } else {
                        clause.params.len().to_string()
                    }
                })
                .collect::<Vec<_>>();
            expected.sort();
            expected.dedup();
            format!(
                "Macro '{}' expected one of [{}] args, got {} in call {}",
                macro_name,
                expected.join(", "),
                args.len(),
                call_expr.to_lisp()
            )
        })?;
    let mut bindings = selected_clause
        .params
        .iter()
        .cloned()
        .zip(args.iter().cloned())
        .collect::<HashMap<_, _>>();
    if let Some(rest_name) = &selected_clause.rest_param {
        bindings.insert(
            rest_name.clone(),
            Expression::Apply(args[selected_clause.params.len()..].to_vec()),
        );
    }
    eval_macro_expr(&selected_clause.body, &bindings, macros, gensym_counter).map_err(|e| {
        format!(
            "Macro '{}' expansion failed for call {}: {}",
            macro_name,
            call_expr.to_lisp(),
            e
        )
    })
}

fn expression_to_string_literal_expr(expr: &Expression) -> Expression {
    let rendered = expr.to_lisp();
    let mut items = Vec::with_capacity(rendered.chars().count() + 1);
    items.push(Expression::Word("string".to_string()));
    for ch in rendered.chars() {
        items.push(Expression::Int(ch as u32 as i32));
    }
    Expression::Apply(items)
}

fn macroexpand_once_expr(
    expr: &Expression,
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
) -> Result<Expression, String> {
    let Expression::Apply(items) = expr else {
        return Ok(expr.clone());
    };
    let Some(Expression::Word(head)) = items.first() else {
        return Ok(expr.clone());
    };
    let Some(macro_def) = macros.get(head) else {
        return Ok(expr.clone());
    };
    expand_macro_call(head, macro_def, &items[1..], macros, gensym_counter)
}

fn expand_macros_expr(
    expr: &Expression,
    macros: &HashMap<String, MacroDef>,
    gensym_counter: &mut usize,
    depth: usize,
) -> Result<Expression, String> {
    if depth > MAX_MACRO_EXPANSION_DEPTH {
        return Err("Macro expansion exceeded maximum depth".to_string());
    }
    match expr {
        Expression::Apply(items) if !items.is_empty() => {
            if let Some(Expression::Word(head)) = items.first() {
                match head.as_str() {
                    "quote" | "qq" | "uq" | "uqs" | "gensym" | "syntax/list?" | "syntax/empty?"
                    | "syntax/head" | "syntax/tail" | "syntax/prepend" | "syntax/append"
                    | "syntax/word?" | "syntax/word=?" => {
                        return Err(format!(
                            "Compile-time form '{}' can only appear inside letmacro bodies",
                            head
                        ));
                    }
                    "macroexpand-1" => {
                        if items.len() != 2 {
                            return Err(
                                "(macroexpand-1 ...) expects exactly one expression".to_string()
                            );
                        }
                        let expanded = macroexpand_once_expr(&items[1], macros, gensym_counter)?;
                        return Ok(expression_to_string_literal_expr(&expanded));
                    }
                    "macroexpand" => {
                        if items.len() != 2 {
                            return Err(
                                "(macroexpand ...) expects exactly one expression".to_string()
                            );
                        }
                        let expanded =
                            expand_macros_expr(&items[1], macros, gensym_counter, depth + 1)?;
                        return Ok(expression_to_string_literal_expr(&expanded));
                    }
                    _ => {}
                }
                if let Some(macro_def) = macros.get(head) {
                    let expanded =
                        expand_macro_call(head, macro_def, &items[1..], macros, gensym_counter)?;
                    return expand_macros_expr(&expanded, macros, gensym_counter, depth + 1);
                }
            }
            Ok(Expression::Apply(
                items
                    .iter()
                    .map(|item| expand_macros_expr(item, macros, gensym_counter, depth))
                    .collect::<Result<Vec<_>, _>>()?,
            ))
        }
        _ => Ok(expr.clone()),
    }
}

fn expand_macros_in_program(
    exprs: Vec<Expression>,
    macros: &HashMap<String, MacroDef>,
) -> Result<Vec<Expression>, String> {
    let mut gensym_counter = 0usize;
    exprs
        .iter()
        .map(|expr| expand_macros_expr(expr, macros, &mut gensym_counter, 0))
        .collect()
}

fn normalize_tuple_arity_expr(expr: Expression) -> Expression {
    match expr {
        Expression::Apply(items) if !items.is_empty() => {
            let normalized_items = items
                .into_iter()
                .map(normalize_tuple_arity_expr)
                .collect::<Vec<_>>();
            if let Some(Expression::Word(head)) = normalized_items.first() {
                if head == "tuple" && normalized_items.len() > 3 {
                    let elems = normalized_items[1..].to_vec();
                    let mut nested = elems[elems.len() - 1].clone();
                    for elem in elems[1..elems.len() - 1].iter().rev() {
                        nested = Expression::Apply(vec![
                            Expression::Word("tuple".to_string()),
                            elem.clone(),
                            nested,
                        ]);
                    }
                    return Expression::Apply(vec![
                        Expression::Word("tuple".to_string()),
                        elems[0].clone(),
                        nested,
                    ]);
                }
            }
            Expression::Apply(normalized_items)
        }
        other => other,
    }
}

fn normalize_tuple_arity_program(exprs: Vec<Expression>) -> Vec<Expression> {
    exprs.into_iter().map(normalize_tuple_arity_expr).collect()
}

fn normalize_tuple_pattern_expr(expr: Expression) -> Result<Expression, String> {
    match expr {
        Expression::Apply(items) if !items.is_empty() => {
            let head = items[0].clone();
            let normalized_items = items
                .into_iter()
                .skip(1)
                .map(normalize_tuple_pattern_expr)
                .collect::<Result<Vec<_>, _>>()?;

            if matches!(&head, Expression::Word(w) if w == "tuple") {
                if normalized_items.is_empty() {
                    return Err("Tuple pattern must have at least 1 element".to_string());
                }
                if normalized_items
                    .iter()
                    .any(|e| matches!(e, Expression::Word(w) if w == "."))
                {
                    return Err(
                        "Tuple pattern does not support '.'; use '_' to skip elements".to_string(),
                    );
                }

                let mut elems = normalized_items;
                if elems.len() == 1 {
                    elems.push(Expression::Word("_".to_string()));
                }

                let nested = if elems.len() == 2 {
                    Expression::Apply(vec![
                        Expression::Word("tuple".to_string()),
                        elems[0].clone(),
                        elems[1].clone(),
                    ])
                } else {
                    fn build_nested_tuple_pattern(elems: &[Expression]) -> Expression {
                        if elems.len() == 2 {
                            Expression::Apply(vec![
                                Expression::Word("tuple".to_string()),
                                elems[0].clone(),
                                elems[1].clone(),
                            ])
                        } else {
                            Expression::Apply(vec![
                                Expression::Word("tuple".to_string()),
                                elems[0].clone(),
                                build_nested_tuple_pattern(&elems[1..]),
                            ])
                        }
                    }
                    build_nested_tuple_pattern(&elems)
                };
                Ok(nested)
            } else {
                Ok(Expression::Apply(
                    std::iter::once(head)
                        .chain(normalized_items.into_iter())
                        .collect(),
                ))
            }
        }
        other => Ok(other),
    }
}

fn prepare_program_with_macros(
    program_exprs: Vec<Expression>,
    std_exprs: Vec<Expression>,
) -> Result<(Vec<Expression>, Vec<Expression>), String> {
    let mut macros = HashMap::new();
    let runtime_std = split_macro_definitions(std_exprs, &mut macros)?;
    let runtime_program =
        split_macro_definitions(flatten_top_level_dos(program_exprs), &mut macros)?;
    let expanded_std = expand_macros_in_program(runtime_std, &macros)?;
    let expanded_program = expand_macros_in_program(runtime_program, &macros)?;
    Ok((
        normalize_tuple_arity_program(expanded_program),
        normalize_tuple_arity_program(expanded_std),
    ))
}

pub fn parse(src: &str) -> Result<Vec<Expression>, String> {
    if let Some(report) = delimiter_debug_report(src, DelimiterMode::ParenOnly) {
        return Err(report);
    }
    let tokens = tokenize(src);
    let mut i = 0;
    let mut exprs = Vec::new();

    while i < tokens.len() {
        match parse_expr(&tokens, &mut i) {
            Ok(expr) => exprs.push(expr),
            Err(e) => {
                return Err(format!(
                    "Error parsing expression at token index {}: {}",
                    i, e
                ));
            }
        }
    }
    Ok(exprs)
}
fn preprocess(source: &str) -> Result<String, String> {
    if let Some(report) = delimiter_debug_report(source, DelimiterMode::SourceDelimiters) {
        return Err(report);
    }
    let mut out = String::new();
    let mut chars = source.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            ';' => {
                while let Some(nc) = chars.peek() {
                    if *nc == '\n' {
                        break;
                    }
                    chars.next();
                }
            }
            '[' => {
                out.push('(');
                out.push_str("vector ");
            }
            ']' => out.push(')'),
            '{' => {
                out.push('(');
                out.push_str("tuple ");
            }
            '}' => out.push(')'),
            '"' => {
                let mut s = String::new();
                let mut escaped = false;
                while let Some(&next) = chars.peek() {
                    chars.next();
                    if escaped {
                        s.push(decode_escape_char(next));
                        escaped = false;
                    } else if next == '\\' {
                        escaped = true;
                    } else if next == '"' {
                        break;
                    } else {
                        s.push(next);
                    }
                }
                out.push_str("(string ");
                for (i, c) in s.chars().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    out.push_str(&(c as u32).to_string());
                }
                out.push(')');
            }

            '\'' => {
                let mut s = String::new();
                let mut escaped = false;
                while let Some(&next) = chars.peek() {
                    chars.next();
                    if escaped {
                        let decoded = match next {
                            'n' | 'r' | 't' | '0' | '\\' | '"' | '\'' => decode_escape_char(next),
                            other => {
                                return Err(format!("Unknown character escape: \\{}", other));
                            }
                        };
                        s.push(decoded);
                        escaped = false;
                    } else if next == '\\' {
                        escaped = true;
                    } else if next == '\'' {
                        break;
                    } else {
                        s.push(next);
                    }
                }
                if s.is_empty() {
                    out.push_str("(char 0)");
                    continue;
                }
                if s.chars().count() != 1 {
                    return Err(format!("Char should be of length 1"));
                }
                out.push_str("(char ");
                for c in s.chars() {
                    out.push_str(&(c as u32).to_string());
                    break;
                }
                out.push(')');
            }

            _ => out.push(ch),
        }
    }

    Ok(out)
}
fn next_destructure_temp(prefix: &str, arg_index: usize, binding_counter: &mut usize) -> String {
    let id = *binding_counter;
    *binding_counter += 1;
    format!("_{}_{}_{}", prefix, arg_index, id)
}

fn desugar_with_counter(
    expr: Expression,
    binding_counter: &mut usize,
) -> Result<Expression, String> {
    match expr {
        Expression::Apply(exprs) if !exprs.is_empty() => {
            let mut desugared_exprs = Vec::new();
            for expr in exprs {
                match desugar_with_counter(expr, binding_counter) {
                    Ok(expr) => desugared_exprs.push(expr),
                    Err(e) => {
                        return Err(e);
                    }
                }
            }
            let exprs = desugared_exprs;
            if let Expression::Word(ref name) = exprs[0] {
                match name.as_str() {
                    "if" => Ok(if_transform(exprs)?),
                    "-" => Ok(minus_transform(exprs)),
                    "-." => Ok(minusf_transform(exprs)),
                    "+" => Ok(plus_transform(exprs)),
                    "+." => Ok(plusf_transform(exprs)),
                    "*" => Ok(mult_transform(exprs)),
                    "*." => Ok(multf_transform(exprs)),
                    "/" => Ok(div_transform(exprs)),
                    "/." => Ok(divf_transform(exprs)),
                    "and" => Ok(and_transform(exprs)),
                    "or" => Ok(or_transform(exprs)),
                    "get" => Ok(accessor_transform(exprs)?),
                    "cdr" => Ok(cdr_transform(exprs)?),
                    "set!" => Ok(setter_transform(exprs)?),
                    "integer" => Ok(integer_transform(exprs)?),
                    "fixed" => Ok(dec_transform(exprs)?),
                    "boolean" => boolean_transform(exprs),
                    "while" => Ok(loop_while_transform(exprs, binding_counter)?),
                    "lambda" => lambda_destructure_transform(exprs, binding_counter),
                    "cons" => Ok(cons_transform(exprs)),
                    "do" => Ok(transform_do(exprs, binding_counter)?),
                    "block" => Ok(transform_block(exprs, binding_counter)?),
                    _ => Ok(Expression::Apply(exprs)),
                }
            } else {
                Ok(Expression::Apply(exprs))
            }
        }
        other => Ok(other),
    }
}

fn destructure_pattern(
    pattern: &Expression,
    value_expr: Expression,
    arg_index: usize,
    binding_counter: &mut usize,
) -> Result<(Vec<Expression>, Expression), String> {
    if let Expression::Apply(items) = pattern {
        if matches!(items.first(), Some(Expression::Word(w)) if w == "tuple") {
            let normalized = normalize_tuple_pattern_expr(pattern.clone())?;
            if normalized.to_lisp() != pattern.to_lisp() {
                return destructure_pattern(&normalized, value_expr, arg_index, binding_counter);
            }
        }
    }
    match pattern {
        Expression::Word(name) => {
            if name == "_" {
                // skip
                Ok((vec![], value_expr))
            } else {
                Ok((
                    vec![Expression::Apply(vec![
                        Expression::Word("let".to_string()),
                        Expression::Word(name.clone()),
                        value_expr.clone(),
                    ])],
                    Expression::Word(name.clone()),
                ))
            }
        }
        // Tuple or vector destructuring
        Expression::Apply(tuple_exprs) => {
            if tuple_exprs.is_empty() {
                return Err("Empty pattern not allowed".to_string());
            }

            if let [Expression::Word(ref vector_kw), ref elements @ ..] = &tuple_exprs[..] {
                if vector_kw == "vector" {
                    // Recursively calling so value_expr should be the vector element
                    let mut bindings = vec![];
                    let temp_var = if let Expression::Word(name) = &value_expr {
                        name.clone()
                    } else {
                        let temp_var =
                            next_destructure_temp("temp_vec", arg_index, binding_counter);
                        bindings.push(Expression::Apply(vec![
                            Expression::Word("let".to_string()),
                            Expression::Word(temp_var.clone()),
                            value_expr,
                        ]));
                        temp_var
                    };

                    let vector_bindings = destructure_vector_pattern(
                        pattern,
                        temp_var.clone(),
                        arg_index,
                        binding_counter,
                    )?;
                    bindings.extend(vector_bindings);

                    Ok((bindings, Expression::Word(temp_var)))
                } else if vector_kw == "tuple" {
                    // (tuple a b)
                    if elements.len() != 2 {
                        return Err(format!(
                            "Tuple pattern must have exactly 2 elements, got {}",
                            elements.len()
                        ));
                    }

                    let mut bindings = vec![];
                    let temp_var = if let Expression::Word(name) = &value_expr {
                        name.clone()
                    } else {
                        let temp_var =
                            next_destructure_temp("temp_tuple", arg_index, binding_counter);
                        bindings.push(Expression::Apply(vec![
                            Expression::Word("let".to_string()),
                            Expression::Word(temp_var.clone()),
                            value_expr,
                        ]));
                        temp_var
                    };

                    let (fst_bindings, _fst_expr) = destructure_pattern(
                        &elements[0],
                        Expression::Apply(vec![
                            Expression::Word("fst".to_string()),
                            Expression::Word(temp_var.clone()),
                        ]),
                        arg_index,
                        binding_counter,
                    )?;
                    bindings.extend(fst_bindings);

                    let (snd_bindings, _) = destructure_pattern(
                        &elements[1],
                        Expression::Apply(vec![
                            Expression::Word("snd".to_string()),
                            Expression::Word(temp_var.clone()),
                        ]),
                        arg_index,
                        binding_counter,
                    )?;
                    bindings.extend(snd_bindings);

                    Ok((bindings, Expression::Word(temp_var)))
                } else {
                    // Nominal record destructuring uses the declared record
                    // name followed by its field names:
                    //
                    //   (let (Point x y) point)
                    //
                    // The parser intentionally does not need to know the
                    // record declaration here.  It expands each binding to
                    // its generated accessor (`Point/x`, `Point/y`); type
                    // inference then verifies that the record and fields
                    // actually exist and match the value.
                    // A plain field name uses that same name for its local
                    // binding.  `(field local-name)` explicitly aliases a
                    // field, which matters when a field is named after an
                    // existing global such as `first`.
                    let record_fields = elements
                        .iter()
                        .map(|element| match element {
                            Expression::Word(field_name) => Some((field_name.as_str(), element)),
                            Expression::Apply(parts) => match &parts[..] {
                                [Expression::Word(field_name), binding] => {
                                    Some((field_name.as_str(), binding))
                                }
                                _ => None,
                            },
                            _ => None,
                        })
                        .collect::<Option<Vec<_>>>();
                    if let Some(record_fields) = record_fields {
                        let mut bindings = vec![];
                        let temp_var = if let Expression::Word(name) = &value_expr {
                            name.clone()
                        } else {
                            let temp_var =
                                next_destructure_temp("temp_record", arg_index, binding_counter);
                            bindings.push(Expression::Apply(vec![
                                Expression::Word("let".to_string()),
                                Expression::Word(temp_var.clone()),
                                value_expr,
                            ]));
                            temp_var
                        };

                        for (field_name, binding_pattern) in record_fields {
                            if field_name == "_"
                                || matches!(binding_pattern, Expression::Word(name) if name == "_")
                            {
                                continue;
                            }
                            let (field_bindings, _) = destructure_pattern(
                                binding_pattern,
                                Expression::Apply(vec![
                                    Expression::Word(format!("{vector_kw}/{field_name}")),
                                    Expression::Word(temp_var.clone()),
                                ]),
                                arg_index,
                                binding_counter,
                            )?;
                            bindings.extend(field_bindings);
                        }

                        return Ok((bindings, Expression::Word(temp_var)));
                    }
                    // Check if second element is a tuple pattern
                    if elements.len() >= 1 {
                        if let Expression::Apply(inner_exprs) = &elements[0] {
                            if let [Expression::Word(ref inner_kw), ..] = &inner_exprs[..] {
                                if inner_kw == "tuple" {
                                    let mut bindings = vec![];
                                    let temp_var = next_destructure_temp(
                                        "temp_tuple",
                                        arg_index,
                                        binding_counter,
                                    );

                                    bindings.push(Expression::Apply(vec![
                                        Expression::Word("let".to_string()),
                                        Expression::Word(temp_var.clone()),
                                        value_expr.clone(),
                                    ]));

                                    // Get the inner tuple from snd
                                    let inner_tuple_var = next_destructure_temp(
                                        "temp_tuple",
                                        arg_index,
                                        binding_counter,
                                    );
                                    bindings.push(Expression::Apply(vec![
                                        Expression::Word("let".to_string()),
                                        Expression::Word(inner_tuple_var.clone()),
                                        Expression::Apply(vec![
                                            Expression::Word("snd".to_string()),
                                            Expression::Word(temp_var.clone()),
                                        ]),
                                    ]));

                                    if inner_exprs.len() >= 3 {
                                        let (fst_bindings, _) = destructure_pattern(
                                            &inner_exprs[1],
                                            Expression::Apply(vec![
                                                Expression::Word("fst".to_string()),
                                                Expression::Word(inner_tuple_var.clone()),
                                            ]),
                                            arg_index,
                                            binding_counter,
                                        )?;
                                        bindings.extend(fst_bindings);

                                        let (snd_bindings, _) = destructure_pattern(
                                            &inner_exprs[2],
                                            Expression::Apply(vec![
                                                Expression::Word("snd".to_string()),
                                                Expression::Word(inner_tuple_var.clone()),
                                            ]),
                                            arg_index,
                                            binding_counter,
                                        )?;
                                        bindings.extend(snd_bindings);
                                    }

                                    Ok((bindings, Expression::Word(temp_var)))
                                } else {
                                    Ok((vec![], value_expr))
                                }
                            } else {
                                Ok((vec![], value_expr))
                            }
                        } else if elements.len() == 2 {
                            let mut bindings = vec![];
                            let temp_var =
                                next_destructure_temp("temp_tuple", arg_index, binding_counter);

                            bindings.push(Expression::Apply(vec![
                                Expression::Word("let".to_string()),
                                Expression::Word(temp_var.clone()),
                                value_expr,
                            ]));

                            let (fst_bindings, _) = destructure_pattern(
                                &elements[0],
                                Expression::Apply(vec![
                                    Expression::Word("fst".to_string()),
                                    Expression::Apply(vec![
                                        Expression::Word("snd".to_string()),
                                        Expression::Word(temp_var.clone()),
                                    ]),
                                ]),
                                arg_index,
                                binding_counter,
                            )?;
                            bindings.extend(fst_bindings);

                            let (snd_bindings, _) = destructure_pattern(
                                &elements[1],
                                Expression::Apply(vec![
                                    Expression::Word("snd".to_string()),
                                    Expression::Apply(vec![
                                        Expression::Word("snd".to_string()),
                                        Expression::Word(temp_var.clone()),
                                    ]),
                                ]),
                                arg_index,
                                binding_counter,
                            )?;
                            bindings.extend(snd_bindings);

                            Ok((bindings, Expression::Word(temp_var)))
                        } else {
                            Ok((vec![], value_expr))
                        }
                    } else {
                        Ok((vec![], value_expr))
                    }
                }
            } else {
                Ok((vec![], value_expr))
            }
        }
        _ => Ok((vec![], value_expr)),
    }
}

fn destructure_vector_pattern(
    pattern: &Expression,
    vector_var: String,
    arg_index: usize,
    binding_counter: &mut usize,
) -> Result<Vec<Expression>, String> {
    match pattern {
        Expression::Apply(vector_exprs) => {
            if let [Expression::Word(ref vector_kw), ref elements @ ..] = &vector_exprs[..] {
                if vector_kw == "vector" {
                    let mut bindings = vec![];
                    let mut element_index = 0;
                    let mut rest_name = None;
                    let mut elements_to_process = elements;

                    if let Some(dot_idx) = elements
                        .iter()
                        .position(|elem| matches!(elem, Expression::Word(name) if name == "."))
                    {
                        if dot_idx + 2 != elements.len() {
                            return Err(
                                "Vector pattern rest must look like '[... . rest]' with '.' before the final binding".to_string()
                            );
                        }
                        let Expression::Word(name) = &elements[dot_idx + 1] else {
                            return Err(
                                "Vector pattern rest binding must be a simple word".to_string()
                            );
                        };
                        if name == "." {
                            return Err("Vector pattern rest binding cannot be '.'".to_string());
                        }
                        rest_name = Some(name.clone());
                        elements_to_process = &elements[..dot_idx];
                    }

                    for elem in elements_to_process {
                        match elem {
                            Expression::Word(name) => {
                                if name == "_" {
                                    // skip
                                    element_index += 1;
                                } else {
                                    let (elem_bindings, _) = destructure_pattern(
                                        elem,
                                        Expression::Apply(vec![
                                            Expression::Word("get".to_string()),
                                            Expression::Int(element_index as i32),
                                            Expression::Word(vector_var.clone()),
                                        ]),
                                        arg_index,
                                        binding_counter,
                                    )?;
                                    bindings.extend(elem_bindings);
                                    element_index += 1;
                                }
                            }
                            // Nested pattern (vector or tuple)
                            Expression::Apply(_) => {
                                // Recursively destructure nested pattern
                                let (elem_bindings, _) = destructure_pattern(
                                    elem,
                                    Expression::Apply(vec![
                                        Expression::Word("get".to_string()),
                                        Expression::Int(element_index as i32),
                                        Expression::Word(vector_var.clone()),
                                    ]),
                                    arg_index,
                                    binding_counter,
                                )?;
                                bindings.extend(elem_bindings);
                                element_index += 1;
                            }
                            _ => {
                                return Err(
                                    "Vector pattern element must be a word, '_', '.', or nested pattern".to_string()
                                );
                            }
                        }
                    }

                    if let Some(rest_name) = rest_name {
                        bindings.push(Expression::Apply(vec![
                            Expression::Word("let".to_string()),
                            Expression::Word(rest_name),
                            Expression::Apply(vec![
                                Expression::Word("cdr".to_string()),
                                Expression::Int(element_index as i32),
                                Expression::Word(vector_var.clone()),
                            ]),
                        ]));
                    }

                    Ok(bindings)
                } else {
                    Ok(vec![])
                }
            } else {
                Ok(vec![])
            }
        }
        _ => Ok(vec![]),
    }
}

fn lambda_destructure_transform(
    exprs: Vec<Expression>,
    binding_counter: &mut usize,
) -> Result<Expression, String> {
    // Check if valid body
    if exprs.len() < 2 {
        return Err("lambda expects at least a body".to_string());
    }
    let lambda_items = &exprs[1..];
    let (args, body) = match lambda_items {
        [Expression::Apply(param_items), body_forms @ ..]
            if !body_forms.is_empty()
                && !matches!(param_items.first(), Some(Expression::Word(head)) if head == "vector" || head == "tuple") =>
        {
            let body = if body_forms.len() == 1 {
                body_forms[0].clone()
            } else {
                transform_do(
                    std::iter::once(Expression::Word("do".to_string()))
                        .chain(body_forms.iter().cloned())
                        .collect(),
                    binding_counter,
                )?
            };
            (param_items.as_slice(), body)
        }
        _ => {
            let args = &exprs[1..exprs.len() - 1];
            let body = exprs.last().unwrap().clone();
            (args, body)
        }
    };

    // look for destructuring patterns in args
    let mut new_bindings = vec![];
    let mut new_args = Vec::new();
    for (j, arg) in args.iter().enumerate() {
        match arg {
            Expression::Apply(array_exprs) => {
                if let [Expression::Word(ref array_kw), ref _elements @ ..] = &array_exprs[..] {
                    match array_kw.as_str() {
                        "vector" => {
                            // Vector destructuring pattern
                            let temp_arg_name = format!(
                                "_args{}_{}",
                                j,
                                next_destructure_temp("arg", j, binding_counter)
                            );
                            let bindings = destructure_vector_pattern(
                                arg,
                                temp_arg_name.clone(),
                                j,
                                binding_counter,
                            )?;
                            new_bindings.extend(bindings);
                            new_args.push(Expression::Word(temp_arg_name));
                            continue;
                        }
                        "tuple" => {
                            // Tuple destructuring pattern - use recursive destructuring
                            let temp_arg_name = format!(
                                "_args{}_{}",
                                j,
                                next_destructure_temp("arg", j, binding_counter)
                            );
                            let (bindings, _) = destructure_pattern(
                                arg,
                                Expression::Word(temp_arg_name.clone()),
                                j,
                                binding_counter,
                            )?;
                            new_bindings.extend(bindings);
                            new_args.push(Expression::Word(temp_arg_name));
                            continue;
                        }
                        _ => new_args.push(arg.clone()),
                    }
                } else {
                    // It was NOT a destructuring pattern - skip
                    new_args.push(arg.clone());
                }
            }
            // Repeated discards are separate argument slots. Keep the last
            // spelling for compatibility with existing name lookup.
            Expression::Word(name)
                if matches!(name.as_str(), "_" | ".")
                    && args[j + 1..].iter().any(|other| {
                        matches!(other, Expression::Word(next) if next == name)
                    }) =>
            {
                new_args.push(Expression::Word(next_destructure_temp("discard", j, binding_counter)));
            }
            _ => new_args.push(arg.clone()),
        }
    }

    // wrap body with new bindings
    let new_body = if !new_bindings.is_empty() {
        let mut do_exprs = new_bindings;
        do_exprs.push(body);
        Expression::Apply(
            std::iter::once(Expression::Word("do".to_string()))
                .chain(do_exprs.into_iter())
                .collect(),
        )
    } else {
        body
    };

    // rebuild lambda with transformed args and body
    let mut lambda_exprs = vec![Expression::Word("lambda".to_string())];
    lambda_exprs.extend(new_args);
    lambda_exprs.push(new_body);
    Ok(Expression::Apply(lambda_exprs))
}

fn ensure_do_body_with_trailing_nil(body_expr: Expression) -> Expression {
    match body_expr {
        Expression::Apply(mut body_items) if matches!(body_items.first(), Some(Expression::Word(head)) if head == "do") =>
        {
            body_items.push(Expression::Word("nil".to_string()));
            Expression::Apply(body_items)
        }
        other => Expression::Apply(vec![
            Expression::Word("do".to_string()),
            other,
            Expression::Word("nil".to_string()),
        ]),
    }
}

fn normalize_loop_while_body_from_arg(body_arg: &Expression) -> Result<Expression, String> {
    match body_arg {
        Expression::Apply(items) if !items.is_empty() => {
            if let Expression::Word(head) = &items[0] {
                if head == "lambda" {
                    if items.len() < 2 {
                        return Err(format!(
                            "loop condition form lambda missing body\n{}",
                            body_arg.to_lisp()
                        ));
                    }
                    let params = &items[1..items.len() - 1];
                    let param_count = params.len();
                    if param_count != 0 {
                        return Err(format!(
                            "loop condition form expects lambda with 0 parameters, found {}\n{}",
                            param_count,
                            body_arg.to_lisp()
                        ));
                    }
                    return Ok(Expression::Apply(vec![body_arg.clone()]));
                }
            }
            Ok(body_arg.clone())
        }
        Expression::Word(name) => Ok(Expression::Apply(vec![Expression::Word(name.clone())])),
        _ => Ok(body_arg.clone()),
    }
}

fn loop_while_transform(
    mut exprs: Vec<Expression>,
    binding_counter: &mut usize,
) -> Result<Expression, String> {
    exprs.remove(0);
    let len = exprs.len();
    if len < 2 {
        return Err(format!(
            "while expects at least 2 arguments: condition and body expression(s), got {}\n{}",
            len,
            exprs
                .into_iter()
                .map(|e| e.to_lisp())
                .collect::<Vec<String>>()
                .join(" ")
        ));
    }

    let condition = exprs[0].clone();
    let raw_body = if len == 2 {
        normalize_loop_while_body_from_arg(&exprs[1])?
    } else {
        let mut do_items = Vec::with_capacity(len);
        do_items.push(Expression::Word("do".to_string()));
        do_items.extend(exprs[1..].iter().cloned());
        transform_do(do_items, binding_counter)?
    };
    let body_with_unit = ensure_do_body_with_trailing_nil(raw_body);
    Ok(Expression::Apply(vec![
        Expression::Word("while".to_string()),
        condition,
        body_with_unit,
    ]))
}

fn cdr_transform(mut exprs: Vec<Expression>) -> Result<Expression, String> {
    exprs.remove(0);
    if exprs.is_empty() {
        return Err("cdr requires at least 1 argument".to_string());
    }
    if exprs.len() == 1 {
        return Ok(Expression::Apply(vec![
            Expression::Word("cdr".to_string()),
            Expression::Int(1),
            exprs.remove(0),
        ]));
    }
    if exprs.len() == 2 {
        return Ok(Expression::Apply(vec![
            Expression::Word("cdr".to_string()),
            exprs.remove(0),
            exprs.remove(0),
        ]));
    }
    Err("cdr accepts a vector, or an offset followed by a vector".to_string())
}

fn accessor_transform(mut exprs: Vec<Expression>) -> Result<Expression, String> {
    exprs.remove(0);
    if exprs.is_empty() {
        return Err("get requires at least 1 argument".to_string());
    }
    if exprs.len() == 1 {
        return Ok(Expression::Apply(vec![
            Expression::Word("get".to_string()),
            Expression::Int(0),
            exprs.remove(0),
        ]));
    }
    let target = exprs.pop().expect("checked non-empty");
    let mut acc = target;
    for index in exprs {
        acc = Expression::Apply(vec![Expression::Word("get".to_string()), index, acc]);
    }
    Ok(acc)
}

fn setter_transform(mut exprs: Vec<Expression>) -> Result<Expression, String> {
    if exprs.len() < 4 {
        return Err("set! requires at least 3 arguments".to_string());
    }
    if exprs.len() == 4 {
        return Ok(Expression::Apply(exprs));
    }
    exprs.remove(0);
    let target = exprs.pop().unwrap();
    let value = exprs.pop().unwrap();
    let set_idx = exprs.pop().unwrap();
    let mut acc = target;
    for e in exprs {
        acc = Expression::Apply(vec![Expression::Word("get".to_string()), e, acc]);
    }
    Ok(Expression::Apply(vec![
        Expression::Word("set!".to_string()),
        set_idx,
        value,
        acc,
    ]))
}

fn integer_transform(mut exprs: Vec<Expression>) -> Result<Expression, String> {
    if exprs.len() != 3 {
        return Err("integer requires exactly 2 arguments: a name and a value".to_string());
    }
    exprs.remove(0);
    Ok(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        exprs[0].clone(),
        Expression::Apply(vec![Expression::Word("int".to_string()), exprs[1].clone()]),
    ]))
}
fn dec_transform(mut exprs: Vec<Expression>) -> Result<Expression, String> {
    if exprs.len() != 3 {
        return Err("fixed requires exactly 2 arguments: a name and a value".to_string());
    }
    exprs.remove(0);
    Ok(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        exprs[0].clone(),
        Expression::Apply(vec![Expression::Word("dec".to_string()), exprs[1].clone()]),
    ]))
}
fn boolean_transform(mut exprs: Vec<Expression>) -> Result<Expression, String> {
    if exprs.len() != 3 {
        return Err("boolean requires exactly 2 arguments: a name and a value".to_string());
    }
    exprs.remove(0);
    match &exprs[1] {
        Expression::Word(x) => {
            if x != "true" && x != "false" {
                return Err(format!(
                    "Booleans variables only be assigned to true or false but got: {}",
                    x
                ));
            }
        }
        Expression::Apply(x) => {
            let Some(Expression::Word(y)) = x.first() else {
                return Err("Boolean value must be a boolean expression".to_string());
            };
            if y != "="
                && y != ">"
                && y != "<"
                && y != "<="
                && y != ">="
                && y != "not"
                && y != "or"
                && y != "and"
            {
                return Err(format!(
                    "Booleans variables only be assigned to results of boolean expressions but got: {}",
                    y
                ));
            }
        }
        x => {
            return Err(format!(
                "Booleans variables only be assigned to true or false but got : {:?}",
                x
            ));
        }
    }
    Ok(Expression::Apply(vec![
        Expression::Word("let".to_string()),
        exprs[0].clone(),
        Expression::Apply(vec![Expression::Word("bool".to_string()), exprs[1].clone()]),
    ]))
}
fn minus_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Int(0),
        1 => Expression::Apply(vec![
            Expression::Word("*".to_string()),
            exprs.remove(0),
            Expression::Int(-1),
        ]),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("-".to_string()), acc, next])
            })
        }
    }
}
fn minusf_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Int(0),
        1 => Expression::Apply(vec![
            Expression::Word("*.".to_string()),
            exprs.remove(0),
            Expression::Dec(DecimalLiteral::integer(-1)),
        ]),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("-.".to_string()), acc, next])
            })
        }
    }
}
fn plus_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Int(1),
        1 => right_partial_transform("+", exprs.remove(0)),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("+".to_string()), acc, next])
            })
        }
    }
}

fn plusf_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Dec(DecimalLiteral::integer(1)),
        1 => right_partial_transform("+.", exprs.remove(0)),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("+.".to_string()), acc, next])
            })
        }
    }
}

fn cons_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Apply(vec![Expression::Word("vector".to_string())]),
        1 => right_partial_transform("cons", exprs.remove(0)),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("cons".to_string()), acc, next])
            })
        }
    }
}
// fn combinator_transform(mut exprs: Vec<Expression>) -> Result<Expression, String> {
//     // Remove the "\"
//     exprs.remove(0);

//     if exprs.is_empty() {
//         return Err("(\\) requires at least one function".into());
//     }

//     // First item is the function being partially applied
//     let func: Expression = exprs.remove(0);

//     Ok(Expression::Apply(
//         vec![
//             Expression::Word(format!("std/fn/combinator/{}", exprs.len() + 1)),
//             func,
//         ]
//         .into_iter()
//         .chain(exprs)
//         .collect(),
//     ))
// }

enum DestructuringKind {
    Tuple,
    Vector,
    Record,
}
fn destructuring_kind(pattern: &Expression) -> Option<DestructuringKind> {
    match pattern {
        Expression::Apply(exprs) => match exprs.as_slice() {
            [Expression::Word(kw), ..] if kw == "tuple" => Some(DestructuringKind::Tuple),
            [Expression::Word(kw), ..] if kw == "vector" => Some(DestructuringKind::Vector),
            [Expression::Word(_), _, ..] => Some(DestructuringKind::Record),
            _ => None,
        },
        _ => None,
    }
}
fn transform_let_destructuring_in_do(
    exprs: Vec<Expression>,
    binding_counter: &mut usize,
) -> Result<Vec<Expression>, String> {
    let mut new_exprs = Vec::new();

    for expr in exprs {
        if let Expression::Apply(let_items) = &expr {
            if let_items.len() >= 3 {
                if let Expression::Word(kw) = &let_items[0] {
                    if kw == "let" {
                        let pattern = &let_items[1];
                        let value_expr = &let_items[2];

                        if let Some(kind) = destructuring_kind(pattern) {
                            let prefix = match kind {
                                DestructuringKind::Tuple => "tuple",
                                DestructuringKind::Vector => "vec",
                                DestructuringKind::Record => "record",
                            };

                            let temp_var = next_destructure_temp(
                                &format!("let_temp_{}", prefix),
                                10000,
                                binding_counter,
                            );

                            let temp_binding = Expression::Apply(vec![
                                Expression::Word(kw.clone()),
                                Expression::Word(temp_var.clone()),
                                value_expr.clone(),
                            ]);

                            // We use a high arg_index to avoid clashes with lambda's _args prefix
                            // Nested temp variables will be _temp_10000_X which won't conflict
                            let (destructured_bindings, _) = destructure_pattern(
                                pattern,
                                Expression::Word(temp_var),
                                10000, // Use high index to avoid conflicts with lambda's small indices
                                binding_counter,
                            )?;

                            // Add temp binding first, then destructured bindings
                            new_exprs.push(temp_binding);
                            new_exprs.extend(destructured_bindings);
                        } else {
                            // Not a destructuring pattern, keep as is
                            new_exprs.push(expr);
                        }

                        continue;
                    }
                }
            }
        }

        // Not a let binding, keep as is
        new_exprs.push(expr);
    }

    Ok(new_exprs)
}

fn transform_do(
    mut exprs: Vec<Expression>,
    binding_counter: &mut usize,
) -> Result<Expression, String> {
    exprs.remove(0);
    let exprs_with_destructured_lets = transform_let_destructuring_in_do(exprs, binding_counter)?;
    Ok(Expression::Apply(
        vec![Expression::Word("do".to_string())]
            .into_iter()
            .chain(exprs_with_destructured_lets)
            .collect(),
    ))
}

fn fresh_block_binding(name: &str, binding_counter: &mut usize) -> String {
    let id = *binding_counter;
    *binding_counter += 1;
    format!("__block_{}_{}", id, name)
}

pub(crate) fn contract_argument_digits(name: &str) -> Option<&str> {
    name.strip_prefix("arg-")
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn rename_block_sequence(
    exprs: Vec<Expression>,
    names: &mut HashMap<String, String>,
    binding_counter: &mut usize,
) -> Vec<Expression> {
    // Pair each declaration with its binding without bringing the binding
    // into scope early. Contract parameters shadow enclosing block names.
    let mut pending = HashMap::new();
    let mut renamed = Vec::with_capacity(exprs.len());
    let mut forms = exprs.into_iter();
    while let Some(expr) = forms.next() {
        if let Expression::Apply(items) = &expr {
            if let [Expression::Word(kw), Expression::Word(name), typ, clauses @ ..] =
                items.as_slice()
            {
                if kw == "sig" {
                    let fresh = pending
                        .entry(name.clone())
                        .or_insert_with(|| fresh_block_binding(name, binding_counter));
                    let mut scope = names.clone();
                    scope.retain(|key, _| {
                        key != "result" && contract_argument_digits(key).is_none()
                    });
                    for next in forms.as_slice() {
                        let Expression::Apply(binding) = next else {
                            continue;
                        };
                        let [Expression::Word(op), Expression::Word(bound), Expression::Apply(lambda)] =
                            binding.as_slice()
                        else {
                            continue;
                        };
                        if bound == name && matches!(op.as_str(), "let" | "letrec") {
                            for param in lambda.iter().skip(1).take(lambda.len().saturating_sub(2))
                            {
                                if let Expression::Word(param) = param {
                                    scope.remove(param);
                                }
                            }
                            break;
                        }
                    }
                    let mut sig = vec![
                        items[0].clone(),
                        Expression::Word(fresh.clone()),
                        typ.clone(),
                    ];
                    sig.extend(
                        clauses
                            .iter()
                            .cloned()
                            .map(|clause| rename_block_expr(clause, &mut scope, binding_counter)),
                    );
                    renamed.push(Expression::Apply(sig));
                    continue;
                }
            }
        }
        renamed.push(rename_block_sequence_item(
            expr,
            names,
            &mut pending,
            binding_counter,
        ));
    }
    renamed
}

fn rename_block_sequence_item(
    expr: Expression,
    names: &mut HashMap<String, String>,
    pending: &mut HashMap<String, String>,
    binding_counter: &mut usize,
) -> Expression {
    let Expression::Apply(items) = expr else {
        return rename_block_expr(expr, names, binding_counter);
    };
    if let [Expression::Word(kw), Expression::Word(name), rhs, ..] = &items[..] {
        if kw == "let" || kw == "letrec" || kw == "mut" {
            let fresh = pending
                .remove(name)
                .unwrap_or_else(|| fresh_block_binding(name, binding_counter));
            let renamed_rhs = if kw == "letrec" {
                let mut recursive_names = names.clone();
                recursive_names.insert(name.clone(), fresh.clone());
                rename_block_expr(rhs.clone(), &mut recursive_names, binding_counter)
            } else {
                rename_block_expr(rhs.clone(), names, binding_counter)
            };
            names.insert(name.clone(), fresh.clone());
            return Expression::Apply(vec![
                Expression::Word(kw.clone()),
                Expression::Word(fresh),
                renamed_rhs,
            ]);
        }
    }
    rename_block_expr(Expression::Apply(items), names, binding_counter)
}

fn rename_block_expr(
    expr: Expression,
    names: &mut HashMap<String, String>,
    binding_counter: &mut usize,
) -> Expression {
    match expr {
        Expression::Word(name) => names
            .get(&name)
            .cloned()
            .map(Expression::Word)
            .unwrap_or(Expression::Word(name)),
        Expression::Int(_) | Expression::Dec(_) => expr,
        Expression::Apply(items) if items.is_empty() => Expression::Apply(items),
        Expression::Apply(items) => {
            if matches!(items.first(), Some(Expression::Word(op)) if op == "do") {
                let mut iter = items.into_iter();
                let head = iter.next().expect("non-empty application");
                let renamed = rename_block_sequence(iter.collect(), names, binding_counter);
                return Expression::Apply(std::iter::once(head).chain(renamed).collect());
            }
            if matches!(items.first(), Some(Expression::Word(op)) if op == "lambda") {
                let last = items.len().saturating_sub(1);
                let mut lambda_names = names.clone();
                for param in items.iter().skip(1).take(last.saturating_sub(1)) {
                    let mut bound = HashSet::new();
                    collect_pattern_words(param, &mut bound);
                    for name in bound {
                        lambda_names.remove(&name);
                    }
                }
                return Expression::Apply(
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(idx, item)| {
                            if idx == last {
                                rename_block_expr(item, &mut lambda_names, binding_counter)
                            } else {
                                item
                            }
                        })
                        .collect(),
                );
            }
            Expression::Apply(
                items
                    .into_iter()
                    .map(|item| rename_block_expr(item, names, binding_counter))
                    .collect(),
            )
        }
    }
}

fn transform_block(
    mut exprs: Vec<Expression>,
    binding_counter: &mut usize,
) -> Result<Expression, String> {
    exprs.remove(0);
    if exprs.is_empty() {
        return Err("block requires at least one expression".to_string());
    }
    let mut names = HashMap::new();
    let renamed = rename_block_sequence(exprs, &mut names, binding_counter);
    transform_do(
        std::iter::once(Expression::Word("do".to_string()))
            .chain(renamed)
            .collect(),
        binding_counter,
    )
}

fn right_partial_transform(op: &str, first: Expression) -> Expression {
    let arg = Expression::Word("_x".to_string());
    Expression::Apply(vec![
        Expression::Word("lambda".to_string()),
        arg.clone(),
        Expression::Apply(vec![Expression::Word(op.to_string()), first, arg]),
    ])
}

fn and_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Int(1),
        1 => right_partial_transform("and", exprs.remove(0)),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("and".to_string()), acc, next])
            })
        }
    }
}

fn or_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Int(1),
        1 => right_partial_transform("or", exprs.remove(0)),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("or".to_string()), acc, next])
            })
        }
    }
}
fn mult_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Int(1),
        1 => right_partial_transform("*", exprs.remove(0)),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("*".to_string()), acc, next])
            })
        }
    }
}
fn multf_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Dec(DecimalLiteral::integer(1)),
        1 => right_partial_transform("*.", exprs.remove(0)),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("*.".to_string()), acc, next])
            })
        }
    }
}
fn div_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Int(1),
        1 => right_partial_transform("/", exprs.remove(0)),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("/".to_string()), acc, next])
            })
        }
    }
}
fn divf_transform(mut exprs: Vec<Expression>) -> Expression {
    exprs.remove(0);

    match exprs.len() {
        0 => Expression::Dec(DecimalLiteral::integer(1)),
        1 => right_partial_transform("/.", exprs.remove(0)),
        _ => {
            let first = exprs.remove(0);
            exprs.into_iter().fold(first, |acc, next| {
                Expression::Apply(vec![Expression::Word("/.".to_string()), acc, next])
            })
        }
    }
}
fn if_transform(mut exprs: Vec<Expression>) -> Result<Expression, String> {
    exprs.remove(0);
    if exprs.len() != 2 && exprs.len() != 3 {
        return Err(format!(
            "if expects 2 or 3 arguments after 'if' (condition, then[, else]); got {}",
            exprs.len()
        ));
    }
    Ok(Expression::Apply(vec![
        Expression::Word("if".to_string()),
        exprs[0].clone(),
        exprs[1].clone(),
        if exprs.len() == 2 {
            Expression::Word("nil".to_string())
        } else {
            exprs[2].clone()
        },
    ]))
}
fn is_decimal(s: &str) -> bool {
    if s == "-" || s == "+" {
        return false;
    }

    let trimmed = if let Some(stripped) = s.strip_prefix('-') {
        stripped
    } else {
        s
    };

    if !trimmed.contains('.') {
        return false;
    }

    let mut parts = trimmed.split('.');

    let before = parts.next().unwrap_or("");
    let after = parts.next().unwrap_or("");

    if parts.next().is_some() {
        return false;
    }

    let has_digit =
        before.chars().any(|c| c.is_ascii_digit()) || after.chars().any(|c| c.is_ascii_digit());
    if !has_digit {
        return false;
    }

    for c in before.chars() {
        if !c.is_ascii_digit() {
            return false;
        }
    }

    for c in after.chars() {
        if !c.is_ascii_digit() {
            return false;
        }
    }

    true
}

fn is_integer(s: &str) -> bool {
    if s == "-" || s == "+ " {
        return false;
    }
    if !s.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let trimmed = if let Some(stripped) = s.strip_prefix('-') {
        stripped
    } else {
        s
    };
    for c in trimmed.chars() {
        if !c.is_ascii_digit() {
            return false;
        }
    }
    true
}
#[allow(unused_macros)]
macro_rules! s {
    ($s:expr) => {
        $s.to_string()
    };
}

/// An exact base-10 literal as written in Calque source.
///
/// Runtime `Dec` values are scaled i32 integers, but keeping the source value
/// in decimal form until lowering avoids routing literals through binary
/// floating point and losing precision before they reach that representation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DecimalLiteral {
    mantissa: i128,
    fractional_digits: u32,
}

impl DecimalLiteral {
    pub fn parse(source: &str) -> Result<Self, String> {
        let (negative, unsigned) = match source.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, source),
        };
        let (whole, fraction) = unsigned
            .split_once('.')
            .ok_or_else(|| format!("Bad dec '{}': missing decimal point", source))?;
        let digits = format!("{}{}", if whole.is_empty() { "0" } else { whole }, fraction);
        let magnitude = digits
            .parse::<i128>()
            .map_err(|error| format!("Bad dec '{}': {}", source, error))?;
        let mantissa = if negative {
            magnitude
                .checked_neg()
                .ok_or_else(|| format!("Bad dec '{}': value is too large", source))?
        } else {
            magnitude
        };
        Ok(Self {
            mantissa,
            fractional_digits: fraction.len() as u32,
        })
    }

    pub const fn integer(value: i64) -> Self {
        Self {
            mantissa: value as i128,
            fractional_digits: 0,
        }
    }

    pub fn from_scaled(value: i64, scale: i64) -> Self {
        debug_assert!(scale > 0);
        let mut digits = 0;
        let mut remaining = scale;
        while remaining > 1 && remaining % 10 == 0 {
            remaining /= 10;
            digits += 1;
        }
        debug_assert_eq!(remaining, 1);
        Self {
            mantissa: value as i128,
            fractional_digits: digits,
        }
    }

    /// Quantize to a runtime fixed-point integer using decimal round-half-even.
    /// This makes exact halfway literals deterministic without inheriting a
    /// binary floating-point approximation's accidental rounding direction.
    pub fn scaled_i64(self, scale: i64) -> Option<i64> {
        let denominator = 10_i128.checked_pow(self.fractional_digits)?;
        let numerator = self.mantissa.checked_mul(scale as i128)?;
        let quotient = numerator / denominator;
        let remainder = numerator % denominator;
        let twice_remainder = remainder.checked_abs()?.checked_mul(2)?;
        let rounds_away =
            twice_remainder > denominator || (twice_remainder == denominator && quotient % 2 != 0);
        let rounded = if rounds_away {
            quotient.checked_add(if numerator < 0 { -1 } else { 1 })?
        } else {
            quotient
        };
        i64::try_from(rounded).ok()
    }

    pub const fn is_zero(self) -> bool {
        self.mantissa == 0
    }
}

impl std::fmt::Display for DecimalLiteral {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let negative = self.mantissa < 0;
        let magnitude = self.mantissa.unsigned_abs().to_string();
        if negative {
            write!(f, "-")?;
        }
        if self.fractional_digits == 0 {
            return write!(f, "{}.0", magnitude);
        }
        let digits = self.fractional_digits as usize;
        if magnitude.len() <= digits {
            write!(f, "0.{:0>width$}", magnitude, width = digits)
        } else {
            let split = magnitude.len() - digits;
            write!(f, "{}.{}", &magnitude[..split], &magnitude[split..])
        }
    }
}

impl std::fmt::Debug for DecimalLiteral {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

#[derive(Debug, Clone)]
pub enum Expression {
    Int(i32),
    Dec(DecimalLiteral),
    Word(String),
    Apply(Vec<Expression>),
}

impl Expression {
    // pub fn to_rust(&self) -> String {
    //     match self {
    //         Expression::Int(n) => format!("Int({})", n),
    //         Expression::Dec(n) => format!("Dec({:?})", n),
    //         Expression::Word(w) => format!("Word(s!({:?}))", w),
    //         Expression::Apply(exprs) => {
    //             let inner: Vec<String> = exprs.iter().map(|e| e.to_rust()).collect();
    //             format!("Apply(vec![{}])", inner.join(", "))
    //         }
    //     }
    // }
    pub fn to_lisp(&self) -> String {
        match self {
            Expression::Word(w) => w.clone(),
            Expression::Int(a) => a.to_string(),
            Expression::Dec(a) => a.to_string(),
            Expression::Apply(items) => {
                if items.is_empty() {
                    return "()".to_string();
                }
                let parts: Vec<String> = items.iter().map(|e| e.to_lisp()).collect();
                format!("({})", parts.join(" "))
            }
        }
    }
}

fn wrap_top_level_do(exprs: Vec<Expression>) -> Expression {
    Expression::Apply(
        std::iter::once(Expression::Word("do".to_string()))
            .chain(exprs)
            .collect(),
    )
}

fn wrap_runtime_top_level_do(exprs: Vec<Expression>) -> Expression {
    if exprs.is_empty() {
        return Expression::Apply(vec![
            Expression::Word("do".to_string()),
            Expression::Word("nil".to_string()),
        ]);
    }
    wrap_top_level_do(exprs)
}

pub fn merge_std_and_program(program: &str, std: Vec<Expression>) -> Result<Expression, String> {
    match preprocess(&program) {
        Ok(preprocessed) => match parse(&preprocessed) {
            Ok(exprs) => {
                let (exprs, std) = prepare_program_with_macros(exprs, std)?;
                let mut desugared = Vec::new();
                let mut desugared_std = Vec::new();
                let mut binding_counter = 0usize;
                for expr in std {
                    let source_form = expr.to_lisp();
                    match desugar_with_counter(expr, &mut binding_counter) {
                        Ok(expr) => desugared_std.push(expr),
                        Err(e) => {
                            return Err(with_source_form(e, &source_form));
                        }
                    }
                }
                for expr in exprs {
                    let source_form = expr.to_lisp();
                    match desugar_with_counter(expr, &mut binding_counter) {
                        Ok(expr) => desugared.push(expr),
                        Err(e) => {
                            return Err(with_source_form(e, &source_form));
                        }
                    }
                }
                let mut used: HashSet<String> = HashSet::new();
                for e in &desugared {
                    let mut scoped = HashSet::new();
                    collect_free_idents(e, &mut scoped, &mut used);
                }
                let mut definitions: HashSet<String> = HashSet::new();
                for expr in &desugared {
                    if let Expression::Apply(list) = expr {
                        if let Some(Expression::Word(kw)) = list.first() {
                            if matches!(kw.as_str(), "let" | "letrec") {
                                if let Some(pattern) = list.get(1) {
                                    collect_let_pattern_bindings(pattern, &mut definitions);
                                }
                                continue;
                            }
                            let name = if kw == "extern" {
                                list.get(3)
                            } else {
                                list.get(1)
                            };
                            if (kw == "mut"
                                || kw == "extern"
                                || kw == "sig"
                                || kw == "enum"
                                || kw == "record")
                                && matches!(name, Some(Expression::Word(_)))
                            {
                                let Expression::Word(name) = name.unwrap() else {
                                    unreachable!()
                                };
                                definitions.insert(name.to_string());
                            }
                        }
                    }
                }

                let shaken_std = tree_shake(desugared_std, &used, &mut definitions);
                let top_level =
                    transform_let_destructuring_in_do(desugared.to_vec(), &mut binding_counter)?;
                let wrapped =
                    wrap_runtime_top_level_do(shaken_std.into_iter().chain(top_level).collect());
                Ok(wrapped)
            }
            Err(e) => {
                return Err(e);
            }
        },
        Err(e) => {
            return Err(e);
        }
    }
}

pub fn build(program: &str) -> Result<Expression, String> {
    let preprocessed = preprocess(program)?;
    let exprs = parse(&preprocessed)?;
    let (exprs, _std) = prepare_program_with_macros(exprs, Vec::new())?;

    let mut desugared = Vec::new();
    let mut binding_counter = 0usize;
    for expr in exprs {
        let source_form = expr.to_lisp();
        desugared.push(
            desugar_with_counter(expr, &mut binding_counter)
                .map_err(|error| with_source_form(error, &source_form))?,
        );
    }

    let top_level = transform_let_destructuring_in_do(desugared, &mut binding_counter)?;
    Ok(wrap_runtime_top_level_do(top_level))
}

/// Attach the original surface form to a desugaring error.  Desugaring creates
/// temporary names and rewrites applications, so reporting only the internal
/// error often leaves the LSP with no text it can map back to the user file.
/// Keeping the form on its own line also lets the existing diagnostic range
/// extractor highlight the complete source expression.
fn with_source_form(error: String, source_form: &str) -> String {
    if error.lines().any(|line| line.trim() == source_form) {
        error
    } else {
        format!("{}\n{}", error, source_form)
    }
}

pub fn build_library(program: &str) -> Result<Expression, String> {
    let preprocessed = preprocess(program)?;
    let exprs = parse(&preprocessed)?;
    Ok(wrap_top_level_do(normalize_tuple_arity_program(
        flatten_top_level_dos(exprs),
    )))
}
