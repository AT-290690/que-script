use crate::infer::{infer_with_builtins_typed, EffectFlags, InferErrorScope, TypedExpression};
use crate::parser::{self, Expression};
use crate::types::{create_builtin_environment, Type, TypeEnv};
use std::collections::{HashMap, HashSet};

pub const LSP_SPECIAL_KEYWORD_SIGNATURES: [(&str, &str); 35] = [
    ("sig", "name -> Type -> contract clauses... -> ()"),
    ("let", "name -> value -> () (immutable binding)"),
    (
        "letrec",
        "name -> value -> () (recursive immutable binding)",
    ),
    ("lambda", "parameters -> body... -> function"),
    ("mut", "name -> value -> () (mutable binding)"),
    ("block", "expression... -> T (lexical sequence)"),
    ("do", "expression... -> T (sequence)"),
    ("if", "Bool -> T -> T -> T"),
    ("cond", "Bool -> T ... -> T"),
    ("while", "Bool -> body... -> ()"),
    ("loop", "binding -> Bool -> body... -> ()"),
    ("alter!", "T -> T -> ()"),
    ("&alter!", "[T] -> T -> ()"),
    ("vector", "T... -> [T]"),
    ("string", "Char... -> [Char]"),
    ("integers", "Int... -> [Int]"),
    ("bools", "Bool... -> [Bool]"),
    ("decimals", "Dec... -> [Dec]"),
    ("strings", "[Char]... -> [[Char]]"),
    ("tuple", "T... -> {T...}"),
    ("letmacro", "compile-time macro definition"),
    ("quote", "compile-time syntax quote"),
    ("qq", "compile-time quasiquote"),
    ("uq", "compile-time unquote"),
    ("uqs", "compile-time unquote-splice"),
    ("gensym", "compile-time fresh symbol"),
    ("macroexpand", "compile-time full macro expansion"),
    ("macroexpand-1", "compile-time single-step macro expansion"),
    ("enum", "Name [T K ...] -> Variant... -> ()"),
    ("record", "Name [T K ...] -> field -> Type ... -> ()"),
    ("match", "Enum -> Variant -> T ... -> T"),
    ("requires", "signature precondition clause"),
    ("ensures", "signature postcondition clause"),
    ("old", "postcondition call-entry snapshot: (old parameter)"),
    ("=~", "Enum -> Enum -> Bool"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CorePosition {
    pub line: u32,
    pub character: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoreRange {
    pub start: CorePosition,
    pub end: CorePosition,
}

pub fn normalize_signature(signature: &str) -> String {
    let trimmed = signature.trim();
    let without_quantifier = if let Some(dot_idx) = trimmed.find('.') {
        let prefix = trimmed[..dot_idx].trim();
        let looks_like_quantifier = is_quantifier_prefix(prefix);
        if looks_like_quantifier {
            trimmed[dot_idx + 1..].trim()
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    strip_type_var_numbers(without_quantifier)
}

pub fn normalize_diagnostic_message(message: &str) -> String {
    restore_generated_source_names(&strip_numbered_type_var_names(message))
}

fn is_quantifier_prefix(prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }

    let chars: Vec<char> = prefix.chars().collect();
    let mut i = 0usize;
    let mut saw_any = false;

    while i < chars.len() {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == ',') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }

        if chars[i] != 'T' {
            return false;
        }
        saw_any = true;
        i += 1;

        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }

        let digit_start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        if i == digit_start {
            return false;
        }
    }

    saw_any
}

pub fn strip_type_var_numbers(input: &str) -> String {
    const CANONICAL_TYPE_VAR_NAMES: [&str; 24] = [
        "T", "K", "V", "R", "S", "U", "W", "X", "Y", "Z", "A", "B", "C", "D", "E", "F", "G", "H",
        "I", "J", "L", "M", "N", "P",
    ];

    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == 'T' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let digit_start = j;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > digit_start {
                let raw_name: String = chars[i..j].iter().collect();
                let canonical = if let Some(existing) = seen.get(&raw_name) {
                    existing.clone()
                } else {
                    let next_name = if seen.len() < CANONICAL_TYPE_VAR_NAMES.len() {
                        CANONICAL_TYPE_VAR_NAMES[seen.len()].to_string()
                    } else {
                        format!("T{}", seen.len() + 1)
                    };
                    seen.insert(raw_name, next_name.clone());
                    next_name
                };
                out.push_str(&canonical);
                i = j;
                continue;
            }
            if is_bare_canonical_type_var(&chars, i, &CANONICAL_TYPE_VAR_NAMES) {
                let canonical =
                    canonicalize_bare_type_var(chars[i], &mut seen, &CANONICAL_TYPE_VAR_NAMES);
                out.push_str(&canonical);
                i += 1;
                continue;
            }
        } else if is_bare_canonical_type_var(&chars, i, &CANONICAL_TYPE_VAR_NAMES) {
            let canonical =
                canonicalize_bare_type_var(chars[i], &mut seen, &CANONICAL_TYPE_VAR_NAMES);
            out.push_str(&canonical);
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn strip_numbered_type_var_names(input: &str) -> String {
    const CANONICAL_TYPE_VAR_NAMES: [&str; 24] = [
        "T", "K", "V", "R", "S", "U", "W", "X", "Y", "Z", "A", "B", "C", "D", "E", "F", "G", "H",
        "I", "J", "L", "M", "N", "P",
    ];

    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == 'T' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let digit_start = j;
            while j < chars.len() && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j > digit_start {
                let raw_name: String = chars[i..j].iter().collect();
                let canonical = if let Some(existing) = seen.get(&raw_name) {
                    existing.clone()
                } else {
                    let next_name = if seen.len() < CANONICAL_TYPE_VAR_NAMES.len() {
                        CANONICAL_TYPE_VAR_NAMES[seen.len()].to_string()
                    } else {
                        format!("T{}", seen.len() + 1)
                    };
                    seen.insert(raw_name, next_name.clone());
                    next_name
                };
                out.push_str(&canonical);
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn canonicalize_bare_type_var(
    ch: char,
    seen: &mut HashMap<String, String>,
    names: &[&str],
) -> String {
    let raw_name = ch.to_string();
    if seen.values().any(|existing| existing == &raw_name) {
        raw_name
    } else if let Some(existing) = seen.get(&raw_name) {
        existing.clone()
    } else {
        let next_name = if seen.len() < names.len() {
            names[seen.len()].to_string()
        } else {
            format!("T{}", seen.len() + 1)
        };
        seen.insert(raw_name, next_name.clone());
        next_name
    }
}

fn is_bare_canonical_type_var(chars: &[char], i: usize, names: &[&str]) -> bool {
    let ch = chars[i];
    if !names
        .iter()
        .any(|name| name.len() == 1 && name.starts_with(ch))
    {
        return false;
    }

    let prev_is_ident = i > 0 && is_type_identifier_char(chars[i - 1]);
    let next_is_ident = i + 1 < chars.len() && is_type_identifier_char(chars[i + 1]);
    !prev_is_ident && !next_is_ident
}

fn is_type_identifier_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '/'
}

pub fn build_base_environment(
    std_defs: &[Expression],
) -> (
    TypeEnv,
    u64,
    HashMap<String, String>,
    HashMap<String, EffectFlags>,
) {
    let (env, next_id) = create_builtin_environment(TypeEnv::new());

    let mut signatures = HashMap::new();
    for scope in &env.scopes {
        for (name, scheme) in scope {
            signatures
                .entry(name.clone())
                .or_insert_with(|| normalize_signature(&scheme.to_string()));
        }
    }

    for (name, signature) in infer_std_signatures(&env, next_id, std_defs) {
        signatures.insert(name, normalize_signature(&signature));
    }
    for (name, signature) in std_enum_constructor_signatures(std_defs) {
        signatures
            .entry(name)
            .or_insert_with(|| normalize_signature(&signature));
    }
    for (name, signature) in LSP_SPECIAL_KEYWORD_SIGNATURES {
        signatures
            .entry(name.to_string())
            .or_insert_with(|| normalize_signature(signature));
    }

    let mut std_effects = infer_std_effects(&env, next_id, std_defs);
    for spec in crate::externals::BUILTIN_HOST_EXTERNS {
        std_effects.insert(spec.local_name.to_string(), EffectFlags::IO);
    }

    (env, next_id, signatures, std_effects)
}

pub fn load_std_definitions() -> Vec<Expression> {
    let ast = crate::baked::load_ast();
    let mut defs = crate::baked::ast_to_definitions(ast, "active library").unwrap_or_default();
    let _ = crate::externals::extend_with_builtin_host_externs(&mut defs);
    // The browser playground has one deliberately sandboxed side effect:
    // `print!` writes to its result panel. Keep its diagnostics aligned with
    // that runner without teaching the browser LSP about the broader host API.
    let _ = crate::externals::extend_with_browser_output_extern(&mut defs);
    defs
}

pub fn collect_std_top_level_let_names(std_defs: &[Expression]) -> HashSet<String> {
    let mut names = HashSet::new();
    for expr in std_defs {
        if let Expression::Apply(items) = expr {
            if let [Expression::Word(keyword), Expression::Word(_enum_name), declared @ ..] =
                &items[..]
            {
                if keyword == "enum" {
                    let generic_count = source_enum_type_parameter_count(declared);
                    for variant in &declared[generic_count..] {
                        match variant {
                            Expression::Word(name) => {
                                names.insert(name.clone());
                            }
                            Expression::Apply(parts) => {
                                if let Some(Expression::Word(name)) = parts.first() {
                                    names.insert(name.clone());
                                }
                            }
                            Expression::Int(_) | Expression::Dec(_) => {}
                        }
                    }
                    continue;
                }
            }
            if let [Expression::Word(keyword), Expression::Word(_module), Expression::Word(_import), Expression::Word(name), _typ, ..] =
                &items[..]
            {
                if keyword == "extern" {
                    names.insert(name.clone());
                    continue;
                }
            }
            if let [Expression::Word(keyword), Expression::Word(name), _rhs, ..] = &items[..] {
                if keyword == "let"
                    || keyword == "letrec"
                    || keyword == "mut"
                    || keyword == "letmacro"
                {
                    names.insert(name.clone());
                }
            }
        }
    }
    names
}

pub fn infer_std_signatures(
    base_env: &TypeEnv,
    base_next_id: u64,
    std_defs: &[Expression],
) -> HashMap<String, String> {
    let mut raw_signatures: HashMap<String, Type> = HashMap::new();
    if std_defs.is_empty() {
        return HashMap::new();
    }

    let std_program = Expression::Apply(
        std::iter::once(Expression::Word("do".to_string()))
            .chain(std_defs.iter().cloned())
            .collect(),
    );

    if let Ok((_typ, typed)) =
        infer_with_builtins_typed(&std_program, (base_env.clone(), base_next_id))
    {
        collect_let_binding_types(&typed, &mut raw_signatures);
    }

    raw_signatures
        .into_iter()
        .map(|(name, typ)| (name, normalize_signature(&typ.to_string())))
        .collect()
}

fn std_enum_constructor_signatures(std_defs: &[Expression]) -> Vec<(String, String)> {
    let mut signatures = Vec::new();
    for definition in std_defs {
        let Expression::Apply(items) = definition else {
            continue;
        };
        let [Expression::Word(keyword), Expression::Word(enum_name), declared @ ..] = &items[..]
        else {
            continue;
        };
        if keyword != "enum" {
            continue;
        }
        let generic_count = source_enum_type_parameter_count(declared);
        let type_params = &declared[..generic_count];
        let result = source_nominal_type(enum_name, type_params);
        for variant in &declared[generic_count..] {
            match variant {
                Expression::Word(name) => signatures.push((name.clone(), result.clone())),
                Expression::Apply(parts) => {
                    let Some(Expression::Word(name)) = parts.first() else {
                        continue;
                    };
                    if parts.len() < 3 || parts.len() % 2 == 0 {
                        continue;
                    }
                    let mut signature = parts
                        .iter()
                        .skip(2)
                        .step_by(2)
                        .map(Expression::to_lisp)
                        .collect::<Vec<_>>();
                    signature.push(result.clone());
                    signatures.push((name.clone(), signature.join(" -> ")));
                }
                Expression::Int(_) | Expression::Dec(_) => {}
            }
        }
    }
    signatures
}

pub fn infer_std_effects(
    base_env: &TypeEnv,
    base_next_id: u64,
    std_defs: &[Expression],
) -> HashMap<String, EffectFlags> {
    if std_defs.is_empty() {
        return HashMap::new();
    }

    let std_program = Expression::Apply(
        std::iter::once(Expression::Word("do".to_string()))
            .chain(std_defs.iter().cloned())
            .collect(),
    );

    let mut effects: HashMap<String, EffectFlags> = HashMap::new();
    if let Ok((_typ, typed)) =
        infer_with_builtins_typed(&std_program, (base_env.clone(), base_next_id))
    {
        collect_let_binding_effects(&typed, &mut effects, &HashMap::new());
        let mut fallback = effects.clone();
        for _ in 0..8 {
            let mut next = fallback.clone();
            collect_let_binding_effects(&typed, &mut next, &fallback);
            if next == fallback {
                break;
            }
            fallback = next;
        }
        effects = fallback;
    }

    for (name, effect) in infer_std_effects_syntax(std_defs) {
        match effects.get(&name).copied() {
            Some(existing) if !should_replace_effect(existing, effect) => {}
            _ => {
                effects.insert(name, effect);
            }
        }
    }

    effects
}

fn infer_std_effects_syntax(std_defs: &[Expression]) -> HashMap<String, EffectFlags> {
    let mut bindings = Vec::new();
    for expr in std_defs {
        let Expression::Apply(items) = expr else {
            continue;
        };
        if let [Expression::Word(keyword), Expression::Word(name), rhs, ..] = &items[..] {
            if keyword == "let" || keyword == "letrec" || keyword == "mut" {
                bindings.push((name.clone(), rhs.clone()));
            }
        }
    }

    let mut effects = HashMap::new();
    for (name, _) in &bindings {
        effects.insert(name.clone(), EffectFlags::PURE);
    }

    let max_iters = bindings.len().saturating_mul(4).max(4);
    for _ in 0..max_iters {
        let mut changed = false;
        let previous = effects.clone();
        for (name, rhs) in &bindings {
            let effect = estimate_syntax_effect(rhs, &previous);
            if effects.get(name).copied() != Some(effect) {
                effects.insert(name.clone(), effect);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    effects
}

fn estimate_syntax_effect(
    expr: &Expression,
    known_effects: &HashMap<String, EffectFlags>,
) -> EffectFlags {
    match expr {
        Expression::Int(_) | Expression::Dec(_) => EffectFlags::PURE,
        Expression::Word(name) => known_effects
            .get(name)
            .copied()
            .or_else(|| known_symbol_effect(name))
            .unwrap_or(EffectFlags::PURE),
        Expression::Apply(items) => {
            if items.is_empty() {
                return EffectFlags::PURE;
            }

            let mut effect = EffectFlags::PURE;
            match items.first() {
                Some(Expression::Word(op)) if op == "lambda" => {
                    if let Some(body) = items.last() {
                        effect |= estimate_syntax_effect(body, known_effects);
                    }
                }
                Some(Expression::Word(op))
                    if op == "sig" || op == "extern" || op == "enum" || op == "record" => {}
                Some(Expression::Word(op)) => {
                    for item in items.iter().skip(1) {
                        effect |= estimate_syntax_effect(item, known_effects);
                    }
                    effect |= known_effects
                        .get(op)
                        .copied()
                        .or_else(|| known_symbol_effect(op))
                        .or_else(|| is_known_pure_syntax_call(op).then_some(EffectFlags::PURE))
                        .unwrap_or(EffectFlags::UNKNOWN_CALL);
                }
                _ => {
                    for item in items {
                        effect |= estimate_syntax_effect(item, known_effects);
                    }
                    effect |= EffectFlags::UNKNOWN_CALL;
                }
            }
            effect
        }
    }
}

fn is_known_pure_syntax_call(op: &str) -> bool {
    matches!(
        op,
        "+" | "+#"
            | "+."
            | "-"
            | "-#"
            | "-."
            | "*"
            | "*#"
            | "*."
            | "/"
            | "/#"
            | "/."
            | "%"
            | "%."
            | "="
            | "=?"
            | "=#"
            | "=~"
            | "=."
            | "<"
            | "<#"
            | "<."
            | ">"
            | ">#"
            | ">."
            | "<="
            | "<=#"
            | "<=."
            | ">="
            | ">=#"
            | ">=."
            | "and"
            | "or"
            | "not"
            | "~"
            | "^"
            | "|"
            | "&"
            | "<<"
            | ">>"
            | "length"
            | "get"
            | "&get"
            | "&mut"
            | "car"
            | "cdr"
            | "fst"
            | "snd"
            | "Int->Dec"
            | "Dec->Int"
            | "as"
            | "char"
            | "vector"
            | "string"
            | "integers"
            | "bools"
            | "decimals"
            | "strings"
            | "tuple"
            | "lambda"
            | "if"
            | "while"
            | "let"
            | "letrec"
            | "mut"
            | "do"
            | "block"
            | "cond"
            | "enum"
            | "record"
            | "match"
    )
}

pub fn refine_effect_with_known_calls(
    expr: &Expression,
    _raw_effect: EffectFlags,
    known_effects: &HashMap<String, EffectFlags>,
    self_name: Option<&str>,
) -> EffectFlags {
    let mut scoped_effects = known_effects.clone();
    if let Some(name) = self_name {
        scoped_effects
            .entry(name.to_string())
            .or_insert(EffectFlags::PURE);
    }

    let syntax_effect = estimate_syntax_effect(expr, &scoped_effects);
    syntax_effect
}

pub fn collect_let_binding_types(node: &TypedExpression, signatures: &mut HashMap<String, Type>) {
    if let Expression::Apply(items) = &node.expr {
        if let [Expression::Word(keyword), Expression::Word(name), _rhs, ..] = &items[..] {
            if keyword == "let" || keyword == "letrec" || keyword == "mut" {
                if let Some(rhs_type) = node.children.get(2).and_then(|child| child.typ.as_ref()) {
                    let source_name = block_source_name(name);
                    match signatures.get(source_name) {
                        Some(existing) => {
                            if should_replace_type(existing, rhs_type) {
                                signatures.insert(source_name.to_string(), rhs_type.clone());
                            }
                        }
                        None => {
                            signatures.insert(source_name.to_string(), rhs_type.clone());
                        }
                    }
                }
            }
        }
    }

    for child in &node.children {
        collect_let_binding_types(child, signatures);
    }
}

fn effect_specificity_score(effect: EffectFlags) -> i32 {
    let mut score = 0;
    if effect.contains(EffectFlags::MUTATE) {
        score += 1;
    }
    if effect.contains(EffectFlags::IO) {
        score += 2;
    }
    if effect.contains(EffectFlags::UNKNOWN_CALL) {
        score += 4;
    }
    score
}

fn should_replace_effect(existing: EffectFlags, candidate: EffectFlags) -> bool {
    effect_specificity_score(candidate) > effect_specificity_score(existing)
}

pub fn collect_let_binding_effects(
    node: &TypedExpression,
    effects: &mut HashMap<String, EffectFlags>,
    fallback_effects: &HashMap<String, EffectFlags>,
) {
    // Nested bindings must be known before refining their enclosing lambda.
    // Otherwise a call to a local `letrec` is left as `unknown-call`, and its
    // real IO/mutation effects never reach the outer function.
    for child in &node.children {
        collect_let_binding_effects(child, effects, fallback_effects);
    }

    if let Expression::Apply(items) = &node.expr {
        if let [Expression::Word(keyword), Expression::Word(name), _rhs, ..] = &items[..] {
            if keyword == "let" || keyword == "letrec" || keyword == "mut" {
                if let Some(rhs_node) = node.children.get(2) {
                    let mut rhs_effect = rhs_node.effect;
                    if let Some(rhs_expr) = items.get(2) {
                        let mut known_effects = fallback_effects.clone();
                        known_effects.extend(effects.iter().map(|(k, v)| (k.clone(), *v)));
                        rhs_effect = refine_effect_with_known_calls(
                            rhs_expr,
                            rhs_effect,
                            &known_effects,
                            (keyword == "letrec").then_some(name.as_str()),
                        );
                    }
                    if rhs_effect.is_pure() {
                        if let Expression::Word(alias_target) = &rhs_node.expr {
                            if let Some(target_effect) = effects
                                .get(alias_target)
                                .copied()
                                .or_else(|| fallback_effects.get(alias_target).copied())
                                .or_else(|| known_symbol_effect(alias_target))
                            {
                                rhs_effect = target_effect;
                            }
                        }
                    }
                    match effects.get(name).copied() {
                        Some(existing) => {
                            if should_replace_effect(existing, rhs_effect) {
                                effects.insert(name.clone(), rhs_effect);
                            }
                        }
                        None => {
                            effects.insert(name.clone(), rhs_effect);
                        }
                    }
                }
            }
        }
    }
}

pub fn known_symbol_effect(symbol: &str) -> Option<EffectFlags> {
    if crate::externals::is_builtin_host_extern_symbol(symbol) {
        return Some(EffectFlags::IO);
    }
    if matches!(
        symbol,
        "set!" | "&alter!" | "alter!" | "push!" | "pop!" | "pop-val!" | "capacity!"
    ) {
        return Some(EffectFlags::MUTATE);
    }
    None
}

pub fn format_effect_flags(effect: EffectFlags) -> Option<String> {
    if effect.is_pure() {
        return None;
    }
    let mut labels = Vec::new();
    if effect.contains(EffectFlags::MUTATE) {
        labels.push("mutate");
    }
    if effect.contains(EffectFlags::IO) {
        labels.push("io");
    }
    if effect.contains(EffectFlags::UNKNOWN_CALL) {
        labels.push("unknown-call");
    }
    if labels.is_empty() {
        None
    } else {
        Some(labels.join(", "))
    }
}

pub fn format_effect_flags_for_symbol(
    _symbol: &str,
    effect: EffectFlags,
    externally_impure: Option<bool>,
) -> Option<String> {
    if effect.is_pure() {
        return None;
    }
    let mut labels = Vec::new();
    if effect.contains(EffectFlags::MUTATE) {
        match externally_impure {
            Some(true) => labels.push("mutate"),
            Some(false) => {
                // Mutation used only inside the implementation is not an
                // observable effect of calling this function.
            }
            None => {}
        }
    }
    if effect.contains(EffectFlags::IO) {
        labels.push("io");
    }
    if effect.contains(EffectFlags::UNKNOWN_CALL) {
        labels.push("unknown-call");
    }
    if labels.is_empty() {
        None
    } else {
        Some(labels.join(", "))
    }
}

pub fn collect_symbol_types(node: &TypedExpression, symbols: &mut HashMap<String, Type>) {
    if let Expression::Word(name) = &node.expr {
        if let Some(typ) = &node.typ {
            let source_name = block_source_name(name);
            match symbols.get(source_name) {
                Some(existing) => {
                    if should_replace_type(existing, typ) {
                        symbols.insert(source_name.to_string(), typ.clone());
                    }
                }
                None => {
                    symbols.insert(source_name.to_string(), typ.clone());
                }
            }
        }
    }
    for child in &node.children {
        collect_symbol_types(child, symbols);
    }
}

pub fn collect_symbol_type_occurrences(
    node: &TypedExpression,
    symbols: &mut HashMap<String, Vec<Type>>,
) {
    if let Expression::Apply(items) = &node.expr {
        if let [Expression::Word(keyword), Expression::Word(name), _rhs, ..] = &items[..] {
            if matches!(keyword.as_str(), "let" | "letrec" | "mut") {
                if let Some(rhs_type) = node.children.get(2).and_then(|child| child.typ.as_ref()) {
                    symbols
                        .entry(block_source_name(name).to_string())
                        .or_default()
                        .push(rhs_type.clone());
                }
                for (index, child) in node.children.iter().enumerate() {
                    if index != 1 {
                        collect_symbol_type_occurrences(child, symbols);
                    }
                }
                return;
            }
        }
    }
    if let Expression::Word(name) = &node.expr {
        if let Some(typ) = &node.typ {
            symbols
                .entry(block_source_name(name).to_string())
                .or_default()
                .push(typ.clone());
        }
    }
    for child in &node.children {
        collect_symbol_type_occurrences(child, symbols);
    }
}

fn block_source_name(name: &str) -> &str {
    let mut source_name = name;
    loop {
        let Some(rest) = source_name.strip_prefix("__block_") else {
            return source_name;
        };
        let Some((id, next_source_name)) = rest.split_once('_') else {
            return source_name;
        };
        if id.is_empty()
            || !id.bytes().all(|byte| byte.is_ascii_digit())
            || next_source_name.is_empty()
        {
            return source_name;
        }
        source_name = next_source_name;
    }
}

fn friendly_generated_name(name: &str) -> Option<&str> {
    if name
        .strip_prefix("__static_analysis_element_")
        .is_some_and(|suffix| suffix.parse::<usize>().is_ok())
    {
        return Some("element");
    }
    let block_name = block_source_name(name);
    if block_name != name {
        return Some(block_name);
    }
    if name.starts_with("_let_temp_vec_") || name.starts_with("_temp_vec_") {
        return Some("destructured-vector");
    }
    if name.starts_with("_let_temp_tuple_") || name.starts_with("_temp_tuple_") {
        return Some("destructured-tuple");
    }
    if name.starts_with("_arg_") || (name.starts_with("_args") && name.contains("__arg_")) {
        return Some("destructured-argument");
    }
    None
}

/// Removes compiler-generated binding names from text shown to users while
/// preserving ordinary underscores and user-authored identifiers.
pub fn restore_generated_source_names(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut token = String::new();
    let flush = |out: &mut String, token: &mut String| {
        if token.is_empty() {
            return;
        }
        let mut friendly = token.as_str();
        while let Some(restored) = friendly_generated_name(friendly) {
            if restored == friendly {
                break;
            }
            friendly = restored;
        }
        out.push_str(friendly);
        token.clear();
    };
    for character in message.chars() {
        if character.is_whitespace()
            || matches!(
                character,
                '(' | ')' | '[' | ']' | '{' | '}' | '`' | '\'' | '"' | ',' | ':' | ';'
            )
        {
            flush(&mut out, &mut token);
            out.push(character);
        } else {
            token.push(character);
        }
    }
    flush(&mut out, &mut token);
    out
}

pub fn symbol_occurrence_index_in_range(
    text: &str,
    symbol: &str,
    target: CoreRange,
    scope: CoreRange,
    typed_occurrence_count: usize,
) -> Option<usize> {
    let at_or_after = |a: CorePosition, b: CorePosition| {
        a.line > b.line || (a.line == b.line && a.character >= b.character)
    };
    let at_or_before = |a: CorePosition, b: CorePosition| {
        a.line < b.line || (a.line == b.line && a.character <= b.character)
    };
    let ranges = find_symbol_ranges(text, symbol)
        .into_iter()
        // Match patterns are syntax, not evaluated constructor occurrences.
        // They have no entry in the typed occurrence sequence, so including
        // them shifts every following call of the same constructor.
        .filter(|range| !is_match_pattern_variant_at_range(text, *range))
        .filter(|range| at_or_after(range.start, scope.start) && at_or_before(range.end, scope.end))
        .collect::<Vec<_>>();
    let source_index = ranges
        .iter()
        .position(|range| range.start == target.start)?;

    let Some(target_byte) = position_to_byte_offset(text, target.start) else {
        return align_source_occurrence_index(source_index, ranges.len(), typed_occurrence_count);
    };
    let Some((pipe_open, pipe_close)) = direct_pipeline_stage_parent(text, target_byte) else {
        return align_source_occurrence_index(source_index, ranges.len(), typed_occurrence_count);
    };
    let mut pipeline_indices = Vec::new();
    for (index, range) in ranges.iter().enumerate() {
        let Some(byte) = position_to_byte_offset(text, range.start) else {
            continue;
        };
        if byte > pipe_open
            && byte < pipe_close
            && direct_pipeline_stage_parent(text, byte) == Some((pipe_open, pipe_close))
        {
            pipeline_indices.push(index);
        }
    }
    let Some(pipeline_position) = pipeline_indices
        .iter()
        .position(|index| *index == source_index)
    else {
        return align_source_occurrence_index(source_index, ranges.len(), typed_occurrence_count);
    };
    align_source_occurrence_index(
        pipeline_indices[pipeline_indices.len() - 1 - pipeline_position],
        ranges.len(),
        typed_occurrence_count,
    )
}

/// Return the enclosing direct call when `range` is precisely the head word
/// of a surface application such as `(Some value)`.  This deliberately works
/// on source bytes (rather than the desugared AST) so editor features can use
/// it for a still-untyped source document.
pub fn direct_call_byte_range_at_range(
    text: &str,
    symbol: &str,
    range: CoreRange,
) -> Option<(usize, usize)> {
    let target_start = position_to_byte_offset(text, range.start)?;
    let target_end = position_to_byte_offset(text, range.end)?;
    let bytes = text.as_bytes();
    let mut index = 0usize;

    while index < target_start {
        match bytes[index] {
            b';' => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'"' => index = skip_string_literal(text, index, bytes.len()),
            b'\'' => index = skip_char_literal(text, index, bytes.len()),
            b'(' => {
                let mut head_start = index + 1;
                while head_start < bytes.len() && bytes[head_start].is_ascii_whitespace() {
                    head_start += 1;
                }
                let mut head_end = head_start;
                while head_end < bytes.len()
                    && !bytes[head_end].is_ascii_whitespace()
                    && !matches!(bytes[head_end], b'(' | b')' | b'[' | b']' | b'{' | b'}')
                {
                    head_end += 1;
                }
                if head_start == target_start
                    && head_end == target_end
                    && text.get(head_start..head_end) == Some(symbol)
                {
                    return find_matching_surface_list_end_byte(text, index)
                        .map(|close| (index, close + 1));
                }
                index += 1;
            }
            _ => index += 1,
        }
    }
    None
}

/// The source has declaration names that deliberately do not appear as typed
/// word occurrences: an enum constructor in `(enum Option T ... (Some ...))`,
/// for example, is declared there but not called.  Typed occurrence collection
/// consequently starts at the first executable use.  Declarations must not
/// shift every later same-named hover to the wrong instantiation.
fn align_source_occurrence_index(
    source_index: usize,
    source_occurrence_count: usize,
    typed_occurrence_count: usize,
) -> Option<usize> {
    let declaration_only_prefix = source_occurrence_count.saturating_sub(typed_occurrence_count);
    source_index
        .checked_sub(declaration_only_prefix)
        .filter(|index| *index < typed_occurrence_count)
}

fn direct_pipeline_stage_parent(text: &str, target: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut stack = Vec::new();
    let mut in_string = false;
    let mut in_comment = false;
    let mut i = 0usize;
    while i < target.min(bytes.len()) {
        let byte = bytes[i];
        if in_comment {
            if byte == b'\n' {
                in_comment = false;
            }
            i += 1;
            continue;
        }
        if !in_string && byte == b';' {
            in_comment = true;
            i += 1;
            continue;
        }
        if byte == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_string = !in_string;
            i += 1;
            continue;
        }
        if !in_string {
            match byte {
                b'(' => stack.push(i),
                b')' => {
                    stack.pop();
                }
                _ => {}
            }
        }
        i += 1;
    }
    let stage_open = *stack.last()?;
    let pipe_open = *stack.get(stack.len().checked_sub(2)?)?;
    if list_head_at(text, pipe_open)? != "|>" || list_head_at(text, stage_open)? == "|>" {
        return None;
    }
    let pipe_close = find_matching_paren_byte(text, pipe_open)?;
    Some((pipe_open, pipe_close))
}

/// Whether this range names an enum variant in a `match` pattern rather than
/// an evaluated expression.  The inference tree intentionally records payload
/// *bindings* in patterns but not their variant heads, so such heads cannot be
/// aligned with executable word occurrences.
fn is_match_pattern_variant_at_range(text: &str, range: CoreRange) -> bool {
    let Some(target_start) = position_to_byte_offset(text, range.start) else {
        return false;
    };
    let Some(target_end) = position_to_byte_offset(text, range.end) else {
        return false;
    };
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        index = match bytes[index] {
            b';' => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
                continue;
            }
            b'"' => {
                index = skip_string_literal(text, index, bytes.len());
                continue;
            }
            b'\'' => {
                index = skip_char_literal(text, index, bytes.len());
                continue;
            }
            b'(' => index,
            _ => {
                index += 1;
                continue;
            }
        };

        let Some(close) = find_matching_surface_list_end_byte(text, index) else {
            return false;
        };
        if list_head_at(text, index) == Some("match") {
            let items = direct_list_item_ranges(text, index, close + 1);
            for pattern in items.iter().skip(2).step_by(2) {
                if *pattern == (target_start, target_end) {
                    return true;
                }
                if text.as_bytes().get(pattern.0) == Some(&b'(') {
                    let parts = direct_list_item_ranges(text, pattern.0, pattern.1);
                    if parts.first().copied() == Some((target_start, target_end)) {
                        return true;
                    }
                }
            }
        }
        index += 1;
    }
    false
}

fn list_head_at(text: &str, open: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut start = open + 1;
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    let mut end = start;
    while end < bytes.len()
        && !bytes[end].is_ascii_whitespace()
        && !matches!(bytes[end], b'(' | b')' | b'[' | b']' | b'{' | b'}')
    {
        end += 1;
    }
    text.get(start..end)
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
        _ => {
            let existing_score = type_specificity_score(existing);
            let candidate_score = type_specificity_score(candidate);
            candidate_score > existing_score
        }
    }
}

pub fn parse_user_exprs_for_symbol_collection(text: &str) -> Option<Vec<Expression>> {
    let masked = mask_literals_for_structural_parse(text);
    if let Ok(exprs) = parser::parse(&masked) {
        return Some(exprs);
    }

    let repaired_masked = repair_source_for_analysis(&masked);
    parser::parse(&repaired_masked).ok()
}

/// Number of top-level runtime forms produced from user source after surface
/// syntax (notably destructuring lets) has been expanded.  Typed programs have
/// already undergone this expansion, so their library/user boundary must use
/// this count rather than the number of raw source forms.
pub fn desugared_user_form_count(text: &str) -> Option<usize> {
    let built = parser::build(text).ok()?;
    Some(match built {
        Expression::Apply(items) if matches!(items.first(), Some(Expression::Word(op)) if op == "do") => {
            items.len().saturating_sub(1)
        }
        _ => 1,
    })
}

/// The cumulative number of runtime forms after each visible top-level source
/// form. Surface forms such as `enum` and destructuring `let` can expand to
/// several typed forms, so an editor must use these boundaries when it maps a
/// source range back onto the inferred tree.
pub fn desugared_top_level_form_counts(text: &str) -> Option<Vec<usize>> {
    top_level_form_byte_ranges(text)
        .into_iter()
        .map(|(_, end)| desugared_user_form_count(text.get(..end)?))
        .collect()
}

/// How a leading source directive asks editors and runners to surface static
/// analysis findings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaticAnalysisDirective {
    Off,
    Warnings,
    Errors,
}

/// Static-analysis diagnostics are intentionally opt-in in editors. Accept a
/// directive anywhere in the leading blank/comment header, but not after
/// program forms have begun. `use-strict-errors!` is stronger than the older
/// warnings directive: callers must treat findings as blocking errors.
pub fn static_analysis_directive(text: &str) -> StaticAnalysisDirective {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !line.starts_with(';') {
            return StaticAnalysisDirective::Off;
        }
        match line {
            "; use-strict-errors!" => return StaticAnalysisDirective::Errors,
            "; use-strict-warnings!" => return StaticAnalysisDirective::Warnings,
            _ => {}
        }
    }
    StaticAnalysisDirective::Off
}

pub fn lsp_static_analysis_enabled(text: &str) -> bool {
    !matches!(
        static_analysis_directive(text),
        StaticAnalysisDirective::Off
    )
}

pub fn strip_comment_bodies_preserve_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_comment = false;
    let mut in_string = false;
    let mut in_char = false;
    let mut string_escape = false;
    let mut char_escape = false;

    for ch in text.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
                out.push('\n');
            }
            continue;
        }

        if in_string {
            out.push(ch);
            if string_escape {
                string_escape = false;
            } else if ch == '\\' {
                string_escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        if in_char {
            out.push(ch);
            if char_escape {
                char_escape = false;
            } else if ch == '\\' {
                char_escape = true;
            } else if ch == '\'' {
                in_char = false;
            }
            continue;
        }

        match ch {
            ';' => {
                in_comment = true;
                out.push(' ');
            }
            '"' => {
                in_string = true;
                string_escape = false;
                out.push(ch);
            }
            '\'' => {
                in_char = true;
                char_escape = false;
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }

    out
}

pub fn mask_literals_for_structural_parse(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_comment = false;
    let mut in_string = false;
    let mut in_char = false;
    let mut string_escape = false;
    let mut char_escape = false;
    let mut string_id = 0usize;
    let mut char_id = 0usize;

    for ch in text.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
                out.push('\n');
            }
            continue;
        }

        if in_string {
            if string_escape {
                string_escape = false;
            } else if ch == '\\' {
                string_escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        if in_char {
            if char_escape {
                char_escape = false;
            } else if ch == '\\' {
                char_escape = true;
            } else if ch == '\'' {
                in_char = false;
            }
            continue;
        }

        match ch {
            ';' => {
                in_comment = true;
                out.push(' ');
            }
            '"' => {
                out.push(' ');
                out.push_str(&format!("__STR{}__", string_id));
                out.push(' ');
                string_id += 1;
                in_string = true;
                string_escape = false;
            }
            '\'' => {
                out.push(' ');
                out.push_str(&format!("__CHR{}__", char_id));
                out.push(' ');
                char_id += 1;
                in_char = true;
                char_escape = false;
            }
            _ => out.push(ch),
        }
    }

    out
}

pub fn repair_source_for_analysis(text: &str) -> String {
    let mut repaired = text.to_string();
    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut in_comment = false;
    let mut string_escape = false;

    for ch in text.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
            }
            continue;
        }

        if !in_string && ch == ';' {
            in_comment = true;
            continue;
        }

        if in_string {
            if string_escape {
                string_escape = false;
            } else if ch == '\\' {
                string_escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        if ch == '"' {
            in_string = !in_string;
            string_escape = false;
            continue;
        }

        match ch {
            '(' => stack.push(')'),
            '[' => stack.push(']'),
            ')' | ']' => {
                if let Some(expected) = stack.last().copied() {
                    if ch == expected {
                        let _ = stack.pop();
                    }
                }
            }
            _ => {}
        }
    }

    if in_string {
        repaired.push('"');
    }
    while let Some(close) = stack.pop() {
        repaired.push(close);
    }
    repaired
}

pub fn diagnostic_summary_without_snippet(message: &str) -> String {
    let mut lines: Vec<&str> = message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();

    if let Some(last) = lines.last() {
        if last.starts_with('(') && last.ends_with(')') {
            lines.pop();
        }
    }

    if lines.is_empty() {
        return message.trim().to_string();
    }

    lines.join(" | ")
}

pub fn static_analysis_diagnostic_snippet(message: &str) -> Option<String> {
    if !message.starts_with("static bounds:")
        && !message.starts_with("static arithmetic:")
        && !message.starts_with("static table:")
        && !message.starts_with("termination:")
    {
        return None;
    }
    let snippet = restore_generated_source_names(message.split('`').nth(1)?);
    let parsed = parser::build(&snippet).ok()?;
    let parsed = if let Expression::Apply(items) = &parsed {
        if matches!(items.first(), Some(Expression::Word(op)) if op == "do") && items.len() == 2 {
            &items[1]
        } else {
            &parsed
        }
    } else {
        &parsed
    };
    Some(flatten_get_source(parsed))
}

pub fn static_analysis_diagnostic_summary(message: &str) -> String {
    let first_line = message.lines().next().unwrap_or(message).trim();
    restore_generated_source_names(
        first_line
            .strip_prefix("static bounds: ")
            .or_else(|| first_line.strip_prefix("static arithmetic: "))
            .or_else(|| first_line.strip_prefix("static table: "))
            .unwrap_or(first_line),
    )
}

/// Maps a static-analysis finding back to the top-level user form that
/// produced it. Restricting snippet matching to that form avoids attaching a
/// warning to every identical expression in the file.
pub fn diagnostic_ranges_in_user_form(
    text: &str,
    message: &str,
    snippet: &str,
    user_form_index: usize,
) -> Vec<CoreRange> {
    let Some(form_range) = source_form_range_for_desugared_index(text, user_form_index) else {
        return Vec::new();
    };
    let Some(form_start) = position_to_byte_offset(text, form_range.start) else {
        return Vec::new();
    };
    let Some(form_end) = position_to_byte_offset(text, form_range.end) else {
        return Vec::new();
    };
    // Named callbacks carry a call prefix because the collection argument
    // may be supplied by a pipeline. Highlight the whole written stage.
    let callback_prefix =
        snippet.starts_with('(') && snippet.contains(' ') && !snippet.ends_with(')');
    let ranges: Vec<CoreRange> = infer_error_ranges(text, message, None, Some(snippet))
        .into_iter()
        .filter_map(|mut range| {
            if callback_prefix {
                let start = position_to_byte_offset(text, range.start)?;
                let end = position_to_byte_offset(text, range.end)?;
                if text.get(start..end) == Some(snippet) {
                    // A longer callback name can share this spelling.
                    if !text[end..].starts_with(|c: char| c.is_whitespace() || c == ')') {
                        return None;
                    }
                    let close = find_matching_surface_list_end_byte(text, start)?;
                    range.end = byte_offset_to_position(text, close + 1);
                }
            }
            Some(range)
        })
        .filter(|range| {
            let Some(start) = position_to_byte_offset(text, range.start) else {
                return false;
            };
            let Some(end) = position_to_byte_offset(text, range.end) else {
                return false;
            };
            start >= form_start && end <= form_end
        })
        .collect();
    if !ranges.is_empty() {
        return ranges;
    }

    // Static-analysis expressions describe the desugared call. A bare pipe
    // stage such as `(|> parts pop-val!)` therefore arrives here as
    // `(pop-val! parts)`, which cannot be found verbatim in the surface source.
    // Recover the call head, but keep the search inside the originating form so
    // repeated stages elsewhere in the file do not receive the diagnostic.
    find_bare_pipeline_stage_ranges_in_bytes(text, snippet, form_start, form_end)
}

fn find_bare_pipeline_stage_ranges_in_bytes(
    text: &str,
    snippet: &str,
    start: usize,
    end: usize,
) -> Vec<CoreRange> {
    let Some(head) = extract_call_prefix_tokens(snippet, 1).into_iter().next() else {
        return Vec::new();
    };
    find_symbol_ranges(text, &head)
        .into_iter()
        .filter(|range| {
            let Some(candidate_start) = position_to_byte_offset(text, range.start) else {
                return false;
            };
            let Some(candidate_end) = position_to_byte_offset(text, range.end) else {
                return false;
            };
            candidate_start >= start
                && candidate_end <= end
                && is_bare_pipeline_stage_at(text, candidate_start)
        })
        .collect()
}

pub fn source_form_range_for_desugared_index(text: &str, target: usize) -> Option<CoreRange> {
    let mut expanded_start = 0usize;
    for (start, end) in top_level_form_byte_ranges(text) {
        let expanded_count = text
            .get(start..end)
            .and_then(desugared_user_form_count)
            .unwrap_or(1)
            .max(1);
        if target < expanded_start + expanded_count {
            return Some(CoreRange {
                start: byte_offset_to_position(text, start),
                end: byte_offset_to_position(text, end),
            });
        }
        expanded_start += expanded_count;
    }
    None
}

pub fn static_analysis_diagnostic_ranges(
    text: &str,
    message: &str,
    user_form_index: usize,
) -> Vec<CoreRange> {
    static_analysis_diagnostic_ranges_for_occurrence(text, message, user_form_index, None)
}

/// As `static_analysis_diagnostic_ranges`, but selects one matching source
/// occurrence when analysis identified which same-text operation produced the
/// finding. This prevents one unsafe `(car xs)` from warning at every
/// identical `(car xs)` in the same form.
pub fn static_analysis_diagnostic_ranges_for_occurrence(
    text: &str,
    message: &str,
    user_form_index: usize,
    source_occurrence: Option<usize>,
) -> Vec<CoreRange> {
    static_analysis_diagnostic_ranges_for_origin(
        text,
        message,
        user_form_index,
        source_occurrence,
        None,
    )
}

/// Maps a static-analysis warning using the user-facing call prefix preserved
/// before higher-order callback or wrapper expansion.  A generated operation
/// such as `(car __static_analysis_element)` has no literal source spelling;
/// its originating `(map car ...)` does.
pub fn static_analysis_diagnostic_ranges_for_origin(
    text: &str,
    message: &str,
    user_form_index: usize,
    source_occurrence: Option<usize>,
    source_snippet: Option<&str>,
) -> Vec<CoreRange> {
    let destructuring_ranges = destructuring_source_ranges(text, message, user_form_index);
    if !destructuring_ranges.is_empty() {
        return destructuring_ranges;
    }
    let Some(snippet) = source_snippet
        .map(str::to_string)
        .or_else(|| static_analysis_diagnostic_snippet(message))
    else {
        return Vec::new();
    };
    let ranges = diagnostic_ranges_in_user_form(text, message, &snippet, user_form_index);
    match source_occurrence {
        Some(occurrence) => ranges.get(occurrence).copied().into_iter().collect(),
        None => ranges,
    }
}

fn generated_lambda_argument_index(message: &str) -> Option<usize> {
    let start = message.find("_args")? + "_args".len();
    let digits: String = message[start..]
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    (!digits.is_empty()).then(|| digits.parse().ok()).flatten()
}

fn destructuring_source_ranges(
    text: &str,
    message: &str,
    user_form_index: usize,
) -> Vec<CoreRange> {
    let target = if let Some(index) = generated_lambda_argument_index(message) {
        DestructuringTarget::LambdaArgument(index)
    } else if message.contains("_let_temp_vec_") || message.contains("_let_temp_tuple_") {
        DestructuringTarget::LetPattern
    } else {
        return Vec::new();
    };
    let search_ranges: Vec<(usize, usize)> =
        source_form_range_for_desugared_index(text, user_form_index)
            .and_then(|range| {
                Some((
                    position_to_byte_offset(text, range.start)?,
                    position_to_byte_offset(text, range.end)?,
                ))
            })
            .into_iter()
            .collect();
    let mut matches = Vec::new();
    for (form_start, form_end) in search_ranges {
        collect_destructuring_ranges(text, form_start, form_end, target, &mut matches);
    }
    matches
        .into_iter()
        .map(|(start, end)| CoreRange {
            start: byte_offset_to_position(text, start),
            end: byte_offset_to_position(text, end),
        })
        .collect()
}

#[derive(Clone, Copy)]
enum DestructuringTarget {
    LambdaArgument(usize),
    LetPattern,
}

fn collect_destructuring_ranges(
    text: &str,
    start: usize,
    end: usize,
    target: DestructuringTarget,
    out: &mut Vec<(usize, usize)>,
) {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < end {
        i = skip_ws_and_comments(text, i, end);
        if i >= end {
            break;
        }
        match bytes[i] {
            b'"' => i = skip_string_literal(text, i, end),
            b'\'' => i = skip_char_literal(text, i, end),
            b'(' | b'[' | b'{' => {
                let Some(close) = find_matching_surface_list_end_byte(text, i) else {
                    return;
                };
                if bytes[i] == b'(' {
                    let items = direct_list_item_ranges(text, i, close + 1);
                    let head = items
                        .first()
                        .and_then(|(item_start, item_end)| text.get(*item_start..*item_end));
                    let pattern = match target {
                        DestructuringTarget::LambdaArgument(index) if head == Some("lambda") => {
                            lambda_argument_range(text, &items, index)
                        }
                        DestructuringTarget::LetPattern if head == Some("let") => {
                            items.get(1).copied()
                        }
                        _ => None,
                    };
                    if let Some((pattern_start, pattern_end)) = pattern {
                        if matches!(bytes[pattern_start], b'[' | b'{') {
                            out.push((pattern_start, pattern_end));
                        }
                    }
                }
                collect_destructuring_ranges(text, i + 1, close, target, out);
                i = close + 1;
            }
            _ => i = skip_token(text, i, end),
        }
    }
}

fn lambda_argument_range(
    text: &str,
    lambda_items: &[(usize, usize)],
    argument_index: usize,
) -> Option<(usize, usize)> {
    let first = *lambda_items.get(1)?;
    if text.as_bytes().get(first.0) == Some(&b'(') {
        let grouped = direct_list_item_ranges(text, first.0, first.1);
        grouped.get(argument_index).copied()
    } else {
        lambda_items.get(argument_index + 1).copied()
    }
}

fn direct_list_item_ranges(text: &str, open: usize, end: usize) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut i = open + 1;
    let limit = end.saturating_sub(1);
    while i < limit {
        i = skip_ws_and_comments(text, i, limit);
        if i >= limit {
            break;
        }
        let start = i;
        i = match bytes[i] {
            b'(' | b'[' | b'{' => find_matching_surface_list_end_byte(text, i)
                .map(|close| close + 1)
                .unwrap_or(limit),
            b'"' => skip_string_literal(text, i, limit),
            b'\'' => skip_char_literal(text, i, limit),
            _ => skip_token(text, i, limit),
        };
        ranges.push((start, i));
    }
    ranges
}

fn find_matching_surface_list_end_byte(text: &str, open_idx: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let expected = match *bytes.get(open_idx)? {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        _ => return None,
    };
    let mut stack = vec![expected];
    let mut i = open_idx + 1;
    while i < bytes.len() {
        match bytes[i] {
            b';' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' => i = skip_string_literal(text, i, bytes.len()),
            b'\'' => i = skip_char_literal(text, i, bytes.len()),
            b'(' => {
                stack.push(b')');
                i += 1;
            }
            b'[' => {
                stack.push(b']');
                i += 1;
            }
            b'{' => {
                stack.push(b'}');
                i += 1;
            }
            close @ (b')' | b']' | b'}') => {
                if stack.pop() != Some(close) {
                    return None;
                }
                if stack.is_empty() {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn flatten_get_source(expr: &Expression) -> String {
    fn collect<'a>(expr: &'a Expression, indices: &mut Vec<&'a Expression>) -> &'a Expression {
        if let Expression::Apply(items) = expr {
            if matches!(items.first(), Some(Expression::Word(op)) if op == "get")
                && items.len() == 3
            {
                let base = collect(&items[2], indices);
                indices.push(&items[1]);
                return base;
            }
        }
        expr
    }

    let mut indices = Vec::new();
    let base = collect(expr, &mut indices);
    if indices.is_empty() {
        return expr.to_lisp();
    }
    format!(
        "(get {} {})",
        indices
            .iter()
            .map(|index| index.to_lisp())
            .collect::<Vec<_>>()
            .join(" "),
        base.to_lisp(),
    )
}

pub fn collect_user_bound_symbols_from_exprs(exprs: &[Expression], out: &mut HashSet<String>) {
    for expr in exprs {
        collect_user_bound_symbols(expr, out);
    }
}

fn is_source_type_parameter_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| first.is_ascii_uppercase())
        && !matches!(name, "Int" | "Dec" | "Bool" | "Char")
}

fn collect_source_type_words(expr: &Expression, out: &mut HashSet<String>) {
    match expr {
        Expression::Word(word) => {
            out.insert(word.clone());
        }
        Expression::Apply(items) => {
            for item in items {
                collect_source_type_words(item, out);
            }
        }
        Expression::Int(_) | Expression::Dec(_) => {}
    }
}

/// Mirrors inference's deliberately conservative enum-header rule. A leading
/// uppercase word is a type parameter only when it is used by a payload type;
/// this preserves ordinary `(enum Letter A B C)` declarations.
fn source_enum_type_parameter_count(items: &[Expression]) -> usize {
    let mut annotation_words = HashSet::new();
    for item in items {
        if let Expression::Apply(parts) = item {
            for type_expr in parts.iter().skip(2).step_by(2) {
                collect_source_type_words(type_expr, &mut annotation_words);
            }
        }
    }
    items
        .iter()
        .take_while(|item| {
            matches!(item, Expression::Word(word) if is_source_type_parameter_name(word) && annotation_words.contains(word))
        })
        .count()
}

fn source_nominal_type(name: &str, params: &[Expression]) -> String {
    if params.is_empty() {
        return name.to_string();
    }
    format!(
        "({name} {})",
        params
            .iter()
            .map(Expression::to_lisp)
            .collect::<Vec<_>>()
            .join(" ")
    )
}

/// Return the declared type/signature for an enum constructor written in this
/// source file.
///
/// Enum variants in an `(enum ...)` declaration and in a `match` arm are
/// syntax, rather than ordinary evaluated expressions. Consequently they do
/// not always have a `TypedExpression` occurrence for the normal hover index
/// to collect. Keep this source-level declaration index as a fallback so every
/// occurrence of a declared variant can still show its type.
pub fn enum_variant_type_in_source(text: &str, symbol: &str) -> Option<String> {
    let exprs = parse_user_exprs_for_symbol_collection(text)?;

    fn find_variant_type(expr: &Expression, symbol: &str) -> Option<String> {
        let Expression::Apply(items) = expr else {
            return None;
        };

        if let [Expression::Word(keyword), Expression::Word(enum_name), declared @ ..] = &items[..]
        {
            if keyword == "enum" {
                let generic_count = source_enum_type_parameter_count(declared);
                let type_params = &declared[..generic_count];
                let variants = &declared[generic_count..];
                let result = source_nominal_type(enum_name, type_params);
                for variant in variants {
                    match variant {
                        Expression::Word(name) if name == symbol => return Some(result.clone()),
                        Expression::Apply(parts) => {
                            if !matches!(parts.first(), Some(Expression::Word(name)) if name == symbol)
                            {
                                continue;
                            }
                            // `(Node value Int left Tree)` is a curried
                            // constructor `Int -> Tree -> Tree`. The normal
                            // type-occurrence index does not include enum
                            // declaration syntax, so retain this source-level
                            // signature for hover in declarations and
                            // incomplete documents.
                            let mut signature = parts
                                .iter()
                                .skip(2)
                                .step_by(2)
                                .map(Expression::to_lisp)
                                .collect::<Vec<_>>();
                            signature.push(result.clone());
                            return Some(signature.join(" -> "));
                        }
                        _ => {}
                    }
                }
            }
        }

        items
            .iter()
            .find_map(|item| find_variant_type(item, symbol))
    }

    exprs
        .iter()
        .find_map(|expr| find_variant_type(expr, symbol))
}

/// Collect payload-enum constructor signatures directly from source.
///
/// Constructors are entered into inference's environment, but an enum form is
/// declaration syntax and therefore does not necessarily leave a normal
/// expression occurrence in the LSP index. This keeps completion useful even
/// while the user is still writing the first constructor use.
pub fn payload_enum_constructor_signatures_in_source(text: &str) -> Vec<(String, String)> {
    let Some(exprs) = parse_user_exprs_for_symbol_collection(text) else {
        return Vec::new();
    };

    fn collect(expr: &Expression, out: &mut Vec<(String, String)>) {
        let Expression::Apply(items) = expr else {
            return;
        };
        if let [Expression::Word(keyword), Expression::Word(enum_name), declared @ ..] = &items[..]
        {
            if keyword == "enum" {
                let generic_count = source_enum_type_parameter_count(declared);
                let type_params = &declared[..generic_count];
                let variants = &declared[generic_count..];
                let result = source_nominal_type(enum_name, type_params);
                for variant in variants {
                    let Expression::Apply(parts) = variant else {
                        continue;
                    };
                    let Some(Expression::Word(name)) = parts.first() else {
                        continue;
                    };
                    if parts.len() < 3 || parts.len() % 2 == 0 {
                        continue;
                    }
                    let mut signature = parts
                        .iter()
                        .skip(2)
                        .step_by(2)
                        .map(Expression::to_lisp)
                        .collect::<Vec<_>>();
                    signature.push(result.clone());
                    out.push((name.clone(), signature.join(" -> ")));
                }
            }
        }
        for item in items {
            collect(item, out);
        }
    }

    let mut constructors = Vec::new();
    for expr in &exprs {
        collect(expr, &mut constructors);
    }
    constructors.sort_by(|left, right| left.0.cmp(&right.0));
    constructors.dedup_by(|left, right| left.0 == right.0);
    constructors
}

fn collect_user_bound_symbols(expr: &Expression, out: &mut HashSet<String>) {
    if let Expression::Apply(items) = expr {
        if let Some(Expression::Word(head)) = items.first() {
            if head == "let" || head == "letrec" || head == "mut" || head == "letmacro" {
                if let Some(Expression::Word(name)) = items.get(1) {
                    out.insert(name.clone());
                }
            } else if head == "lambda" && items.len() >= 2 {
                for param in items.iter().skip(1).take(items.len().saturating_sub(2)) {
                    collect_pattern_words(param, out);
                }
            } else if head == "enum" {
                let declared = &items[2..];
                let generic_count = source_enum_type_parameter_count(declared);
                for variant in declared.iter().skip(generic_count) {
                    match variant {
                        Expression::Word(name) => {
                            out.insert(name.clone());
                        }
                        Expression::Apply(parts) => {
                            if let Some(Expression::Word(name)) = parts.first() {
                                out.insert(name.clone());
                            }
                        }
                        _ => {}
                    }
                }
            } else if head == "record" {
                if let Some(Expression::Word(name)) = items.get(1) {
                    out.insert(name.clone());
                    let fields = &items[2..];
                    let generic_count = fields
                        .iter()
                        .take_while(|item| {
                            matches!(item, Expression::Word(word) if is_source_type_parameter_name(word))
                        })
                        .count();
                    for pair in fields[generic_count..].chunks_exact(2) {
                        if let Expression::Word(field) = &pair[0] {
                            out.insert(format!("{}/{}", name, field));
                        }
                    }
                }
            }
        }
        for item in items {
            collect_user_bound_symbols(item, out);
        }
    }
}

fn collect_pattern_words(expr: &Expression, out: &mut HashSet<String>) {
    match expr {
        Expression::Word(word) => {
            if word != "." && word != "_" {
                out.insert(word.clone());
            }
        }
        Expression::Apply(items) => {
            for item in items {
                collect_pattern_words(item, out);
            }
        }
        _ => {}
    }
}

pub fn is_standalone_symbol_expr_at_range(text: &str, range: CoreRange, symbol: &str) -> bool {
    let Some(line_text) = text.lines().nth(range.start.line as usize) else {
        return false;
    };
    let start = range.start.character as usize;
    let end = range.end.character as usize;
    if start > end || end > line_text.len() {
        return false;
    }
    let Some(slice) = line_text.get(start..end) else {
        return false;
    };
    if slice != symbol {
        return false;
    }

    let before = &line_text[..start];
    let after = &line_text[end..];
    let after_trimmed = after.trim_start();
    before.trim().is_empty() && (after_trimmed.is_empty() || after_trimmed.starts_with(';'))
}

pub fn infer_error_ranges(
    text: &str,
    message: &str,
    scope: Option<&InferErrorScope>,
    snippet: Option<&str>,
) -> Vec<CoreRange> {
    if let Some(range) = extract_parse_error_range(text, message) {
        return vec![range];
    }

    if message.contains("Char should be of length 1") {
        if let Some(range) = find_invalid_char_literal_range(text) {
            return vec![range];
        }
    }

    let fallback_snippet = extract_error_snippet(message);
    if let Some(snippet) = snippet.or(fallback_snippet.as_deref()) {
        let mut ranges = find_snippet_ranges(text, &snippet);
        if ranges.is_empty() {
            ranges = find_call_prefix_ranges(text, &snippet);
        }
        if !ranges.is_empty() {
            if let Some(scope_meta) = scope {
                let scoped = filter_ranges_to_scope(text, &ranges, scope_meta);
                if !scoped.is_empty() {
                    return scoped;
                }
                let pipeline_stages = find_bare_pipeline_stage_ranges(text, &snippet, scope_meta);
                if !pipeline_stages.is_empty() {
                    return pipeline_stages;
                }
                if ranges.len() == 1 {
                    // Scope path can drift from original source ordering after desugaring
                    // (for example |> rewrite). A unique snippet match is still trustworthy.
                    return ranges;
                }
                if ranges.len() > 1 {
                    // Ambiguous snippet match outside inferred scope: prefer whole-file fallback.
                    return Vec::new();
                }
            }
            return ranges;
        }
        if let Some(scope_meta) = scope {
            let pipeline_stages = find_bare_pipeline_stage_ranges(text, &snippet, scope_meta);
            if !pipeline_stages.is_empty() {
                return pipeline_stages;
            }
        }
        // The infer snippet could not be mapped back to source (often due to desugared shape
        // mismatch). Avoid a misleading scope fallback and let callers use full-file fallback.
        return Vec::new();
    }

    if let Some(symbol) = extract_symbol_from_error(message) {
        let ranges = find_symbol_ranges(text, &symbol);
        if !ranges.is_empty() {
            if let Some(scope_meta) = scope {
                let scoped = filter_ranges_to_scope(text, &ranges, scope_meta);
                if !scoped.is_empty() {
                    return scoped;
                }
                if ranges.len() == 1 {
                    // Unique symbol match is more precise than mismatched scope fallback.
                    return ranges;
                }
                if ranges.len() > 1 {
                    // Ambiguous symbol match outside inferred scope: prefer whole-file fallback.
                    return Vec::new();
                }
            }
            return ranges;
        }
    }

    if let Some(scope_meta) = scope {
        if let Some(scope_range) = find_scope_range(text, scope_meta) {
            return vec![scope_range];
        }
    }

    // Ambiguous/unresolved location: let caller fallback to whole-file diagnostic range.
    Vec::new()
}

/// A bare pipeline stage such as `avg` is inferred after desugaring as
/// `(avg xs)`, so the inferred snippet does not occur verbatim in user source.
/// Recover the stage by its call head, but only inside the inferred scope and
/// only when the symbol is a direct pipeline element after the input.
fn find_bare_pipeline_stage_ranges(
    text: &str,
    snippet: &str,
    scope: &InferErrorScope,
) -> Vec<CoreRange> {
    let Some(head) = extract_call_prefix_tokens(snippet, 1).into_iter().next() else {
        return Vec::new();
    };
    let candidates = find_symbol_ranges(text, &head);
    filter_ranges_to_scope(text, &candidates, scope)
        .into_iter()
        .filter(|range| {
            position_to_byte_offset(text, range.start)
                .is_some_and(|start| is_bare_pipeline_stage_at(text, start))
        })
        .collect()
}

fn is_bare_pipeline_stage_at(text: &str, target: usize) -> bool {
    let bytes = text.as_bytes();
    let mut stack = Vec::new();
    let mut in_string = false;
    let mut in_comment = false;
    let mut i = 0usize;
    while i < target.min(bytes.len()) {
        let byte = bytes[i];
        if in_comment {
            if byte == b'\n' {
                in_comment = false;
            }
            i += 1;
            continue;
        }
        if !in_string && byte == b';' {
            in_comment = true;
            i += 1;
            continue;
        }
        if byte == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_string = !in_string;
            i += 1;
            continue;
        }
        if !in_string {
            match byte {
                b'(' => stack.push(i),
                b')' => {
                    let _ = stack.pop();
                }
                _ => {}
            }
        }
        i += 1;
    }

    let Some(&pipe_open) = stack.last() else {
        return false;
    };
    if list_head_at(text, pipe_open) != Some("|>") {
        return false;
    }
    direct_list_element_index(text, pipe_open, target).is_some_and(|index| index >= 2)
}

fn direct_list_element_index(text: &str, open: usize, target: usize) -> Option<usize> {
    let close = find_matching_paren_byte(text, open)?;
    let bytes = text.as_bytes();
    let mut i = open + 1;
    let mut element_index = 0usize;
    while i < close {
        i = skip_ws_and_comments(text, i, close);
        if i >= close {
            break;
        }
        if i == target {
            return Some(element_index);
        }
        i = match bytes[i] {
            b'(' | b'[' | b'{' => find_matching_list_end_byte(text, i)? + 1,
            b'"' => skip_string_literal(text, i, close),
            b'\'' => skip_char_literal(text, i, close),
            _ => skip_token(text, i, close),
        };
        element_index += 1;
    }
    None
}

pub fn infer_error_range(text: &str, message: &str) -> Option<CoreRange> {
    infer_error_ranges(text, message, None, None)
        .into_iter()
        .next()
}

fn extract_parse_error_range(text: &str, message: &str) -> Option<CoreRange> {
    let (line1, col1) = extract_line_col_after_prefix(message, "parse.found: '")
        .or_else(|| extract_line_col_after_prefix(message, "parse.unclosed: '"))
        .or_else(|| {
            extract_line_col_after_prefix(message, "parse.unclosed_string_literal: opened at ")
        })
        .or_else(|| {
            extract_line_col_after_prefix(message, "parse.unclosed_char_literal: opened at ")
        })?;
    line_col_to_single_char_range(text, line1, col1)
}

fn extract_line_col_after_prefix(message: &str, prefix: &str) -> Option<(usize, usize)> {
    for line in message.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix(prefix) {
            let at_idx = rest.rfind(" at ")?;
            let coords = &rest[at_idx + 4..];
            let (line_s, col_s) = coords.split_once(':')?;
            let line_no = line_s.trim().parse::<usize>().ok()?;
            let col_no = col_s.trim().parse::<usize>().ok()?;
            return Some((line_no, col_no));
        }
    }
    None
}

fn line_col_to_single_char_range(text: &str, line1: usize, col1: usize) -> Option<CoreRange> {
    if line1 == 0 || col1 == 0 {
        return None;
    }
    let start = CorePosition {
        line: (line1 - 1) as u32,
        character: (col1 - 1) as u32,
    };
    let start_offset = position_to_byte_offset(text, start)?;
    let end_offset = if let Some(ch) = text.get(start_offset..)?.chars().next() {
        start_offset + ch.len_utf8()
    } else {
        start_offset
    };
    Some(CoreRange {
        start,
        end: byte_offset_to_position(text, end_offset),
    })
}

pub fn extract_error_snippet(message: &str) -> Option<String> {
    for line in message.lines().map(str::trim) {
        if line.starts_with('(') && line.ends_with(')') && line.len() >= 2 {
            return Some(line.to_string());
        }
    }

    let bytes = message.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            let start = i;
            let mut depth = 1usize;
            i += 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'(' => {
                        depth += 1;
                    }
                    b')' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            if let Some(slice) = message.get(start..=i) {
                                return Some(slice.trim().to_string());
                            }
                            return None;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            break;
        }
        i += 1;
    }
    None
}

pub fn symbol_at_position(text: &str, position: CorePosition) -> Option<(String, CoreRange)> {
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
    if symbol.is_empty() {
        return None;
    }

    let range = CoreRange {
        start: CorePosition {
            line: position.line,
            character: left as u32,
        },
        end: CorePosition {
            line: position.line,
            character: (right + 1) as u32,
        },
    };
    Some((symbol, range))
}

pub fn symbol_prefix_at_position(text: &str, position: CorePosition) -> Option<String> {
    let line_text = text.lines().nth(position.line as usize)?;
    let chars: Vec<char> = line_text.chars().collect();
    let cursor = (position.character as usize).min(chars.len());

    if chars.is_empty() || cursor == 0 {
        return None;
    }

    let idx = if is_symbol_char(chars[cursor - 1]) {
        cursor - 1
    } else {
        return None;
    };

    let mut left = idx;
    while left > 0 && is_symbol_char(chars[left - 1]) {
        left -= 1;
    }

    if cursor <= left {
        return None;
    }

    let prefix: String = chars[left..cursor].iter().collect();
    if prefix.is_empty() {
        None
    } else {
        Some(prefix)
    }
}

pub fn literal_type_at_position(text: &str, position: CorePosition) -> Option<(String, CoreRange)> {
    let offset = position_to_byte_offset(text, position)?;

    if let Some((start, end)) = find_enclosing_string_literal(text, offset) {
        let range = CoreRange {
            start: byte_offset_to_position(text, start),
            end: byte_offset_to_position(text, end),
        };
        return Some(("[Char]".to_string(), range));
    }

    if let Some((start, end)) = find_enclosing_char_literal(text, offset) {
        let range = CoreRange {
            start: byte_offset_to_position(text, start),
            end: byte_offset_to_position(text, end),
        };
        return Some(("Char".to_string(), range));
    }

    if let Some((token, start, end)) = numeric_token_at_offset(text, offset) {
        let typ = if is_int_token(&token) {
            Some("Int")
        } else if is_float_token(&token) {
            Some("Dec")
        } else {
            None
        };
        if let Some(typ) = typ {
            let range = CoreRange {
                start: byte_offset_to_position(text, start),
                end: byte_offset_to_position(text, end),
            };
            return Some((typ.to_string(), range));
        }
    }

    None
}

pub fn format_literal_hover(text: &str, range: CoreRange, literal_type: &str) -> String {
    if literal_type == "[Char]" {
        if let Some((preview, len, truncated)) = preview_string_literal(text, range, 16) {
            let suffix = if truncated { "..." } else { "" };
            return format!(
                "[Char] length : {} preview : \"{}{}\"",
                len, preview, suffix
            );
        }
    }

    match literal_type {
        "Char" => "Char".to_string(),
        "Int" => "Int".to_string(),
        "Dec" => "Dec".to_string(),
        "Bool" => "Bool".to_string(),
        _ => {
            let literal_text = text_for_range(text, range).unwrap_or_default();
            format!("{} : {}", literal_text, literal_type)
        }
    }
}

fn preview_string_literal(
    text: &str,
    range: CoreRange,
    max_chars: usize,
) -> Option<(String, usize, bool)> {
    let start = position_to_byte_offset(text, range.start)?;
    let end = position_to_byte_offset(text, range.end)?;
    let raw = text.get(start..end)?;
    let content = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw);

    let mut preview = String::new();
    let mut len = 0usize;
    let mut truncated = false;

    for ch in content.chars() {
        len += 1;
        if len <= max_chars {
            append_escaped_preview_char(&mut preview, ch);
        } else {
            truncated = true;
        }
    }

    Some((preview, len, truncated))
}

fn append_escaped_preview_char(out: &mut String, ch: char) {
    match ch {
        '\n' => out.push_str("\\n"),
        '\r' => out.push_str("\\r"),
        '\t' => out.push_str("\\t"),
        '"' => out.push_str("\\\""),
        '\\' => out.push_str("\\\\"),
        _ => out.push(ch),
    }
}

pub fn position_to_byte_offset(text: &str, position: CorePosition) -> Option<usize> {
    let mut line = 0u32;
    let mut col = 0u32;
    for (idx, ch) in text.char_indices() {
        if line == position.line && col == position.character {
            return Some(idx);
        }
        if ch == '\n' {
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    if line == position.line && col == position.character {
        return Some(text.len());
    }
    None
}

pub fn byte_offset_to_position(text: &str, target: usize) -> CorePosition {
    let mut line = 0u32;
    let mut col = 0u32;
    for (idx, ch) in text.char_indices() {
        if idx >= target {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    CorePosition {
        line,
        character: col,
    }
}

pub fn text_for_range(text: &str, range: CoreRange) -> Option<String> {
    let start = position_to_byte_offset(text, range.start)?;
    let end = position_to_byte_offset(text, range.end)?;
    text.get(start..end).map(|s| s.to_string())
}

pub fn full_range(text: &str) -> CoreRange {
    let end = end_position(text);
    CoreRange {
        start: CorePosition {
            line: 0,
            character: 0,
        },
        end,
    }
}

fn end_position(text: &str) -> CorePosition {
    let mut line = 0u32;
    let mut character = 0u32;
    for ch in text.chars() {
        if ch == '\n' {
            line += 1;
            character = 0;
        } else {
            character += 1;
        }
    }
    CorePosition { line, character }
}

#[derive(Clone, Debug)]
struct ScopeRegion {
    top_form_idx: usize,
    lambda_path: Vec<usize>,
    start: usize,
    end: usize,
}

#[derive(Clone, Debug)]
struct ListNode {
    start: usize,
    end: usize,
    head: Option<String>,
    children: Vec<ListNode>,
}

pub fn top_level_form_ranges(text: &str) -> Vec<CoreRange> {
    top_level_form_byte_ranges(text)
        .into_iter()
        .map(|(start, end)| CoreRange {
            start: byte_offset_to_position(text, start),
            end: byte_offset_to_position(text, end),
        })
        .collect()
}

fn top_level_form_byte_ranges(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        while i < bytes.len() {
            if bytes[i].is_ascii_whitespace() {
                i += 1;
                continue;
            }
            if bytes[i] == b';' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            break;
        }

        if i >= bytes.len() {
            break;
        }

        let start = i;
        match bytes[i] {
            b'(' | b'[' | b'{' => {
                let end = find_matching_list_end_byte(text, i)
                    .map(|idx| idx + 1)
                    .unwrap_or(text.len());
                ranges.push((start, end));
                i = end;
            }
            b'"' => {
                i = skip_string_literal(text, i, bytes.len());
                ranges.push((start, i));
            }
            b'\'' => {
                i = skip_char_literal(text, i, bytes.len());
                ranges.push((start, i));
            }
            _ => {
                i += 1;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b';' {
                    i += 1;
                }
                ranges.push((start, i));
            }
        }
    }

    ranges
}

fn find_matching_list_end_byte(text: &str, open_idx: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let open = *bytes.get(open_idx)?;
    let first_close = match open {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        _ => return None,
    };

    let mut stack = vec![first_close];
    let mut in_string = false;
    let mut in_comment = false;
    let mut i = open_idx + 1;

    while i < bytes.len() {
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

        if b == b'\'' {
            i = skip_char_literal(text, i, bytes.len());
            continue;
        }

        match b {
            b'(' => stack.push(b')'),
            b'[' => stack.push(b']'),
            b'{' => stack.push(b'}'),
            b')' | b']' | b'}' => {
                let Some(expected) = stack.pop() else {
                    return None;
                };
                if b != expected {
                    return None;
                }
                if stack.is_empty() {
                    return Some(i);
                }
            }
            _ => {}
        }

        i += 1;
    }

    None
}

fn find_scope_range(text: &str, scope: &InferErrorScope) -> Option<CoreRange> {
    collect_scope_regions(text)
        .into_iter()
        .find(|region| {
            region.top_form_idx == scope.user_top_form && region.lambda_path == scope.lambda_path
        })
        .map(|region| CoreRange {
            start: byte_offset_to_position(text, region.start),
            end: byte_offset_to_position(text, region.end),
        })
}

fn filter_ranges_to_scope(
    text: &str,
    ranges: &[CoreRange],
    scope: &InferErrorScope,
) -> Vec<CoreRange> {
    let Some(scope_range) = find_scope_range(text, scope) else {
        return Vec::new();
    };
    let Some(scope_start) = position_to_byte_offset(text, scope_range.start) else {
        return Vec::new();
    };
    let Some(scope_end) = position_to_byte_offset(text, scope_range.end) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for range in ranges {
        let Some(start) = position_to_byte_offset(text, range.start) else {
            continue;
        };
        let Some(end) = position_to_byte_offset(text, range.end) else {
            continue;
        };
        if start >= scope_start && end <= scope_end && seen.insert((start, end)) {
            out.push(*range);
        }
    }
    out
}

fn collect_scope_regions(text: &str) -> Vec<ScopeRegion> {
    let mut out = Vec::new();
    for (top_form_idx, (start, end)) in top_level_form_byte_ranges(text).into_iter().enumerate() {
        out.push(ScopeRegion {
            top_form_idx,
            lambda_path: Vec::new(),
            start,
            end,
        });

        let Some(open) = text.as_bytes().get(start) else {
            continue;
        };
        if *open != b'(' && *open != b'[' {
            continue;
        }
        let Some(root) = parse_list_node_at(text, start) else {
            continue;
        };
        collect_lambda_scope_regions(&root, top_form_idx, &[], &mut out);
    }
    out
}

fn collect_lambda_scope_regions(
    node: &ListNode,
    top_form_idx: usize,
    parent_path: &[usize],
    out: &mut Vec<ScopeRegion>,
) {
    let mut next_lambda_idx = 0usize;
    collect_lambda_descendants(node, top_form_idx, parent_path, &mut next_lambda_idx, out);
}

fn collect_lambda_descendants(
    node: &ListNode,
    top_form_idx: usize,
    parent_path: &[usize],
    next_lambda_idx: &mut usize,
    out: &mut Vec<ScopeRegion>,
) {
    for child in &node.children {
        if child.head.as_deref() == Some("lambda") {
            let mut child_path = parent_path.to_vec();
            child_path.push(*next_lambda_idx);
            *next_lambda_idx += 1;

            out.push(ScopeRegion {
                top_form_idx,
                lambda_path: child_path.clone(),
                start: child.start,
                end: child.end,
            });

            collect_lambda_scope_regions(child, top_form_idx, &child_path, out);
        } else {
            collect_lambda_descendants(child, top_form_idx, parent_path, next_lambda_idx, out);
        }
    }
}

fn parse_list_node_at(text: &str, open_idx: usize) -> Option<ListNode> {
    let close_idx = find_matching_list_end_byte(text, open_idx)?;
    let mut node = ListNode {
        start: open_idx,
        end: close_idx + 1,
        head: None,
        children: Vec::new(),
    };
    let bytes = text.as_bytes();
    let mut i = open_idx + 1;

    while i < close_idx {
        i = skip_ws_and_comments(text, i, close_idx);
        if i >= close_idx {
            break;
        }

        match bytes[i] {
            b'(' | b'[' => {
                let child = parse_list_node_at(text, i)?;
                i = child.end;
                node.children.push(child);
            }
            b'"' => {
                i = skip_string_literal(text, i, close_idx);
            }
            b'\'' => {
                i = skip_char_literal(text, i, close_idx);
            }
            _ => {
                let token_end = skip_token(text, i, close_idx);
                if node.head.is_none() {
                    node.head = text.get(i..token_end).map(|s| s.to_string());
                }
                i = token_end;
            }
        }
    }

    Some(node)
}

fn skip_ws_and_comments(text: &str, mut i: usize, limit: usize) -> usize {
    let bytes = text.as_bytes();
    while i < limit {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b';' {
            i += 1;
            while i < limit && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        break;
    }
    i
}

fn skip_string_literal(text: &str, start: usize, limit: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = start + 1;
    while i < limit {
        if bytes[i] == b'"' && !is_escaped_byte(bytes, i) {
            return i + 1;
        }
        i += 1;
    }
    limit
}

fn skip_char_literal(text: &str, start: usize, limit: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = start + 1;
    while i < limit {
        if bytes[i] == b'\'' {
            return i + 1;
        }
        if bytes[i] == b'\n' {
            return i;
        }
        i += 1;
    }
    limit
}

fn is_escaped_byte(bytes: &[u8], pos: usize) -> bool {
    let mut count = 0usize;
    let mut i = pos;
    while i > 0 && bytes[i - 1] == b'\\' {
        count += 1;
        i -= 1;
    }
    count % 2 == 1
}

fn skip_token(text: &str, mut i: usize, limit: usize) -> usize {
    let bytes = text.as_bytes();
    while i < limit {
        let b = bytes[i];
        if b.is_ascii_whitespace() || b == b';' || b == b'(' || b == b')' || b == b'[' || b == b']'
        {
            break;
        }
        i += 1;
    }
    i
}

fn find_invalid_char_literal_range(text: &str) -> Option<CoreRange> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut in_string = false;
    let mut in_comment = false;

    while i < text.len() {
        let ch = text[i..].chars().next()?;
        let ch_len = ch.len_utf8();

        if in_comment {
            if ch == '\n' {
                in_comment = false;
            }
            i += ch_len;
            continue;
        }

        if !in_string && ch == ';' {
            in_comment = true;
            i += ch_len;
            continue;
        }

        if ch == '"' {
            let escaped = i > 0 && bytes[i - 1] == b'\\';
            if !escaped {
                in_string = !in_string;
            }
            i += ch_len;
            continue;
        }

        if !in_string && ch == '\'' {
            let start = i;
            i += ch_len;
            let mut char_count = 0usize;
            let mut closed = false;

            while i < text.len() {
                let inner = text[i..].chars().next()?;
                let inner_len = inner.len_utf8();
                if inner == '\'' {
                    closed = true;
                    i += inner_len;
                    break;
                }
                char_count += 1;
                i += inner_len;
            }

            if !closed {
                return Some(CoreRange {
                    start: byte_offset_to_position(text, start),
                    end: byte_offset_to_position(text, (start + 1).min(text.len())),
                });
            }

            if char_count != 1 {
                return Some(CoreRange {
                    start: byte_offset_to_position(text, start),
                    end: byte_offset_to_position(text, i),
                });
            }

            continue;
        }

        i += ch_len;
    }

    None
}

fn find_snippet_ranges(text: &str, snippet: &str) -> Vec<CoreRange> {
    if snippet.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let needle = snippet.as_bytes();
    if needle.len() > bytes.len() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut i = 0usize;
    let mut in_string = false;
    let mut in_comment = false;
    while i + needle.len() <= bytes.len() {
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

        if b == b'\'' {
            i = skip_char_literal(text, i, bytes.len());
            continue;
        }

        if &bytes[i..i + needle.len()] == needle {
            let start = i;
            let end = i + needle.len();
            out.push(CoreRange {
                start: byte_offset_to_position(text, start),
                end: byte_offset_to_position(text, end),
            });
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

fn find_call_prefix_ranges(text: &str, snippet: &str) -> Vec<CoreRange> {
    let all_tokens = extract_call_prefix_tokens(snippet, 3);
    if all_tokens.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for token_count in (1..=all_tokens.len()).rev() {
        let prefix_tokens = &all_tokens[..token_count];
        let bytes = text.as_bytes();
        let mut i = 0usize;
        let mut in_string = false;
        let mut in_comment = false;
        while i < bytes.len() {
            if in_comment {
                if bytes[i] == b'\n' {
                    in_comment = false;
                }
                i += 1;
                continue;
            }
            if !in_string && bytes[i] == b';' {
                in_comment = true;
                i += 1;
                continue;
            }
            if bytes[i] == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
                in_string = !in_string;
                i += 1;
                continue;
            }
            if in_string {
                i += 1;
                continue;
            }

            if bytes[i] == b'\'' {
                i = skip_char_literal(text, i, bytes.len());
                continue;
            }

            if bytes[i] == b'(' && match_call_prefix_at(text, i, prefix_tokens) {
                if let Some(close) = find_matching_paren_byte(text, i) {
                    out.push(CoreRange {
                        start: byte_offset_to_position(text, i),
                        end: byte_offset_to_position(text, close + 1),
                    });
                    i = close + 1;
                    continue;
                }
            }
            i += 1;
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

fn extract_call_prefix_tokens(snippet: &str, max_tokens: usize) -> Vec<String> {
    let trimmed = snippet.trim();
    let inner = if let Some(stripped) = trimmed.strip_prefix('(') {
        stripped
    } else {
        trimmed
    };
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut in_char = false;
    let mut char_escape = false;
    for ch in inner.chars() {
        if in_char {
            cur.push(ch);
            if char_escape {
                char_escape = false;
            } else if ch == '\\' {
                char_escape = true;
            } else if ch == '\'' {
                in_char = false;
            }
            continue;
        }
        if in_string {
            cur.push(ch);
            if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                cur.push(ch);
            }
            '\'' => {
                in_char = true;
                char_escape = false;
                cur.push(ch);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' | '}' => {
                if depth == 0 {
                    break;
                }
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            ' ' | '\t' | '\n' | '\r' if depth == 0 => {
                if !cur.trim().is_empty() {
                    tokens.push(cur.trim().to_string());
                    if tokens.len() >= max_tokens {
                        break;
                    }
                    cur.clear();
                }
            }
            _ => cur.push(ch),
        }
    }
    if tokens.len() < max_tokens && !cur.trim().is_empty() {
        tokens.push(cur.trim().to_string());
    }
    tokens
}

fn match_call_prefix_at(text: &str, open_idx: usize, tokens: &[String]) -> bool {
    let bytes = text.as_bytes();
    let mut i = open_idx + 1;

    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }

    for (idx, token) in tokens.iter().enumerate() {
        if token.is_empty() {
            return false;
        }
        let token_bytes = token.as_bytes();
        if i + token_bytes.len() > bytes.len() || &bytes[i..i + token_bytes.len()] != token_bytes {
            return false;
        }
        i += token_bytes.len();

        if idx + 1 < tokens.len() {
            if i >= bytes.len() || !bytes[i].is_ascii_whitespace() {
                return false;
            }
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        }
    }
    true
}

fn find_symbol_ranges(text: &str, symbol: &str) -> Vec<CoreRange> {
    if symbol.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let needle = symbol.as_bytes();
    if needle.len() > bytes.len() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut i = 0usize;
    let mut in_string = false;
    let mut in_comment = false;
    while i + needle.len() <= bytes.len() {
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

        if b == b'\'' {
            i = skip_char_literal(text, i, bytes.len());
            continue;
        }

        if &bytes[i..i + needle.len()] == needle {
            let left_ok = i == 0 || !is_ident_char(bytes[i - 1] as char);
            let right_idx = i + needle.len();
            let right_ok = right_idx >= bytes.len() || !is_ident_char(bytes[right_idx] as char);
            if left_ok && right_ok {
                out.push(CoreRange {
                    start: byte_offset_to_position(text, i),
                    end: byte_offset_to_position(text, i + needle.len()),
                });
                i += needle.len();
                continue;
            }
        }
        i += 1;
    }

    out
}

fn extract_symbol_from_error(message: &str) -> Option<String> {
    for prefix in ["Undefined variable: ", "Variable '"] {
        if let Some(rest) = message.strip_prefix(prefix) {
            if prefix == "Variable '" {
                if let Some(end) = rest.find('\'') {
                    return Some(rest[..end].to_string());
                }
            } else {
                let token = rest.split_whitespace().next()?.trim();
                if !token.is_empty() {
                    return Some(token.to_string());
                }
            }
        }
    }
    None
}

pub fn extract_undefined_variable_name(message: &str) -> Option<String> {
    const PREFIX: &str = "Undefined variable: ";
    for line in message.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix(PREFIX) {
            let symbol = rest
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|c: char| matches!(c, ',' | ';' | ')' | '('));
            if !symbol.is_empty() {
                return Some(symbol.to_string());
            }
        }
    }
    None
}

fn damerau_levenshtein_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let n = a_chars.len();
    let m = b_chars.len();
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }

    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in 0..=n {
        dp[i][0] = i;
    }
    for j in 0..=m {
        dp[0][j] = j;
    }

    for i in 1..=n {
        for j in 1..=m {
            let cost = if a_chars[i - 1] == b_chars[j - 1] {
                0
            } else {
                1
            };
            let deletion = dp[i - 1][j] + 1;
            let insertion = dp[i][j - 1] + 1;
            let substitution = dp[i - 1][j - 1] + cost;
            let mut best = deletion.min(insertion).min(substitution);

            if i > 1
                && j > 1
                && a_chars[i - 1] == b_chars[j - 2]
                && a_chars[i - 2] == b_chars[j - 1]
            {
                best = best.min(dp[i - 2][j - 2] + 1);
            }

            dp[i][j] = best;
        }
    }

    dp[n][m]
}

fn max_typo_distance_for_len(len: usize) -> usize {
    match len {
        0..=3 => 1,
        4..=7 => 2,
        8..=12 => 3,
        _ => 4,
    }
}

pub fn suggest_undefined_variable_candidates<'a, I>(
    message: &str,
    candidates: I,
    limit: usize,
) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let Some(missing) = extract_undefined_variable_name(message) else {
        return Vec::new();
    };
    if limit == 0 {
        return Vec::new();
    }

    let missing_lc = missing.to_ascii_lowercase();
    let missing_len = missing_lc.chars().count();
    let base_threshold = max_typo_distance_for_len(missing_len);
    let prefix_len = missing_lc.chars().take(2).count();
    let missing_prefix: String = missing_lc.chars().take(prefix_len).collect();

    let mut scored: Vec<(usize, usize, usize, String)> = Vec::new();
    let mut seen = HashSet::new();
    for cand in candidates {
        if cand.is_empty() || cand.starts_with('_') || cand == missing {
            continue;
        }
        let cand_lc = cand.to_ascii_lowercase();
        if !seen.insert(cand_lc.clone()) {
            continue;
        }

        let cand_len = cand_lc.chars().count();
        let distance = damerau_levenshtein_distance(&missing_lc, &cand_lc);
        let len_threshold = max_typo_distance_for_len(cand_len);
        let threshold = base_threshold.max(len_threshold);
        if distance > threshold {
            continue;
        }

        let prefix_penalty = if !missing_prefix.is_empty() && cand_lc.starts_with(&missing_prefix) {
            0
        } else {
            1
        };
        let len_diff = missing_len.abs_diff(cand_len);
        scored.push((distance, prefix_penalty, len_diff, cand.to_string()));
    }

    scored.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, _, name)| name)
        .collect()
}

pub fn append_undefined_variable_suggestions<'a, I>(
    message: &str,
    candidates: I,
    limit: usize,
) -> String
where
    I: IntoIterator<Item = &'a str>,
{
    if extract_undefined_variable_name(message).is_none() || message.contains("Did you mean:") {
        return message.to_string();
    }

    let suggestions = suggest_undefined_variable_candidates(message, candidates, limit);
    if suggestions.is_empty() {
        return message.to_string();
    }

    format!(
        "{}\nDid you mean: {}",
        message.trim_end(),
        suggestions.join(", ")
    )
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric()
        || matches!(
            ch,
            '_' | '-' | '/' | '?' | '!' | '*' | '+' | '<' | '>' | '=' | '.'
        )
}

pub fn find_matching_paren_byte(text: &str, open_idx: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if *bytes.get(open_idx)? != b'(' {
        return None;
    }

    let mut depth = 0usize;
    let mut in_string = false;
    let mut in_comment = false;
    let mut i = open_idx;

    while i < bytes.len() {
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

        if b == b'\'' {
            i = skip_char_literal(text, i, bytes.len());
            continue;
        }

        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn find_enclosing_string_literal(text: &str, offset: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut in_comment = false;
    let mut in_string = false;
    let mut start = 0usize;

    while i < bytes.len() {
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

        if !in_string && b == b'\'' {
            i = skip_char_literal(text, i, bytes.len());
            continue;
        }

        if b == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            if !in_string {
                in_string = true;
                start = i;
            } else {
                let end = i + 1;
                if offset >= start && offset < end {
                    return Some((start, end));
                }
                in_string = false;
            }
        }

        i += 1;
    }

    if in_string && offset >= start {
        return Some((start, bytes.len()));
    }
    None
}

fn find_enclosing_char_literal(text: &str, offset: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut in_comment = false;
    let mut in_string = false;

    while i < bytes.len() {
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

        if !in_string && b == b'\'' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    let end = i + 1;
                    if offset >= start && offset < end {
                        return Some((start, end));
                    }
                    i = end;
                    break;
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            continue;
        }

        i += 1;
    }
    None
}

fn numeric_token_at_offset(text: &str, offset: usize) -> Option<(String, usize, usize)> {
    if text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut idx = offset.min(bytes.len().saturating_sub(1));

    if idx < bytes.len() && !is_numeric_token_byte(bytes[idx]) {
        if idx > 0 && is_numeric_token_byte(bytes[idx - 1]) {
            idx -= 1;
        } else {
            return None;
        }
    }

    let mut start = idx;
    while start > 0 && is_numeric_token_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = idx + 1;
    while end < bytes.len() && is_numeric_token_byte(bytes[end]) {
        end += 1;
    }

    let token = text.get(start..end)?.to_string();
    Some((token, start, end))
}

fn is_numeric_token_byte(b: u8) -> bool {
    b.is_ascii_digit() || b == b'.' || b == b'-'
}

fn is_int_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let start = if bytes[0] == b'-' { 1 } else { 0 };
    start < bytes.len() && bytes[start..].iter().all(|b| b.is_ascii_digit())
}

fn is_float_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let start = if bytes[0] == b'-' { 1 } else { 0 };
    if start >= bytes.len() {
        return false;
    }
    let slice = &bytes[start..];
    let dot_count = slice.iter().filter(|&&b| b == b'.').count();
    if dot_count != 1 {
        return false;
    }
    #[allow(unused_parens)]
    if !slice.iter().all(|b| (b.is_ascii_digit() || *b == b'.')) {
        return false;
    }
    let dot_idx = slice.iter().position(|&b| b == b'.').unwrap_or(0);
    let left = &slice[..dot_idx];
    let right = &slice[dot_idx + 1..];
    (!left.is_empty() || !right.is_empty())
        && left.iter().all(|b| b.is_ascii_digit())
        && right.iter().all(|b| b.is_ascii_digit())
}

fn is_symbol_char(ch: char) -> bool {
    !ch.is_whitespace() && !matches!(ch, '(' | ')' | '[' | ']' | '{' | '}' | '"' | ';' | ',')
}
